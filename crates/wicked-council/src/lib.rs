//! # wicked-council — engine + CLI
//!
//! Real behavior for Batch C — the Council — over the locked [`council_core`] spine:
//!
//! - [`registry`] — built-in records ∪ an optional user TOML.
//! - [`probe`] — two-stage detection (PATH scan + version probe) with error-signature
//!   classification.
//! - [`dispatch`] — isolated, timeboxed subprocess dispatch + vote parsing.
//! - [`worker`] — the detached queue/poll worker (`queue` is non-blocking; `poll`
//!   reads the ledger). The headline (ADR-0002).
//! - [`synthesis`] — 3-layer synthesis by RISK CONVERGENCE (agreement count, never
//!   averaged confidence).
//! - [`rank`] — a local ranking projection (the `wicked-memory` seam; full memory
//!   integration is a follow-up — ADR-0003).
//! - [`store`] — the operational ledger (in-memory + optional JSON persistence).
//!
//! Everything offline + deterministic: the subprocess seams ([`council_core::Prober`],
//! [`council_core::Dispatcher`]) are injectable so `cargo test` shells fake CLIs, not
//! real LLMs.

pub use council_core;

pub mod dispatch;
pub mod ids;
pub mod probe;
pub mod rank;
pub mod registry;
pub mod store;
pub mod synthesis;
pub mod worker;

mod bus;
pub use bus::FileEventSink;

use std::path::PathBuf;

/// Default base directory for the engine's local state
/// (`~/.local/share/wicked-council/`), used for the ledger + ranking projection.
/// Falls back to the system temp dir if no home is found.
pub fn default_state_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .map(|home| home.join(".local").join("share").join("wicked-council"))
        .unwrap_or_else(|| std::env::temp_dir().join("wicked-council-state"))
}

/// Derive the ranking `work_kind` from a task's criteria: the first criterion, or
/// `"general"` if none. The work-kind taxonomy is intentionally seedable (a known
/// open question — ARCHITECTURE §8.5); first-criterion is a deterministic default.
pub fn work_kind_for(criteria: &[String]) -> String {
    criteria
        .first()
        .map(|c| c.trim().to_lowercase())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "general".to_string())
}
