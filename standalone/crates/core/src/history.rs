//! Undo/redo history with transactions (ADR-0008).
//!
//! Each `execute` / committed transaction is one undo step. Weight strokes
//! are batched by opening a transaction for the stroke. Depth is unlimited.
//! With [`History::with_journal`] the undo steps are held to a RAM budget:
//! the oldest spill, as serialized commands, to an append-only journal
//! file and are read back when undo reaches them. A failed spill keeps the
//! step in memory (undo is never lost); the error is kept for the UI.

use bw_ir::IrScene;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::command::{Cmd, CmdError};

/// Default RAM budget for undo steps (ADR-0008).
pub const DEFAULT_UNDO_BUDGET_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
struct Step {
    label: String,
    inverse: Cmd,
    /// Unique per recorded step; kept as the step moves between the undo
    /// and redo stacks (see [`History::state_id`]).
    serial: u64,
    /// Serialized size, measured only when a budget is set.
    bytes: usize,
}

#[derive(Debug)]
struct Record {
    offset: u64,
    len: u64,
    label: String,
    serial: u64,
}

#[derive(Debug)]
struct Journal {
    path: PathBuf,
    file: File,
    limit: usize,
    /// Bytes of the in-memory undo steps.
    in_memory: usize,
    /// Spilled steps, oldest first; their file regions are contiguous.
    records: Vec<Record>,
    last_error: Option<String>,
}

