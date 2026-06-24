//! The operational ledger: a thread-safe in-memory task store with optional JSON
//! persistence (ARCHITECTURE §6).
//!
//! This batch uses an in-memory `Mutex`-guarded map as the shared state the detached
//! worker writes and `poll` reads, optionally mirrored to a JSON file so `poll` works
//! across process invocations (the CLI is invoked fresh each time). A full SQLite
//! ledger is a follow-up; the shape (`tasks` with a state machine + verdict) matches
//! the schema in §6 so the swap is mechanical.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use council_core::{CouncilTask, TaskState, Verdict, Vote};
use serde::{Deserialize, Serialize};

/// One ledger row: the task, its current state, the collected votes, and (once
/// synthesized) the verdict.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    /// The original request.
    pub task: CouncilTask,
    /// Current lifecycle state.
    pub state: TaskState,
    /// The keys of the CLIs convened for this task.
    pub convened: Vec<String>,
    /// Votes collected so far.
    pub votes: Vec<Vote>,
    /// The synthesized verdict, once `state == Voted`.
    pub verdict: Option<Verdict>,
}

/// The serializable on-disk form: a map of task_id → record.
#[derive(Debug, Default, Serialize, Deserialize)]
struct LedgerFile {
    tasks: BTreeMap<String, TaskRecord>,
}

/// A cloneable handle to the shared ledger. Cloning shares the same underlying
/// state (the worker thread and the main thread hold clones).
#[derive(Clone)]
pub struct Ledger {
    inner: Arc<Mutex<BTreeMap<String, TaskRecord>>>,
    path: Option<PathBuf>,
}

impl Ledger {
    /// An in-memory-only ledger (no persistence). Used by the worker within a single
    /// process run and by unit tests.
    pub fn in_memory() -> Self {
        Ledger {
            inner: Arc::new(Mutex::new(BTreeMap::new())),
            path: None,
        }
    }

    /// A ledger backed by a JSON file at `path`. Loads existing rows if present.
    pub fn at_path(path: PathBuf) -> Self {
        let map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<LedgerFile>(&raw).ok())
            .map(|f| f.tasks)
            .unwrap_or_default();
        Ledger {
            inner: Arc::new(Mutex::new(map)),
            path: Some(path),
        }
    }

    /// Insert a freshly-queued task.
    pub fn insert(&self, record: TaskRecord) {
        {
            let mut guard = self.inner.lock().expect("ledger mutex poisoned");
            guard.insert(record.task.id.clone(), record);
        }
        self.flush();
    }

    /// Read a task record by id.
    pub fn get(&self, task_id: &str) -> Option<TaskRecord> {
        let guard = self.inner.lock().expect("ledger mutex poisoned");
        guard.get(task_id).cloned()
    }

    /// Mutate a task record in place via `f`, then flush. No-op if the id is unknown.
    pub fn update<F: FnOnce(&mut TaskRecord)>(&self, task_id: &str, f: F) {
        {
            let mut guard = self.inner.lock().expect("ledger mutex poisoned");
            if let Some(rec) = guard.get_mut(task_id) {
                f(rec);
            } else {
                return;
            }
        }
        self.flush();
    }

    /// Persist to the JSON file, if this ledger is file-backed. Best-effort.
    fn flush(&self) {
        if let Some(path) = &self.path {
            let guard = self.inner.lock().expect("ledger mutex poisoned");
            let file = LedgerFile {
                tasks: guard.clone(),
            };
            if let Ok(raw) = serde_json::to_string_pretty(&file) {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(path, raw);
            }
        }
    }
}
