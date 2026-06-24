//! The `wicked-bus` event seam.
//!
//! ARCHITECTURE §7: emit `wicked.council.requested` / `.voted` / `wicked.cli.ranked`,
//! fire-and-forget, and **degrade to no-op if the bus is absent**. Full `wicked-bus`
//! wiring is a follow-up; here the seam writes each event as a JSON line to a file
//! (so emission is observable in tests and locally) — or is a no-op if no path is set.
//!
//! For a hard no-op, [`council_core::NoopEventSink`] is on the spine.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use council_core::EventSink;

/// Appends each emitted event as a JSON line (`{event, payload}`) to a file.
/// Best-effort: any I/O error is swallowed (fire-and-forget, §7). If constructed
/// with no path, every `emit` is a no-op.
pub struct FileEventSink {
    path: Option<PathBuf>,
    // Serialize concurrent appends so lines never interleave.
    lock: Mutex<()>,
}

impl FileEventSink {
    /// A sink that appends to `path`.
    pub fn at_path(path: PathBuf) -> Self {
        FileEventSink {
            path: Some(path),
            lock: Mutex::new(()),
        }
    }

    /// A no-op sink (bus absent).
    pub fn noop() -> Self {
        FileEventSink {
            path: None,
            lock: Mutex::new(()),
        }
    }
}

impl EventSink for FileEventSink {
    fn emit(&self, event: &str, payload: &serde_json::Value) {
        let Some(path) = &self.path else { return };
        let line = serde_json::json!({ "event": event, "payload": payload });
        let Ok(mut serialized) = serde_json::to_string(&line) else {
            return;
        };
        serialized.push('\n');

        let _guard = self.lock.lock();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = file.write_all(serialized.as_bytes());
        }
    }
}