impl Drop for Journal {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn journal_err(e: impl std::fmt::Display) -> CmdError {
    CmdError { code: "HISTORY_JOURNAL", message: e.to_string() }
}

/// Bytes `cmd` serializes to, without allocating the text.
fn serialized_len(cmd: &Cmd) -> usize {
    struct Count(usize);
    impl Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    let _ = serde_json::to_writer(&mut c, cmd);
    c.0
}

#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    open_tx: Option<(String, Vec<Cmd>)>,
    /// Monotonic counter: changes whenever the scene changes (dirty tracking,
    /// autosave triggers).
    revision: u64,
    next_serial: u64,
    journal: Option<Journal>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// History whose in-memory undo steps stay within `budget_bytes`
    /// (at least the newest step is always kept in memory). The journal
    /// file at `path` is created (truncated) now and removed on drop.
    pub fn with_journal(path: &Path, budget_bytes: usize) -> std::io::Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let file = File::options().read(true).write(true).create(true).truncate(true).open(path)?;
        let journal = Journal { path: path.to_path_buf(), file, limit: budget_bytes, in_memory: 0, records: Vec::new(), last_error: None };
        Ok(Self { journal: Some(journal), ..Self::default() })
    }

    /// Steps currently in the journal file, and the last spill/load error.
    pub fn journal_status(&self) -> Option<(usize, Option<&str>)> {
        self.journal.as_ref().map(|j| (j.records.len(), j.last_error.as_deref()))
    }

    /// Bytes of undo steps held in memory (0 without a budget).
    pub fn undo_bytes_in_memory(&self) -> usize {
        self.journal.as_ref().map_or(0, |j| j.in_memory)
    }

    fn push_undo(&mut self, label: String, inverse: Cmd, serial: u64) {
        let bytes = if self.journal.is_some() { serialized_len(&inverse) } else { 0 };
        if let Some(j) = &mut self.journal {
            j.in_memory += bytes;
        }
        self.undo.push(Step { label, inverse, serial, bytes });
        self.spill();
    }

    fn pop_undo(&mut self) -> Result<Option<Step>, CmdError> {
        if let Some(s) = self.undo.pop() {
            if let Some(j) = &mut self.journal {
                j.in_memory -= s.bytes;
            }
            return Ok(Some(s));
        }
        let Some(j) = &mut self.journal else { return Ok(None) };
        let Some(r) = j.records.last() else { return Ok(None) };
        let load = |file: &mut File, offset: u64, len: u64| -> std::io::Result<Cmd> {
            file.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0u8; usize::try_from(len).map_err(std::io::Error::other)?];
            file.read_exact(&mut buf)?;
            serde_json::from_slice(&buf).map_err(std::io::Error::other)
        };
        let (offset, len, serial, label) = (r.offset, r.len, r.serial, r.label.clone());
        let inverse = match load(&mut j.file, offset, len) {
            Ok(c) => c,
            Err(e) => {
                j.last_error = Some(format!("reading undo journal {}: {e}", j.path.display()));
                return Err(journal_err(j.last_error.as_deref().unwrap_or_default()));
            }
        };
        j.records.pop();
        // Truncation only reclaims space; a failure leaves dead bytes behind.
        if let Err(e) = j.file.set_len(offset) {
            j.last_error = Some(format!("truncating undo journal: {e}"));
        }
        Ok(Some(Step { label, inverse, serial, bytes: 0 }))
    }

    /// Move the oldest in-memory undo steps to the journal while over budget.
    fn spill(&mut self) {
        let Some(j) = &mut self.journal else { return };
        let mut moved = 0;
        while j.in_memory > j.limit && self.undo.len() - moved > 1 {
            let step = &self.undo[moved];
            let res = (|| -> std::io::Result<Record> {
                let text = serde_json::to_vec(&step.inverse).map_err(std::io::Error::other)?;
                let offset = j.records.last().map_or(0, |r| r.offset + r.len);
                j.file.seek(SeekFrom::Start(offset))?;
                j.file.write_all(&text)?;
                j.file.flush()?;
                Ok(Record { offset, len: text.len() as u64, label: step.label.clone(), serial: step.serial })
            })();
            match res {
                Ok(r) => {
                    j.records.push(r);
                    j.in_memory -= step.bytes;
                    moved += 1;
                }
                Err(e) => {
                    j.last_error = Some(format!("writing undo journal {}: {e}", j.path.display()));
                    break;
                }
            }
        }
        self.undo.drain(..moved);
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Identifies the document state reached through the undo stack: equal
    /// ids mean the same sequence of applied steps. Undoing back to a saved
    /// state restores its id (clean), unlike [`Self::revision`]. 0 is the
    /// initial state. Edits inside an open transaction aren't reflected
    /// until it commits.
    pub fn state_id(&self) -> u64 {
        match self.undo.last() {
            Some(s) => s.serial,
            None => self.journal.as_ref().and_then(|j| j.records.last()).map_or(0, |r| r.serial),
        }
    }

    fn undo_depth(&self) -> usize {
        self.undo.len() + self.journal.as_ref().map_or(0, |j| j.records.len())
    }

    fn serial(&mut self) -> u64 {
        self.next_serial += 1;
        self.next_serial
    }
    pub fn can_undo(&self) -> bool {
        self.open_tx.is_none() && self.undo_depth() > 0
    }
    pub fn transaction_open(&self) -> bool {
        self.open_tx.is_some()
    }
    pub fn can_redo(&self) -> bool {
        self.open_tx.is_none() && !self.redo.is_empty()
    }
    /// Labels of every undo step, oldest first (journaled ones included).
    pub fn undo_labels(&self) -> Vec<&str> {
        let journaled = self.journal.iter().flat_map(|j| j.records.iter().map(|r| r.label.as_str()));
        journaled.chain(self.undo.iter().map(|s| s.label.as_str())).collect()
    }

    /// Apply a command. Inside a transaction it joins the transaction;
    /// otherwise it becomes its own undo step.
    pub fn execute(&mut self, scene: &mut IrScene, cmd: Cmd) -> Result<(), CmdError> {
        let label = cmd.label();
        let inverse = cmd.apply(scene)?;
        self.revision += 1;
        match &mut self.open_tx {
            Some((_, inverses)) => inverses.push(inverse),
            None => {
                let serial = self.serial();
                self.push_undo(label, inverse, serial);
                self.redo.clear();
            }
        }
        Ok(())
    }

    pub fn begin(&mut self, label: impl Into<String>) -> Result<(), CmdError> {
        if self.open_tx.is_some() {
            return Err(CmdError { code: "TX_ALREADY_OPEN", message: "a transaction is already open".into() });
        }
        self.open_tx = Some((label.into(), Vec::new()));
        Ok(())
    }

    /// Commit the open transaction as one undo step (no-op if empty).
    pub fn commit(&mut self) -> Result<(), CmdError> {
        let (label, mut inverses) =
            self.open_tx.take().ok_or(CmdError { code: "TX_NOT_OPEN", message: "no open transaction".into() })?;
        if !inverses.is_empty() {
            inverses.reverse();
            let serial = self.serial();
            self.push_undo(label.clone(), Cmd::Batch { label, cmds: inverses }, serial);
            self.redo.clear();
        }
        Ok(())
    }

    /// Roll back everything applied in the open transaction.
    pub fn rollback(&mut self, scene: &mut IrScene) -> Result<(), CmdError> {
        let (_, inverses) =
            self.open_tx.take().ok_or(CmdError { code: "TX_NOT_OPEN", message: "no open transaction".into() })?;
        for inv in inverses.into_iter().rev() {
            inv.apply(scene)?;
        }
        self.revision += 1;
        Ok(())
    }

    pub fn undo(&mut self, scene: &mut IrScene) -> Result<bool, CmdError> {
        if self.open_tx.is_some() {
            return Err(CmdError { code: "TX_OPEN", message: "commit or roll back the open transaction first".into() });
        }
        let Some(step) = self.pop_undo()? else { return Ok(false) };
        let (label, serial, bytes) = (step.label.clone(), step.serial, step.bytes);
        let redo = match step.inverse.clone().apply(scene) {
            Ok(r) => r,
            Err(e) => {
                // Keep the step so the history stays consistent with the scene.
                self.push_undo(step.label, step.inverse, step.serial);
                return Err(e);
            }
        };
        self.redo.push(Step { label, inverse: redo, serial, bytes });
        self.revision += 1;
        Ok(true)
    }

    pub fn redo(&mut self, scene: &mut IrScene) -> Result<bool, CmdError> {
        if self.open_tx.is_some() {
            return Err(CmdError { code: "TX_OPEN", message: "commit or roll back the open transaction first".into() });
        }
        let Some(step) = self.redo.pop() else { return Ok(false) };
        let undo = match step.inverse.clone().apply(scene) {
            Ok(u) => u,
            Err(e) => {
                self.redo.push(step);
                return Err(e);
            }
        };
        self.push_undo(step.label, undo, step.serial);
        self.revision += 1;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_ir::{IrBone, IrSkeleton};
    use bw_math::Trs;

    fn scene() -> IrScene {
        let mut s = IrScene::default();
        let mut sk = IrSkeleton { id: 0, name: "r".into(), bones: vec![IrBone::new(0, -1, "root", Trs::IDENTITY, 1.0)], root_count: 0 };
        sk.recount_roots();
        s.skeletons.push(sk);
        s
    }

    fn add(id: u32) -> Cmd {
        Cmd::AddBone { skeleton: 0, bone: IrBone::new(id, 0, format!("b{id}"), Trs::IDENTITY, 1.0) }
    }

    #[test]
    fn undo_redo_sequence() {
        let mut s = scene();
        let s0 = s.clone();
        let mut h = History::new();
        h.execute(&mut s, add(1)).unwrap();
        let s1 = s.clone();
        h.execute(&mut s, add(2)).unwrap();
        let s2 = s.clone();
        assert!(h.undo(&mut s).unwrap());
        assert_eq!(s, s1);
        assert!(h.undo(&mut s).unwrap());
        assert_eq!(s, s0);
        assert!(!h.undo(&mut s).unwrap());
        assert!(h.redo(&mut s).unwrap());
        assert!(h.redo(&mut s).unwrap());
        assert_eq!(s, s2);
        assert!(!h.redo(&mut s).unwrap());
    }

    #[test]
    fn state_id_returns_on_undo_and_differs_after_a_new_branch() {
        let mut s = scene();
        let mut h = History::new();
        assert_eq!(h.state_id(), 0);
        h.execute(&mut s, add(1)).unwrap();
        let a = h.state_id();
        h.execute(&mut s, add(2)).unwrap();
        let b = h.state_id();
        assert_ne!(a, b);
        h.undo(&mut s).unwrap();
        assert_eq!(h.state_id(), a);
        h.redo(&mut s).unwrap();
        assert_eq!(h.state_id(), b);
        h.undo(&mut s).unwrap();
        h.undo(&mut s).unwrap();
        assert_eq!(h.state_id(), 0);
        // A different edit from the initial state is a different state.
        h.execute(&mut s, add(3)).unwrap();
        assert_ne!(h.state_id(), a);
        assert_ne!(h.state_id(), b);
        // Open transactions don't change the id until they commit; empty commits never do.
        let before = h.state_id();
        h.begin("tx").unwrap();
        h.execute(&mut s, add(4)).unwrap();
        assert_eq!(h.state_id(), before);
        h.commit().unwrap();
        assert_ne!(h.state_id(), before);
        let c = h.state_id();
        h.begin("empty").unwrap();
        h.commit().unwrap();
        assert_eq!(h.state_id(), c);
    }

    #[test]
    fn new_command_clears_redo() {
        let mut s = scene();
        let mut h = History::new();
        h.execute(&mut s, add(1)).unwrap();
        h.undo(&mut s).unwrap();
        assert!(h.can_redo());
        h.execute(&mut s, add(2)).unwrap();
        assert!(!h.can_redo());
    }

    #[test]
    fn transaction_is_one_step_and_rollback_restores() {
        let mut s = scene();
        let s0 = s.clone();
        let mut h = History::new();
        h.begin("stroke").unwrap();
        assert_eq!(h.begin("x").unwrap_err().code, "TX_ALREADY_OPEN");
        h.execute(&mut s, add(1)).unwrap();
        h.execute(&mut s, add(2)).unwrap();
        assert_eq!(h.undo(&mut s).unwrap_err().code, "TX_OPEN");
        h.commit().unwrap();
        assert_eq!(h.undo_labels(), ["stroke"]);
        h.undo(&mut s).unwrap();
        assert_eq!(s, s0);

        h.begin("abort").unwrap();
        h.execute(&mut s, add(5)).unwrap();
        h.rollback(&mut s).unwrap();
        assert_eq!(s, s0);
        assert_eq!(h.commit().unwrap_err().code, "TX_NOT_OPEN");
    }

    #[test]
    fn failed_command_does_not_create_step() {
        let mut s = scene();
        let mut h = History::new();
        assert!(h.execute(&mut s, Cmd::RemoveBone { skeleton: 0, bone_id: 99 }).is_err());
        assert!(!h.can_undo());
        assert_eq!(h.revision(), 0);
    }

    fn journal_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("bw_history_{tag}_{}", std::process::id())).join("undo.journal")
    }

    #[test]
    fn journal_spills_over_budget_and_restores_exactly() {
        let path = journal_path("spill");
        let mut s = scene();
        let s0 = s.clone();
        // Tiny budget: everything but the newest step goes to disk.
        let mut h = History::with_journal(&path, 1).unwrap();
        let mut states = vec![(s.clone(), h.state_id())];
        for i in 1..=60 {
            if i % 10 == 0 {
                h.begin(format!("tx{i}")).unwrap();
                h.execute(&mut s, add(i)).unwrap();
                h.execute(&mut s, Cmd::RenameBone { skeleton: 0, bone_id: i, name: format!("tx{i}") }).unwrap();
                h.commit().unwrap();
            } else {
                h.execute(&mut s, add(i)).unwrap();
            }
            states.push((s.clone(), h.state_id()));
        }
        let (spilled, err) = h.journal_status().unwrap();
        assert_eq!((spilled, err), (59, None));
        assert!(std::fs::metadata(&path).unwrap().len() > 0);
        assert_eq!(h.undo_labels().len(), 60);
        assert_eq!(h.undo_labels()[9], "tx10");
        // Undo all the way through the journal, checking every state and id.
        for (want, id) in states.iter().rev().skip(1) {
            assert!(h.undo(&mut s).unwrap());
            assert_eq!(&s, want);
            assert_eq!(h.state_id(), *id);
        }
        assert!(!h.can_undo());
        assert_eq!(s, s0);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0, "journal truncated as it is consumed");
        while h.redo(&mut s).unwrap() {}
        assert_eq!(s, states.last().unwrap().0);
        // Redone steps spill again and still undo.
        assert_eq!(h.journal_status().unwrap().0, 59);
        h.undo(&mut s).unwrap();
        h.undo(&mut s).unwrap();
        assert_eq!(s, states[58].0);
        drop(h);
        assert!(!path.exists(), "journal removed on drop");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn clip_commands_survive_the_undo_journal() {
        let path = journal_path("clips");
        let mut s = scene();
        let clip = |n: &str| bw_ir::IrAnimationClip {
            name: n.into(),
            channels: vec![bw_ir::IrAnimChannel {
                target: bw_ir::AnimTarget::Bone { skeleton: 0, bone_id: 1 },
                path: bw_ir::AnimPath::Translation,
                interpolation: bw_ir::Interpolation::Linear,
                times: vec![0.0, 0.5],
                values: vec![0.0, 0.0, 0.0, 1.0, 2.0, 3.0],
            }],
        };
        let mut h = History::with_journal(&path, 1).unwrap();
        let mut states = vec![s.clone()];
        for n in ["a", "b", "c"] {
            h.execute(&mut s, Cmd::SetClip { name: n.into(), clip: Some(clip(n)), index: None }).unwrap();
            states.push(s.clone());
        }
        h.execute(&mut s, Cmd::SetClip { name: "b".into(), clip: None, index: None }).unwrap();
        states.push(s.clone());
        assert!(h.journal_status().unwrap().0 >= 1, "older steps spilled to disk");
        for want in states.iter().rev().skip(1) {
            assert!(h.undo(&mut s).unwrap());
            assert_eq!(&s, want);
        }
        while h.redo(&mut s).unwrap() {}
        assert_eq!(&s, states.last().unwrap());
        drop(h);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn journal_budget_keeps_recent_steps_in_memory() {
        let path = journal_path("budget");
        let mut s = scene();
        let one = serialized_len(&Cmd::RemoveBone { skeleton: 0, bone_id: 1 });
        let mut h = History::with_journal(&path, one * 5).unwrap();
        for i in 1..=20 {
            h.execute(&mut s, add(i)).unwrap();
        }
        let (spilled, _) = h.journal_status().unwrap();
        assert!((14..=16).contains(&spilled), "{spilled}");
        assert!(h.undo_bytes_in_memory() <= one * 6);
        drop(h);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn corrupt_journal_is_an_error_not_a_loss() {
        let path = journal_path("corrupt");
        let mut s = scene();
        let mut h = History::with_journal(&path, 1).unwrap();
        h.execute(&mut s, add(1)).unwrap();
        h.execute(&mut s, add(2)).unwrap();
        assert_eq!(h.journal_status().unwrap().0, 1);
        // Damage the spilled record behind the history's back.
        std::fs::write(&path, b"garbage!!!").unwrap();
        assert!(h.undo(&mut s).unwrap(), "in-memory step still undoes");
        let before = s.clone();
        let err = h.undo(&mut s).unwrap_err();
        assert_eq!(err.code, "HISTORY_JOURNAL");
        assert_eq!(s, before, "scene untouched");
        assert!(h.can_undo(), "step kept");
        assert!(h.journal_status().unwrap().1.is_some());
        drop(h);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn failed_undo_keeps_the_step() {
        let mut s = scene();
        let mut h = History::new();
        h.execute(&mut s, add(1)).unwrap();
        // Someone removed the bone outside the history: the inverse fails.
        Cmd::RemoveBone { skeleton: 0, bone_id: 1 }.apply(&mut s).unwrap();
        assert_eq!(h.undo(&mut s).unwrap_err().code, "BONE_MISSING");
        assert!(h.can_undo());
    }

    #[test]
    fn long_history_stays_exact() {
        let mut s = scene();
        let s0 = s.clone();
        let mut h = History::new();
        for i in 1..=200 {
            h.execute(&mut s, add(i)).unwrap();
        }
        let end = s.clone();
        while h.undo(&mut s).unwrap() {}
        assert_eq!(s, s0);
        while h.redo(&mut s).unwrap() {}
        assert_eq!(s, end);
    }
}
