//! The editor side: [`WorkerLoader`] and [`WorkerAdapter`].

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bw_core::{Category, FidelityReport};
use bw_ir::IrScene;
use bw_plugin_abi::*;
use bw_plugin_host::manifest::platform_dir;
use bw_plugin_host::{
    Adapter, Done, ExportCall, Failure, HostError, ImportCall, OpContext, PackageLoader, PluginManifest, ProgressCallback, SuggestCall, absorb_logs,
};

use crate::protocol::{Event, FailKind, Noise, PROTOCOL_VERSION, Request, WireGranted, encode, read_frame, write_frame};

/// Base name of the worker executable.
pub const WORKER_EXE: &str = "bonewrite-worker";

/// How long and how patiently the editor waits for a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerPolicy {
    /// When false, [`WorkerLoader`] accepts no package (plugins stay
    /// in-process).
    pub enabled: bool,
    /// Import / export limit; past it the worker is killed (`WORKER_TIMEOUT`).
    pub op_timeout: Duration,
    /// Limit for `info`, `can_read` and `probe`.
    pub quick_timeout: Duration,
    /// After a cancel request, how long the plugin may take to stop before
    /// the worker is killed.
    pub cancel_grace: Duration,
    /// Start-up (process spawn, library load, `rig_plugin_init`).
    pub startup_timeout: Duration,
    /// How long a `shutdown` may take before the worker is killed.
    pub shutdown_grace: Duration,
    /// Worker stderr lines kept for failure reports.
    pub stderr_lines: usize,
}

impl Default for WorkerPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            op_timeout: Duration::from_secs(600),
            quick_timeout: Duration::from_secs(30),
            cancel_grace: Duration::from_secs(5),
            startup_timeout: Duration::from_secs(30),
            shutdown_grace: Duration::from_secs(2),
            stderr_lines: 20,
        }
    }
}

/// Runs native packages in a `bonewrite-worker` process (spec §9.9).
/// Add it with `Registry::add_loader`; it takes over every native package
/// (`bin/<platform>/`) while `policy.enabled` is set.
pub struct WorkerLoader {
    pub exe: PathBuf,
    pub policy: WorkerPolicy,
}

impl WorkerLoader {
    pub fn new(exe: impl Into<PathBuf>) -> Self {
        Self { exe: exe.into(), policy: WorkerPolicy::default() }
    }

    pub fn with_policy(mut self, policy: WorkerPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The worker executable next to the running program, or one directory
    /// up (cargo puts test binaries in `target/<profile>/deps/`). `None`
    /// when it is not installed: the application should then keep native
    /// plugins in-process and say so in the plugin notes.
    pub fn find_exe() -> Option<PathBuf> {
        Self::find_exe_near(&std::env::current_exe().ok()?)
    }

    /// [`WorkerLoader::find_exe`] relative to the executable `exe`.
    pub fn find_exe_near(exe: &Path) -> Option<PathBuf> {
        let name = format!("{WORKER_EXE}{}", std::env::consts::EXE_SUFFIX);
        let dir = exe.parent()?;
        [Some(dir), dir.parent()].into_iter().flatten().map(|d| d.join(&name)).find(|p| p.is_file())
    }

    /// A loader for the installed worker, if there is one.
    pub fn discover() -> Option<Self> {
        Self::find_exe().map(Self::new)
    }
}

impl PackageLoader for WorkerLoader {
    fn name(&self) -> &'static str {
        "worker"
    }
    fn accepts(&self, pkg: &Path, _manifest: &PluginManifest) -> bool {
        self.policy.enabled && pkg.join("bin").join(platform_dir()).is_dir()
    }
    fn load(&self, pkg: &Path, manifest: &PluginManifest) -> Result<Box<dyn Adapter>, HostError> {
        Ok(Box::new(WorkerAdapter::start(&self.exe, pkg, manifest, self.policy.clone())?))
    }
}

// ------------------------------------------------------------------ process

enum Incoming {
    Frame(Event, Vec<u8>),
    /// The stream is no longer protocol (bad length, undecodable header).
    Fatal(String),
    Eof,
}

struct Proc {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Incoming>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    stderr_thread: Option<JoinHandle<()>>,
    noise: Arc<Mutex<Noise>>,
    granted: WireGranted,
}

