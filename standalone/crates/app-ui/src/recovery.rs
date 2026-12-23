//! Autosave and crash recovery (spec §6.6.4, ADR-0008, ADR-0017).
//!
//! Every Studio session owns `<root>/<session id>/`, holding:
//! - `lock`: kept exclusively locked by the live process;
//! - `session.json`: what the document was;
//! - `autosave.bonewrite`: the last autosave, written atomically;
//! - `undo.journal`: the history spill file.
//!
//! The OS releases the lock when the process dies, however it dies. So a
//! session directory whose lock can be taken belongs to a session that
//! ended without cleaning up, i.e. it crashed. A clean exit removes the
//! directory.

use bw_ir::IrScene;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Spec §6.6.4: autosave every 2 minutes.
pub const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(120);

const LOCK: &str = "lock";
const META: &str = "session.json";
const AUTOSAVE: &str = "autosave.bonewrite";
pub const JOURNAL: &str = "undo.journal";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)] // a session.json missing fields still yields what it has
pub struct SessionMeta {
    /// Document title at the time of the autosave.
    pub title: String,
    pub source: Option<PathBuf>,
    pub project_path: Option<PathBuf>,
    /// Seconds since the Unix epoch.
    pub saved_at: u64,
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `YYYY-MM-DD HH:MM UTC` for a Unix time (proleptic Gregorian).
pub fn format_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

/// A running background autosave: its result channel and thread.
type Worker = (mpsc::Receiver<Result<(), String>>, std::thread::JoinHandle<()>);

/// The live session: holds the lock until dropped.
pub struct Session {
    dir: PathBuf,
    _lock: File,
    worker: Option<Worker>,
    pub last_error: Option<String>,
    /// History revision and time of the last autosave started.
    pub last_revision: Option<u64>,
    pub last_time: Option<std::time::Instant>,
    /// Set while the session is kept for recovery (`keep_on_drop`).
    keep: bool,
}

impl Session {
    pub fn start(root: &Path) -> std::io::Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = root.join(format!("{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let lock = File::options().read(true).write(true).create(true).truncate(false).open(dir.join(LOCK))?;
        lock.try_lock().map_err(|e| std::io::Error::other(format!("locking {}: {e}", dir.display())))?;
        Ok(Self { dir, _lock: lock, worker: None, last_error: None, last_revision: None, last_time: None, keep: false })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn journal_path(&self) -> PathBuf {
        self.dir.join(JOURNAL)
    }

    /// Collect a finished background save. Returns true while one runs.
    pub fn poll(&mut self) -> bool {
        let Some((rx, _)) = &self.worker else { return false };
        match rx.try_recv() {
            Ok(r) => {
                self.last_error = r.err();
                if let Some((_, h)) = self.worker.take() {
                    let _ = h.join();
                }
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.last_error = Some("autosave thread ended without a result".into());
                self.worker = None;
                false
            }
        }
    }

    /// Whether an autosave is due: the document changed since the last one
    /// and the interval passed (or there was none yet).
    pub fn due(&self, revision: u64, dirty: bool, interval: Duration) -> bool {
        dirty && self.last_revision != Some(revision) && self.last_time.is_none_or(|t| t.elapsed() >= interval)
    }

    /// Start writing `scene` in the background (the copy is taken now, so
    /// later edits don't race). Skipped while a previous save still runs.
    pub fn autosave(&mut self, scene: &IrScene, meta: SessionMeta, revision: u64) -> bool {
        if self.poll() {
            return false;
        }
        let scene = scene.clone();
        let dir = self.dir.clone();
        let (tx, rx) = mpsc::channel();
        let h = std::thread::spawn(move || {
            let r = write_autosave(&dir, &scene, &meta);
            let _ = tx.send(r);
        });
        self.worker = Some((rx, h));
        self.last_revision = Some(revision);
        self.last_time = Some(std::time::Instant::now());
        true
    }

    /// Wait for a running autosave (tests, shutdown).
    pub fn wait(&mut self) {
        if let Some((rx, h)) = self.worker.take() {
            self.last_error = rx.recv().unwrap_or_else(|_| Err("autosave thread panicked".into())).err();
            let _ = h.join();
        }
    }

    /// The document was saved by the user or closed clean: the autosave
    /// is no longer needed.
    pub fn clear_autosave(&mut self) {
        self.wait();
        let _ = std::fs::remove_file(self.dir.join(AUTOSAVE));
        let _ = std::fs::remove_file(self.dir.join(META));
        self.last_revision = None;
    }

    /// Test hook: simulate a crash by keeping the directory on drop.
    pub fn keep_on_drop(&mut self) {
        self.keep = true;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.wait();
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn write_autosave(dir: &Path, scene: &IrScene, meta: &SessionMeta) -> Result<(), String> {
    bw_project::save(scene, &dir.join(AUTOSAVE)).map_err(|e| format!("autosave: {e}"))?;
    let json = serde_json::to_vec_pretty(meta).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{META}.tmp"));
    write_atomic(&tmp, &dir.join(META), &json).map_err(|e| format!("autosave metadata: {e}"))
}

/// Write `bytes` to `tmp`, flush to disk, rename over `dest`; the temp file
/// is removed on failure so `dest` is always either old or new, never half.
fn write_atomic(tmp: &Path, dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let r = (|| {
        let mut f = File::create(tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(tmp, dest)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    r
}

/// An autosave left behind by a session that did not exit cleanly.
#[derive(Debug, Clone, PartialEq)]
pub struct Recoverable {
    pub dir: PathBuf,
    pub autosave: PathBuf,
    pub meta: SessionMeta,
    /// What was wrong with the session's bookkeeping (unreadable
    /// `session.json`, an unfinished write that was removed, ...). The
    /// autosave itself is usable; the UI should show these next to it.
    pub warnings: Vec<String>,
}

/// A leftover session whose autosave cannot be opened. It is left on disk
/// untouched (never deleted behind the user's back); `reason` says why.
#[derive(Debug, Clone, PartialEq)]
pub struct Broken {
    pub dir: PathBuf,
    pub reason: String,
}

/// Result of scanning the recovery root at start-up.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scan {
    pub recoverable: Vec<Recoverable>,
    pub broken: Vec<Broken>,
}

/// `session.json` larger than this is not read (it holds a title and paths).
const MAX_META_BYTES: u64 = 1 << 20;

impl Broken {
    /// Delete the unusable session (only on the user's explicit request).
    pub fn discard(&self) -> std::io::Result<()> {
        std::fs::remove_dir_all(&self.dir)
    }
}

impl Recoverable {
    /// Remove the leftover session (after recovering or declining).
    pub fn discard(&self) -> std::io::Result<()> {
        std::fs::remove_dir_all(&self.dir)
    }
}

/// Sessions under `root` whose owner is gone and that have an autosave,
/// newest first. Dead sessions without an autosave are removed. Sessions
/// still locked by a running process are left alone.
pub fn find_recoverable(root: &Path) -> Vec<Recoverable> {
    scan(root).recoverable
}

fn read_meta(dir: &Path) -> Result<SessionMeta, String> {
    let p = dir.join(META);
    let len = std::fs::metadata(&p).map_err(|e| format!("{META} is unreadable: {e}"))?.len();
    if len > MAX_META_BYTES {
        return Err(format!("{META} is {len} bytes (limit {MAX_META_BYTES})"));
    }
    let bytes = std::fs::read(&p).map_err(|e| format!("{META} is unreadable: {e}"))?;
    serde_json::from_slice::<SessionMeta>(&bytes).map_err(|e| format!("{META} is damaged: {e}"))
}

/// Like [`find_recoverable`], but also reports leftover sessions whose
/// autosave is unusable and the problems found in usable ones. Never
/// panics on damaged files and never deletes a session that holds an
/// autosave file.
pub fn scan(root: &Path) -> Scan {
    let Ok(entries) = std::fs::read_dir(root) else { return Scan::default() };
    let mut out = Vec::new();
    let mut broken = Vec::new();
    for dir in entries.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()) {
        let alive = match File::options().read(true).write(true).open(dir.join(LOCK)) {
            Ok(f) => match f.try_lock() {
                Ok(()) => false, // released when `f` drops at the end of this arm
                Err(std::fs::TryLockError::WouldBlock) => true,
                Err(std::fs::TryLockError::Error(_)) => true, // can't tell: leave it
            },
            Err(_) => false,
        };
        if alive {
            continue;
        }
        let autosave = dir.join(AUTOSAVE);
        if !autosave.is_file() {
            // Nothing to recover (the undo journal is not reused, ADR-0017).
            let _ = std::fs::remove_dir_all(&dir);
            continue;
        }
        let mut warnings = Vec::new();
        // A write interrupted by the crash leaves `<name>.tmp`. The complete
        // previous file is intact (rename is atomic), so drop the fragment
        // and say so.
        for tmp in [format!("{AUTOSAVE}.tmp"), format!("{META}.tmp")] {
            let p = dir.join(&tmp);
            if p.exists() {
                match std::fs::remove_file(&p) {
                    Ok(()) => warnings.push(format!("an unfinished write ({tmp}) from the crash was removed; the last complete autosave is used")),
                    Err(e) => warnings.push(format!("an unfinished write ({tmp}) from the crash could not be removed: {e}")),
                }
            }
        }
        if let Err(e) = bw_project::verify_archive(&autosave) {
            broken.push(Broken { dir, reason: format!("the autosave cannot be opened: {e}") });
            continue;
        }
        let meta = match read_meta(&dir) {
            Ok(m) => m,
            Err(why) => {
                warnings.push(format!("{why}; the document title and original path are unknown"));
                SessionMeta { title: "Untitled (recovered)".into(), ..SessionMeta::default() }
            }
        };
        out.push(Recoverable { dir, autosave, meta, warnings });
    }
    out.sort_by(|a, b| b.meta.saved_at.cmp(&a.meta.saved_at).then_with(|| a.dir.cmp(&b.dir)));
    broken.sort_by(|a, b| a.dir.cmp(&b.dir));
    Scan { recoverable: out, broken }
}

#[cfg(test)]
mod tests {
    //! Damaged recovery data (ADR-0039): the scan must skip-and-report, never
    //! panic, and never delete a session that still holds an autosave.
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    fn root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bw_recovery_{tag}_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A dead session directory (no live lock) with a valid autosave.
    fn dead_session(root: &Path, name: &str) -> PathBuf {
        let d = root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        bw_project::save(&IrScene::default(), &d.join(AUTOSAVE)).unwrap();
        let meta = SessionMeta { title: format!("doc {name}"), saved_at: 1_700_000_000, ..SessionMeta::default() };
        std::fs::write(d.join(META), serde_json::to_vec(&meta).unwrap()).unwrap();
        d
    }

    #[test]
    fn healthy_session_has_no_warnings() {
        let r = root("healthy");
        let d = dead_session(&r, "a");
        let s = scan(&r);
        assert_eq!(s.recoverable.len(), 1);
        assert!(s.recoverable[0].warnings.is_empty() && s.broken.is_empty());
        assert_eq!(s.recoverable[0].meta.title, "doc a");
        assert_eq!(s.recoverable[0].dir, d);
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn damaged_session_json_is_reported_and_autosave_still_offered() {
        let r = root("meta");
        for (name, content) in [("garbage", b"\x00\xff not json".to_vec()), ("empty", vec![]), ("wrongtype", br#"{"title": 5}"#.to_vec()), ("huge", vec![b' '; (MAX_META_BYTES + 1) as usize])] {
            let d = dead_session(&r, name);
            std::fs::write(d.join(META), content).unwrap();
        }
        let d = dead_session(&r, "missing");
        std::fs::remove_file(d.join(META)).unwrap();
        let s = scan(&r);
        assert!(s.broken.is_empty());
        assert_eq!(s.recoverable.len(), 5);
        for rec in &s.recoverable {
            assert_eq!(rec.warnings.len(), 1, "{:?}", rec.dir);
            assert!(rec.warnings[0].contains("session.json"), "{}", rec.warnings[0]);
            assert_eq!(rec.meta.title, "Untitled (recovered)");
        }
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn partial_session_json_keeps_what_it_has() {
        let r = root("partial");
        let d = dead_session(&r, "a");
        std::fs::write(d.join(META), br#"{"title": "kept", "future_field": 1}"#).unwrap();
        let s = scan(&r);
        assert_eq!(s.recoverable[0].meta.title, "kept");
        assert!(s.recoverable[0].warnings.is_empty());
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn corrupt_autosave_is_skipped_reported_and_kept_on_disk() {
        let r = root("autosave");
        let good = dead_session(&r, "good");
        let good_bytes = std::fs::read(good.join(AUTOSAVE)).unwrap();
        let cases: [(&str, Vec<u8>); 4] = [
            ("zero", vec![]),
            ("garbage", b"definitely not a zip".to_vec()),
            ("truncated", good_bytes[..good_bytes.len() / 2].to_vec()),
            ("one byte", vec![b'P']),
        ];
        for (name, bytes) in &cases {
            let d = dead_session(&r, name);
            std::fs::write(d.join(AUTOSAVE), bytes).unwrap();
        }
        let s = scan(&r);
        assert_eq!(s.recoverable.len(), 1, "only the healthy session is offered");
        assert_eq!(s.recoverable[0].dir, good);
        assert_eq!(s.broken.len(), cases.len());
        for b in &s.broken {
            assert!(b.reason.contains("cannot be opened"), "{}", b.reason);
            assert!(b.dir.join(AUTOSAVE).exists(), "broken sessions are never deleted automatically");
        }
        assert_eq!(find_recoverable(&r).len(), 1);
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn corrupt_journal_does_not_block_recovery() {
        let r = root("journal");
        let d = dead_session(&r, "a");
        std::fs::write(d.join(JOURNAL), b"{\"half\": ").unwrap();
        std::fs::write(d.join("undo-1.journal"), [0xFFu8; 4096]).unwrap();
        let s = scan(&r);
        assert_eq!(s.recoverable.len(), 1);
        assert!(s.recoverable[0].warnings.is_empty(), "the journal is not reused, so its damage is irrelevant");
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn half_written_temp_files_from_a_crash_are_removed_and_reported() {
        let r = root("tmp");
        let d = dead_session(&r, "a");
        let good = std::fs::read(d.join(AUTOSAVE)).unwrap();
        std::fs::write(d.join(format!("{AUTOSAVE}.tmp")), &good[..good.len() / 3]).unwrap();
        std::fs::write(d.join(format!("{META}.tmp")), b"{\"title\": \"new").unwrap();
        let s = scan(&r);
        assert_eq!(s.recoverable.len(), 1);
        assert_eq!(s.recoverable[0].warnings.len(), 2, "{:?}", s.recoverable[0].warnings);
        assert!(!d.join(format!("{AUTOSAVE}.tmp")).exists() && !d.join(format!("{META}.tmp")).exists());
        assert_eq!(std::fs::read(d.join(AUTOSAVE)).unwrap(), good, "previous complete autosave untouched");
        // A crash during the very first autosave leaves only the fragment: nothing to recover.
        let e = r.join("first");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join(format!("{AUTOSAVE}.tmp")), &good[..10]).unwrap();
        assert!(scan(&r).recoverable.len() == 1);
        assert!(!e.exists());
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn stale_lock_files_and_junk_in_the_root() {
        let r = root("lock");
        let d = dead_session(&r, "stale");
        std::fs::write(d.join(LOCK), b"left over, unlocked").unwrap();
        let d2 = dead_session(&r, "lockdir");
        std::fs::create_dir_all(d2.join(LOCK)).unwrap(); // a directory where the lock file should be
        let d3 = dead_session(&r, "nolock");
        let _ = std::fs::remove_file(d3.join(LOCK));
        std::fs::write(r.join("stray-file.txt"), b"x").unwrap();
        std::fs::create_dir_all(r.join("empty-dir")).unwrap();
        let s = scan(&r);
        assert_eq!(s.recoverable.len(), 3);
        assert!(r.join("stray-file.txt").exists(), "files in the root are not ours to touch");
        assert!(!r.join("empty-dir").exists(), "dead sessions without an autosave are cleaned up");
        assert!(scan(&r.join("does-not-exist")).recoverable.is_empty());
        // A live session is left alone, damaged or not.
        let live = Session::start(&r).unwrap();
        std::fs::write(live.dir().join(AUTOSAVE), b"half").unwrap();
        let s = scan(&r);
        assert_eq!(s.recoverable.len(), 3);
        assert!(s.broken.is_empty() && live.dir().join(AUTOSAVE).exists());
        drop(live);
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn scan_survives_random_damage_to_every_file() {
        let r = root("fuzz");
        let d = dead_session(&r, "a");
        let auto = std::fs::read(d.join(AUTOSAVE)).unwrap();
        let meta = std::fs::read(d.join(META)).unwrap();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut panicked = 0;
        for i in 0..400u64 {
            let (mut a, mut m) = (auto.clone(), meta.clone());
            for _ in 0..1 + next() % 3 {
                let at = (next() % a.len() as u64) as usize;
                a[at] ^= 1 << (next() % 8);
                let at = (next() % m.len() as u64) as usize;
                m[at] = next() as u8;
            }
            if i % 7 == 0 {
                a.truncate((next() % a.len() as u64) as usize);
            }
            std::fs::write(d.join(AUTOSAVE), &a).unwrap();
            std::fs::write(d.join(META), &m).unwrap();
            if catch_unwind(AssertUnwindSafe(|| scan(&r))).is_err() {
                panicked += 1;
            }
        }
        assert_eq!(panicked, 0);
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn hostile_timestamps_format_without_overflow() {
        for t in [0, 1, u64::MAX, u64::MAX / 2, i64::MAX as u64, 253_402_300_800] {
            assert!(format_utc(t).ends_with("UTC"));
        }
    }

    #[test]
    fn autosave_writes_are_atomic() {
        let r = root("atomic");
        let mut s = Session::start(&r).unwrap();
        let scene = IrScene::default();
        assert!(s.autosave(&scene, SessionMeta { title: "one".into(), ..SessionMeta::default() }, 1));
        s.wait();
        assert!(s.last_error.is_none(), "{:?}", s.last_error);
        let dir = s.dir().to_path_buf();
        let first = std::fs::read(dir.join(AUTOSAVE)).unwrap();
        // Overwriting works and leaves no temp file.
        s.last_time = None;
        assert!(s.autosave(&scene, SessionMeta { title: "two".into(), ..SessionMeta::default() }, 2));
        s.wait();
        assert!(!dir.join(format!("{AUTOSAVE}.tmp")).exists() && !dir.join(format!("{META}.tmp")).exists());
        assert_eq!(std::fs::read(dir.join(AUTOSAVE)).unwrap(), first, "same scene, same bytes");
        assert!(read_meta(&dir).unwrap().title == "two");
        // A failing write (destination blocked) leaves the destination alone and cleans its temp file.
        let blocked = dir.join("blocked");
        std::fs::create_dir_all(blocked.join("sub")).unwrap();
        let tmp = dir.join("blocked.tmp");
        assert!(write_atomic(&tmp, &blocked, b"data").is_err());
        assert!(!tmp.exists() && blocked.join("sub").exists());
        // A crash that left a half-written temp beside a good autosave still recovers the good one.
        s.keep_on_drop();
        std::fs::write(dir.join(format!("{AUTOSAVE}.tmp")), b"PK\x03\x04 partial").unwrap();
        drop(s);
        let found = find_recoverable(&r);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].meta.title, "two");
        assert_eq!(found[0].warnings.len(), 1);
        assert!(bw_project::load(&found[0].autosave).is_ok());
        let _ = std::fs::remove_dir_all(&r);
    }
}