impl Drop for Proc {
    /// Never leave a worker behind: kill it (a no-op once it has exited).
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn stdout_reader(r: ChildStdout, tx: Sender<Incoming>, noise: Arc<Mutex<Noise>>) {
    let mut r = BufReader::with_capacity(1 << 16, r);
    loop {
        let mut local = Noise::default();
        let res = read_frame(&mut r, &mut local);
        if !local.is_empty() {
            lock(&noise).merge(&local);
        }
        let msg = match res {
            Ok(Some(f)) => match serde_json::from_slice::<Event>(&f.header) {
                Ok(ev) => Incoming::Frame(ev, f.body),
                Err(e) => Incoming::Fatal(format!("undecodable frame header: {e}")),
            },
            Ok(None) => Incoming::Eof,
            Err(m) => Incoming::Fatal(m),
        };
        let last = !matches!(msg, Incoming::Frame(..));
        if tx.send(msg).is_err() || last {
            return;
        }
    }
}

const MAX_LINE: usize = 1000;

fn stderr_reader(r: ChildStderr, buf: Arc<Mutex<VecDeque<String>>>, keep: usize) {
    let mut r = BufReader::new(r);
    let mut line = Vec::new();
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let mut s = String::from_utf8_lossy(&line).trim_end().to_string();
                if s.len() > MAX_LINE {
                    let mut cut = MAX_LINE;
                    while !s.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    s.truncate(cut);
                    s.push('…');
                }
                let mut b = lock(&buf);
                b.push_back(s);
                while b.len() > keep.max(1) {
                    b.pop_front();
                }
            }
        }
    }
}

fn wait_for(child: &mut Child, d: Duration) -> Option<std::process::ExitStatus> {
    let t0 = Instant::now();
    loop {
        if let Ok(Some(s)) = child.try_wait() {
            return Some(s);
        }
        if t0.elapsed() >= d {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What remains of a stopped worker.
struct Dead {
    status: Option<String>,
    stderr: Vec<String>,
    noise: Noise,
}

#[derive(Debug, Clone, PartialEq)]
enum Trouble {
    Crashed,
    TimedOut(Duration),
    Protocol(String),
    Cancelled,
    Start(String),
    /// The request could not be encoded (no process involved).
    Transport(String),
}

struct Incident {
    trouble: Trouble,
    status: Option<String>,
    stderr: Vec<String>,
    noise: Noise,
    last_progress: Option<(f32, String)>,
    logs: Vec<(i32, String)>,
}

impl Incident {
    fn bare(trouble: Trouble) -> Box<Self> {
        Box::new(Self { trouble, status: None, stderr: vec![], noise: Noise::default(), last_progress: None, logs: vec![] })
    }
    fn dead(trouble: Trouble, d: Dead) -> Box<Self> {
        Box::new(Self { trouble, status: d.status, stderr: d.stderr, noise: d.noise, last_progress: None, logs: vec![] })
    }
}

struct Reply {
    event: Event,
    body: Vec<u8>,
    logs: Vec<(i32, String)>,
    noise: Noise,
}

struct State {
    proc: Option<Proc>,
    next_id: u64,
    /// Grants of the last operation (a restart for a quick request reuses
    /// them, so the next import does not need another restart).
    last_granted: WireGranted,
    /// Problems of `can_read` / `probe` / idle exits, reported in the next
    /// import or export report.
    incidents: Vec<String>,
    spawns: u64,
}

const POLL: Duration = Duration::from_millis(10);

/// One native plugin running in a `bonewrite-worker` process.
///
/// The process is long-lived and serves one operation at a time. When it
/// dies (crash, timeout, protocol error, cancel past the grace period) the
/// failing operation reports it and the next operation starts a new one.
pub struct WorkerAdapter {
    exe: PathBuf,
    pkg: PathBuf,
    plugin_id: String,
    policy: WorkerPolicy,
    has_importer: bool,
    has_exporter: bool,
    import_schema: Option<String>,
    export_schema: Option<String>,
    has_suggester: bool,
    suggest_schema: Option<String>,
    state: Mutex<State>,
}

impl WorkerAdapter {
    /// Start a worker for the package `pkg` and ask it what the plugin
    /// provides. The process keeps running for later operations.
    pub fn start(exe: &Path, pkg: &Path, manifest: &PluginManifest, policy: WorkerPolicy) -> Result<Self, HostError> {
        let mut this = Self {
            exe: exe.to_path_buf(),
            pkg: pkg.to_path_buf(),
            plugin_id: manifest.id.clone(),
            policy,
            has_importer: false,
            has_exporter: false,
            import_schema: None,
            export_schema: None,
            has_suggester: false,
            suggest_schema: None,
            state: Mutex::new(State { proc: None, next_id: 1, last_granted: WireGranted::default(), incidents: vec![], spawns: 0 }),
        };
        let res = {
            let mut st = lock(&this.state);
            let id = Self::next_id(&mut st);
            this.exchange(&mut st, None, &Request::Info { id }, &[], this.policy.quick_timeout, None, None)
        };
        let load_err = |message: String| HostError::Load { path: pkg.to_path_buf(), message };
        match res {
            Ok(Reply { event: Event::Info { has_importer, has_exporter, import_schema, export_schema, has_suggester, suggest_schema, .. }, .. }) => {
                this.has_importer = has_importer;
                this.has_exporter = has_exporter;
                this.import_schema = import_schema;
                this.export_schema = export_schema;
                this.has_suggester = has_suggester;
                this.suggest_schema = suggest_schema;
                Ok(this)
            }
            Ok(Reply { event, .. }) => Err(load_err(format!("worker answered 'info' with {event:?}"))),
            Err(inc) => Err(load_err(this.describe(&inc, "start-up"))),
        }
    }

    /// Process id of the running worker (None between a failure and the
    /// next operation).
    pub fn pid(&self) -> Option<u32> {
        lock(&self.state).proc.as_ref().map(|p| p.child.id())
    }

    /// How many worker processes this adapter has started.
    pub fn spawn_count(&self) -> u64 {
        lock(&self.state).spawns
    }

    fn next_id(st: &mut State) -> u64 {
        let id = st.next_id;
        st.next_id += 1;
        id
    }

    fn spawn(&self, granted: WireGranted) -> Result<Proc, Box<Incident>> {
        let mut cmd = Command::new(&self.exe);
        cmd.arg("--package").arg(&self.pkg);
        if granted.read_files {
            cmd.args(["--approve", "read_files"]);
        }
        if granted.write_files {
            cmd.args(["--approve", "write_files"]);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        bw_platform::background_child(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| Incident::bare(Trouble::Start(format!("cannot start {}: {e}", self.exe.display()))))?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Incident::bare(Trouble::Start("worker pipes unavailable".into())));
        };
        let (tx, rx) = mpsc::channel();
        let noise = Arc::new(Mutex::new(Noise::default()));
        let err_buf = Arc::new(Mutex::new(VecDeque::new()));
        let n = noise.clone();
        std::thread::spawn(move || stdout_reader(stdout, tx, n));
        let (b, keep) = (err_buf.clone(), self.policy.stderr_lines);
        let stderr_thread = Some(std::thread::spawn(move || stderr_reader(stderr, b, keep)));
        let mut p = Proc { child, stdin, rx, stderr: err_buf, stderr_thread, noise, granted };
        let unexpected = |what: String| Trouble::Protocol(format!("expected 'ready' from the worker, got {what}"));
        let trouble = match p.rx.recv_timeout(self.policy.startup_timeout) {
            Ok(Incoming::Frame(Event::Ready { protocol, plugin_id, .. }, _)) => {
                if protocol != PROTOCOL_VERSION {
                    Trouble::Start(format!("worker speaks protocol {protocol}, the editor {PROTOCOL_VERSION} (mismatched installation)"))
                } else if plugin_id != self.plugin_id {
                    Trouble::Start(format!("worker loaded '{plugin_id}', expected '{}'", self.plugin_id))
                } else {
                    return Ok(p);
                }
            }
            Ok(Incoming::Frame(Event::LoadFailed { message }, _)) => {
                let d = self.reap(&mut p, false);
                return Err(Incident::dead(Trouble::Start(message), d));
            }
            Ok(Incoming::Frame(ev, _)) => unexpected(format!("{ev:?}")),
            Ok(Incoming::Fatal(m)) => Trouble::Protocol(m),
            Ok(Incoming::Eof) | Err(RecvTimeoutError::Disconnected) => {
                let d = self.reap(&mut p, false);
                return Err(Incident::dead(Trouble::Crashed, d));
            }
            Err(RecvTimeoutError::Timeout) => Trouble::TimedOut(self.policy.startup_timeout),
        };
        let d = self.reap(&mut p, true);
        Err(Incident::dead(trouble, d))
    }

    /// Stop (or, with `kill == false`, wait for) the process and collect
    /// its exit status, stderr tail and stray output.
    fn reap(&self, p: &mut Proc, kill: bool) -> Dead {
        let status = if kill {
            let _ = p.child.kill();
            p.child.wait().ok()
        } else {
            wait_for(&mut p.child, self.policy.shutdown_grace).or_else(|| {
                let _ = p.child.kill();
                p.child.wait().ok()
            })
        };
        if let Some(h) = p.stderr_thread.take() {
            // The pipe closes with the process; bounded in case a
            // grandchild inherited it.
            let t0 = Instant::now();
            while !h.is_finished() && t0.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
        let stderr = lock(&p.stderr).iter().cloned().collect();
        let noise = std::mem::take(&mut *lock(&p.noise));
        Dead { status: status.map(|s| bw_platform::describe_exit(&s)), stderr, noise }
    }

    fn shutdown(&self, mut p: Proc) {
        let _ = write_frame(&mut p.stdin, &Request::Shutdown, &[]);
        if wait_for(&mut p.child, self.policy.shutdown_grace).is_none() {
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
    }

    /// Make sure a live worker with the wanted grants is running.
    fn ensure(&self, st: &mut State, want: Option<WireGranted>) -> Result<(), Box<Incident>> {
        if let Some(p) = st.proc.as_mut() {
            if let Ok(Some(_)) = p.child.try_wait() {
                let mut p = st.proc.take().expect("checked");
                let d = self.reap(&mut p, false);
                st.incidents.push(format!(
                    "the worker for '{}' exited while idle ({}){}; a new one was started",
                    self.plugin_id,
                    d.status.as_deref().unwrap_or("unknown status"),
                    tail(&d.stderr)
                ));
            } else if want.is_some_and(|w| w != p.granted) {
                let p = st.proc.take().expect("checked");
                self.shutdown(p);
            }
        }
        if st.proc.is_none() {
            let g = want.unwrap_or(st.last_granted);
            st.spawns += 1;
            st.proc = Some(self.spawn(g)?);
        }
        if let Some(w) = want {
            st.last_granted = w;
        }
        Ok(())
    }

    /// Send one request and wait for its final event, forwarding progress,
    /// collecting logs, honouring cancel and the timeout.
    #[allow(clippy::too_many_arguments)]
    fn exchange(
        &self,
        st: &mut State,
        want: Option<WireGranted>,
        req: &Request,
        body: &[u8],
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        mut progress: Option<&mut ProgressCallback>,
    ) -> Result<Reply, Box<Incident>> {
        let bytes = encode(req, body).map_err(|m| Incident::bare(Trouble::Transport(m)))?;
        self.ensure(st, want)?;
        let id = req.id().unwrap_or(0);
        let mut p = st.proc.take().expect("ensured");
        let mut logs = Vec::new();
        let mut last_progress = None;
        // A failed write means the worker is gone; the reader reports EOF.
        let _ = p.stdin.write_all(&bytes).and_then(|_| p.stdin.flush());
        let t0 = Instant::now();
        let mut cancel_sent: Option<Instant> = None;
        let (trouble, kill) = loop {
            if cancel_sent.is_none() && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                let _ = write_frame(&mut p.stdin, &Request::Cancel { id }, &[]);
                cancel_sent = Some(Instant::now());
            }
            if cancel_sent.is_some_and(|t| t.elapsed() >= self.policy.cancel_grace) {
                break (Trouble::Cancelled, true);
            }
            if t0.elapsed() >= timeout {
                break (Trouble::TimedOut(timeout), true);
            }
            match p.rx.recv_timeout(POLL) {
                Ok(Incoming::Frame(ev, body)) if ev.id() == Some(id) => match ev {
                    Event::Progress { fraction, message, .. } => {
                        if let Some(cb) = progress.as_mut() {
                            cb(fraction, &message);
                        }
                        last_progress = Some((fraction, message));
                    }
                    Event::Log { level, message, .. } => logs.push((level, message)),
                    event => {
                        let noise = std::mem::take(&mut *lock(&p.noise));
                        st.proc = Some(p);
                        return Ok(Reply { event, body, logs, noise });
                    }
                },
                // An event of an earlier operation (cannot happen with one
                // request in flight; ignored rather than misattributed).
                Ok(Incoming::Frame(..)) => {}
                Ok(Incoming::Fatal(m)) => break (Trouble::Protocol(m), true),
                Ok(Incoming::Eof) | Err(RecvTimeoutError::Disconnected) => break (Trouble::Crashed, false),
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        let d = self.reap(&mut p, kill);
        Err(Box::new(Incident { last_progress, logs, ..*Incident::dead(trouble, d) }))
    }

    /// Stop the current worker after a reply the protocol does not allow.
    fn discard(&self, st: &mut State) -> Dead {
        match st.proc.take() {
            Some(mut p) => self.reap(&mut p, true),
            None => Dead { status: None, stderr: vec![], noise: Noise::default() },
        }
    }

    fn headline(&self, t: &Trouble, op: &str, status: Option<&str>) -> (&'static str, String) {
        let id = &self.plugin_id;
        let status = status.map(|s| format!(" ({s})")).unwrap_or_default();
        match t {
            Trouble::Crashed => (
                "WORKER_CRASHED",
                format!("the worker process running '{id}' stopped during {op}{status}; the editor is unaffected and the worker restarts for the next operation"),
            ),
            Trouble::TimedOut(d) => (
                "WORKER_TIMEOUT",
                format!("'{id}' did not finish {op} within {} s; the worker process was stopped{status} and restarts for the next operation", d.as_secs_f64()),
            ),
            Trouble::Protocol(m) => ("WORKER_PROTOCOL", format!("the worker for '{id}' broke the protocol during {op}: {m}; it was stopped{status}")),
            Trouble::Cancelled => ("WORKER_CANCELLED", format!("'{id}' did not stop within the cancel grace period; the worker was stopped{status}")),
            Trouble::Start(m) => ("WORKER_START_FAILED", format!("the worker for '{id}' could not start: {m}{status}")),
            Trouble::Transport(m) => ("WORKER_SCENE_TRANSPORT", format!("cannot send {op} to the worker for '{id}': {m}")),
        }
    }

    /// One-line description (load errors and incidents).
    fn describe(&self, inc: &Incident, op: &str) -> String {
        let (code, msg) = self.headline(&inc.trouble, op, inc.status.as_deref());
        format!("{code}: {msg}{}", tail(&inc.stderr))
    }

    /// The report of a failed operation: the host's entries, then what
    /// happened and everything that reached the editor before it.
    fn incident_report(&self, mut report: FidelityReport, inc: &Incident, op: &str) -> FidelityReport {
        let (code, msg) = self.headline(&inc.trouble, op, inc.status.as_deref());
        report.error(code, msg);
        absorb_logs(&mut report, &inc.logs, &[]);
        if let Some((f, m)) = &inc.last_progress {
            report.warning("WORKER_LAST_PROGRESS", format!("last progress before the failure: {:.0}% {m}", f * 100.0));
        }
        if !inc.stderr.is_empty() {
            report.warning("WORKER_STDERR", format!("last {} stderr line(s) of the worker:\n{}", inc.stderr.len(), inc.stderr.join("\n")));
        }
        note_noise(&mut report, &inc.noise);
        report
    }

    fn incident_failure(&self, report: FidelityReport, inc: Box<Incident>, op: &str) -> Failure {
        if inc.trouble == Trouble::Cancelled {
            return Failure::Cancelled;
        }
        Failure::Plugin { code: RIG_ERR_INTERNAL, report: self.incident_report(report, &inc, op) }
    }

    fn failed(&self, host: FidelityReport, kind: FailKind, code: i32, message: String, report: Option<FidelityReport>, noise: &Noise) -> Failure {
        let mut r = merge_reports(host, report.unwrap_or_default());
        note_noise(&mut r, noise);
        match kind {
            FailKind::Cancelled => Failure::Cancelled,
            FailKind::Plugin => Failure::Plugin { code, report: r },
            FailKind::Blocked => Failure::Blocked { report: r },
            FailKind::Host => {
                r.error("WORKER_HOST_ERROR", message);
                Failure::Plugin { code, report: r }
            }
            FailKind::Request => {
                r.error("WORKER_REQUEST_REFUSED", message);
                Failure::Plugin { code, report: r }
            }
        }
    }

    fn unexpected(&self, st: &mut State, mut report: FidelityReport, event: &Event, op: &str) -> Failure {
        let d = self.discard(st);
        let inc = Incident::dead(Trouble::Protocol(format!("unexpected reply {event:?}")), d);
        report = self.incident_report(report, &inc, op);
        Failure::Plugin { code: RIG_ERR_INTERNAL, report }
    }

    /// A cheap request; problems become incidents for the next report.
    fn quick(&self, req: Request, body: &[u8], op: &str) -> Option<Event> {
        let mut st = lock(&self.state);
        match self.exchange(&mut st, None, &req, body, self.policy.quick_timeout, None, None) {
            Ok(r) => {
                if !r.noise.is_empty() {
                    st.incidents.push(format!("{op}: the plugin wrote {} byte(s) to stdout: {}", r.noise.total, r.noise.text().trim_end()));
                }
                match r.event {
                    Event::Failed { message, .. } => {
                        st.incidents.push(format!("{op} failed in the worker: {message}"));
                        None
                    }
                    ev => Some(ev),
                }
            }
            Err(inc) => {
                let d = self.describe(&inc, op);
                st.incidents.push(d);
                None
            }
        }
    }

    fn take_incidents(st: &mut State) -> Vec<String> {
        std::mem::take(&mut st.incidents)
    }
}

fn tail(stderr: &[String]) -> String {
    match stderr.last() {
        Some(l) => format!("; last stderr line: {l}"),
        None => String::new(),
    }
}

fn note_noise(report: &mut FidelityReport, noise: &Noise) {
    if !noise.is_empty() {
        report.warning(
            "WORKER_STDOUT_NOISE",
            format!("the plugin wrote {} byte(s) to stdout outside the worker protocol (first bytes kept): {}", noise.total, noise.text().trim_end()),
        );
    }
}

fn add_incidents(report: &mut FidelityReport, incidents: Vec<String>) {
    for i in incidents {
        report.warning("WORKER_INCIDENT", i);
    }
}

/// Combine the editor's report with the worker's: the worker's registry
/// starts its report with the same pre-flight entries the editor already
/// has (same manifest, same scene), so the common prefix is kept once.
/// Nothing else is dropped.
pub fn merge_reports(mut host: FidelityReport, worker: FidelityReport) -> FidelityReport {
    let k = host.entries.iter().zip(&worker.entries).take_while(|(a, b)| a == b).count();
    host.entries.extend(worker.entries.into_iter().skip(k));
    host
}

/// Error codes the editor's registry pre-flight produces; the worker's
/// registry reproduces them and blocks the export itself.
const REGISTRY_PREFLIGHT_ERRORS: &[&str] = &["EXPORT_REQUIREMENT"];

impl Drop for WorkerAdapter {
    fn drop(&mut self) {
        let p = lock(&self.state).proc.take();
        if let Some(p) = p {
            self.shutdown(p);
        }
    }
}

impl Adapter for WorkerAdapter {
    fn backend(&self) -> &'static str {
        "worker"
    }
    fn has_importer(&self) -> bool {
        self.has_importer
    }
    fn has_exporter(&self) -> bool {
        self.has_exporter
    }
    fn import_schema(&self) -> Option<String> {
        self.import_schema.clone()
    }
    fn export_schema(&self) -> Option<String> {
        self.export_schema.clone()
    }

    fn can_read(&self, head: &[u8], ext: &str) -> bool {
        if !self.has_importer {
            return false;
        }
        let id = Self::next_id(&mut lock(&self.state));
        matches!(self.quick(Request::CanRead { id, ext: ext.to_string() }, head, "can_read"), Some(Event::CanRead { value: true, .. }))
    }

    fn probe(&self, path: &Path, head: &[u8]) -> u32 {
        if !self.has_importer {
            return 0;
        }
        let id = Self::next_id(&mut lock(&self.state));
        match self.quick(Request::Probe { id, path: path.to_path_buf() }, head, "probe") {
            Some(Event::Probe { value, .. }) => value.min(100),
            _ => 0,
        }
    }

    fn import(&self, call: ImportCall<'_>) -> Result<Done<IrScene>, Failure> {
        let ImportCall { path, options_json, report, ctx } = call;
        let OpContext { granted, read_roots, write_roots, cancel, mut progress } = ctx;
        let mut st = lock(&self.state);
        let incidents = Self::take_incidents(&mut st);
        let g = WireGranted::from(&granted);
        let id = Self::next_id(&mut st);
        let req = Request::Import { id, path: path.to_path_buf(), options_json: options_json.to_string(), granted: g, read_roots, write_roots };
        let reply = self.exchange(&mut st, Some(g), &req, &[], self.policy.op_timeout, Some(&cancel), progress.as_mut());
        let out = match reply {
            Err(inc) => Err(self.incident_failure(report, inc, "import")),
            Ok(Reply { event: Event::Imported { report: wr, .. }, body, logs, noise }) => {
                let mut r = merge_reports(report, wr);
                note_noise(&mut r, &noise);
                match serde_json::from_slice::<IrScene>(&body) {
                    Ok(scene) => Ok(Done { value: scene, report: r, logs }),
                    Err(e) => {
                        absorb_logs(&mut r, &logs, &[]);
                        r.error(
                            "WORKER_SCENE_TRANSPORT",
                            format!(
                                "the imported scene could not be carried from the worker ({e}); the plugin's report is kept above"
                            ),
                        );
                        Err(Failure::Plugin { code: RIG_ERR_INTERNAL, report: r })
                    }
                }
            }
            Ok(Reply { event: Event::Failed { kind, code, message, report: wr, .. }, noise, .. }) => Err(self.failed(report, kind, code, message, wr, &noise)),
            Ok(Reply { event, .. }) => Err(self.unexpected(&mut st, report, &event, "import")),
        };
        drop(st);
        with_incidents(out, incidents)
    }

    fn export(&self, scene: &IrScene, call: ExportCall<'_>) -> Result<Done<()>, Failure> {
        let ExportCall { path, options_json, force, mut report, ctx } = call;
        // The worker's registry reproduces the registry pre-flight and
        // blocks on it itself (with the plugin's validation, as in-process).
        // Any other pre-flight error is unknown to it: block here rather
        // than let the worker write the file.
        if !force && report.entries.iter().any(|e| e.category == Category::Error && !REGISTRY_PREFLIGHT_ERRORS.contains(&e.code.as_str())) {
            report.read("WORKER_VALIDATION_SKIPPED", "the plugin's own validation did not run: the host pre-flight already blocks this export");
            return Err(Failure::Blocked { report });
        }
        let OpContext { granted, read_roots, write_roots, cancel, mut progress } = ctx;
        let body = match serde_json::to_vec(scene) {
            Ok(b) => b,
            Err(e) => {
                report.error("WORKER_SCENE_TRANSPORT", format!("the scene cannot be encoded for the worker: {e}"));
                return Err(Failure::Plugin { code: RIG_ERR_INTERNAL, report });
            }
        };
        let mut st = lock(&self.state);
        let incidents = Self::take_incidents(&mut st);
        let g = WireGranted::from(&granted);
        let id = Self::next_id(&mut st);
        let req = Request::Export { id, path: path.to_path_buf(), options_json: options_json.to_string(), force, granted: g, read_roots, write_roots };
        let reply = self.exchange(&mut st, Some(g), &req, &body, self.policy.op_timeout, Some(&cancel), progress.as_mut());
        let out = match reply {
            Err(inc) => Err(self.incident_failure(report, inc, "export")),
            Ok(Reply { event: Event::Exported { report: wr, .. }, logs, noise, .. }) => {
                let mut r = merge_reports(report, wr);
                note_noise(&mut r, &noise);
                Ok(Done { value: (), report: r, logs })
            }
            Ok(Reply { event: Event::Failed { kind, code, message, report: wr, .. }, noise, .. }) => Err(self.failed(report, kind, code, message, wr, &noise)),
            Ok(Reply { event, .. }) => Err(self.unexpected(&mut st, report, &event, "export")),
        };
        drop(st);
        with_incidents(out, incidents)
    }

    fn has_suggester(&self) -> bool {
        self.has_suggester
    }
    fn suggest_schema(&self) -> Option<String> {
        self.suggest_schema.clone()
    }

    /// v4 (ADR-0066 slice 2): the suggester runs only here, in the worker.
    /// A crash, timeout or protocol error becomes the same `WORKER_*`
    /// report entries as a failed import; the editor carries on.
    fn suggest(&self, scene: &IrScene, call: SuggestCall<'_>) -> Result<Done<String>, Failure> {
        let SuggestCall { mesh, options_json, mut report, ctx } = call;
        let OpContext { granted, read_roots, cancel, mut progress, .. } = ctx;
        let body = match serde_json::to_vec(scene) {
            Ok(b) => b,
            Err(e) => {
                report.error("WORKER_SCENE_TRANSPORT", format!("the scene cannot be encoded for the worker: {e}"));
                return Err(Failure::Plugin { code: RIG_ERR_INTERNAL, report });
            }
        };
        let mut st = lock(&self.state);
        let incidents = Self::take_incidents(&mut st);
        let g = WireGranted::from(&granted);
        let id = Self::next_id(&mut st);
        let req = Request::Suggest { id, mesh, options_json: options_json.to_string(), granted: g, read_roots };
        let reply = self.exchange(&mut st, Some(g), &req, &body, self.policy.op_timeout, Some(&cancel), progress.as_mut());
        let out = match reply {
            Err(inc) => Err(self.incident_failure(report, inc, "suggest")),
            Ok(Reply { event: Event::Suggested { report: wr, .. }, body, logs, noise }) => {
                let mut r = merge_reports(report, wr);
                note_noise(&mut r, &noise);
                match String::from_utf8(body) {
                    Ok(json) => Ok(Done { value: json, report: r, logs }),
                    Err(_) => {
                        absorb_logs(&mut r, &logs, &[]);
                        r.error("SUGGESTION_NOT_UTF8", "the suggestion from the worker is not UTF-8 text");
                        Err(Failure::Plugin { code: RIG_ERR_FORMAT, report: r })
                    }
                }
            }
            Ok(Reply { event: Event::Failed { kind, code, message, report: wr, .. }, noise, .. }) => Err(self.failed(report, kind, code, message, wr, &noise)),
            Ok(Reply { event, .. }) => Err(self.unexpected(&mut st, report, &event, "suggest")),
        };
        drop(st);
        with_incidents(out, incidents)
    }
}

/// Append earlier incidents to whatever report the operation produced.
fn with_incidents<T>(out: Result<Done<T>, Failure>, incidents: Vec<String>) -> Result<Done<T>, Failure> {
    if incidents.is_empty() {
        return out;
    }
    match out {
        Ok(mut d) => {
            add_incidents(&mut d.report, incidents);
            Ok(d)
        }
        Err(Failure::Plugin { code, mut report }) => {
            add_incidents(&mut report, incidents);
            Err(Failure::Plugin { code, report })
        }
        Err(Failure::Blocked { mut report }) => {
            add_incidents(&mut report, incidents);
            Err(Failure::Blocked { report })
        }
        Err(Failure::Cancelled) => Err(Failure::Cancelled),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_the_common_prefix_once_and_everything_else() {
        let mut host = FidelityReport::new("export", "p@1");
        host.dropped("A", "a");
        host.error("EXPORT_REQUIREMENT", "b");
        let mut worker = host.clone();
        worker.warning("PLUGIN", "c");
        let m = merge_reports(host.clone(), worker);
        assert_eq!(m.entries.iter().map(|e| e.code.as_str()).collect::<Vec<_>>(), ["A", "EXPORT_REQUIREMENT", "PLUGIN"]);

        // Host-only entries are kept, worker entries after a divergence too.
        let mut host2 = host.clone();
        host2.read("HOST_ONLY", "x");
        let mut w2 = FidelityReport::new("export", "p@1");
        w2.dropped("A", "a");
        w2.read("W", "y");
        let m = merge_reports(host2, w2);
        assert_eq!(m.entries.iter().map(|e| e.code.as_str()).collect::<Vec<_>>(), ["A", "EXPORT_REQUIREMENT", "HOST_ONLY", "W"]);
        assert_eq!(m.adapter, "p@1");
    }

    #[test]
    fn exe_lookup_checks_next_to_and_above_the_program() {
        let root = std::env::temp_dir().join(format!("bw_worker_find_{}", std::process::id()));
        let deps = root.join("deps");
        std::fs::create_dir_all(&deps).unwrap();
        let name = format!("{WORKER_EXE}{}", std::env::consts::EXE_SUFFIX);
        let prog = deps.join("prog.exe");
        assert_eq!(WorkerLoader::find_exe_near(&prog), None);
        std::fs::write(root.join(&name), b"").unwrap();
        assert_eq!(WorkerLoader::find_exe_near(&prog), Some(root.join(&name)));
        std::fs::write(deps.join(&name), b"").unwrap();
        assert_eq!(WorkerLoader::find_exe_near(&prog), Some(deps.join(&name)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loader_accepts_native_packages_only_when_enabled() {
        let root = std::env::temp_dir().join(format!("bw_worker_accept_{}", std::process::id()));
        let m = PluginManifest::parse(
            "id = \"x.y\"\nname = \"n\"\nversion = \"1\"\napi_version = \"1\"\nkinds = [\"importer\"]\n[importer]\nextensions = [\"q\"]\n",
        )
        .unwrap();
        let mut l = WorkerLoader::new("nowhere");
        assert_eq!(l.name(), "worker");
        assert!(!l.accepts(&root, &m));
        std::fs::create_dir_all(root.join("bin").join(platform_dir())).unwrap();
        assert!(l.accepts(&root, &m));
        l.policy.enabled = false;
        assert!(!l.accepts(&root, &m));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_executable_is_a_load_error() {
        let m = PluginManifest::parse(
            "id = \"x.y\"\nname = \"n\"\nversion = \"1\"\napi_version = \"1\"\nkinds = [\"importer\"]\n[importer]\nextensions = [\"q\"]\n",
        )
        .unwrap();
        let err = WorkerAdapter::start(Path::new("no/such/bonewrite-worker"), Path::new("pkg"), &m, WorkerPolicy::default()).err().unwrap();
        let s = err.to_string();
        assert!(s.contains("WORKER_START_FAILED") && s.contains("cannot start"), "{s}");
    }

    #[test]
    fn incidents_attach_to_every_kind_of_result() {
        let inc = vec!["probe crashed".to_string()];
        let ok: Result<Done<()>, Failure> = Ok(Done { value: (), report: FidelityReport::default(), logs: vec![] });
        let Ok(d) = with_incidents(ok, inc.clone()) else { panic!() };
        assert_eq!(d.report.entries[0].code, "WORKER_INCIDENT");
        let Err(Failure::Blocked { report }) = with_incidents::<()>(Err(Failure::Blocked { report: FidelityReport::default() }), inc.clone()) else { panic!() };
        assert_eq!(report.entries.len(), 1);
        assert!(matches!(with_incidents::<()>(Err(Failure::Cancelled), inc), Err(Failure::Cancelled)));
    }
}
