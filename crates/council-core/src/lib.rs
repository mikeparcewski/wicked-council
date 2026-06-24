//! # council-core — the locked spine
//!
//! Types + traits only. **No behavior, no I/O, no subprocess, no SQLite, no bus.**
//! This crate is locked *before* fan-out so every other crate (engine, CLI) builds
//! against a stable contract — the estate Rust-family discipline (`*-core` first).
//!
//! See `../../ARCHITECTURE.md` §2 for the authoritative type/trait sketch and
//! `../../../wicked-governance/contracts/events.json` for the locked event catalog.
//!
//! Fields here use only `String`/`Vec`/`Option` + small enums so the spine carries
//! no premature dependency on `ulid`/`tokio`/`std::time` — the engine layers those on.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The three bus events this app **produces**, per the shared catalog
/// (`wicked-governance/contracts/events.json`, producer == "wicked-council").
///
/// The contract test (`tests/contract.rs`) asserts this set equals the catalog's
/// `wicked-council` producer events exactly, in both directions.
pub const COUNCIL_EVENTS: [&str; 3] = [
    "wicked.council.requested",
    "wicked.council.voted",
    "wicked.cli.ranked",
];

// ---------------------------------------------------------------------------
// Enums (small, serde-friendly classifiers)
// ---------------------------------------------------------------------------

/// What kind of CLI seat this is. Local runners get a longer dispatch timeout
/// (cold model load), per ARCHITECTURE §5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// An agentic coding CLI (claude, codex, gemini, …).
    #[default]
    AgenticCoder,
    /// A chat-style CLI (llm, aichat, mods, …).
    Chat,
    /// A local model runner (ollama, …) — slower cold start.
    LocalRunner,
}

/// How the scaffold prompt is delivered to the CLI process.
///
/// Only `PromptArg` and `Stdin` are *dispatched* in this batch; the others are
/// carried so the registry record is faithful and forward-compatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputMode {
    /// Substitute the prompt into `{PROMPT}` in `headless_invocation`.
    #[default]
    PromptArg,
    /// Pipe the prompt on stdin (template should read stdin).
    Stdin,
    /// Attach the prompt as a file referenced by `{PROMPT}` (path substituted).
    AtFile,
    /// Attach the prompt as a message file referenced by `{PROMPT}` (path substituted).
    MessageFile,
}

/// How much we trust the record's `headless_invocation` before relying on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Confidence {
    /// Shipped + hand-verified flags.
    Verified,
    /// User-supplied or uncertain — the probe must confirm the headless flag first.
    #[default]
    ConfirmOnProbe,
}

/// Why a detected CLI is **not** a usable seat. Ordered roughly by how the probe
/// classifies combined stdout+stderr (ARCHITECTURE §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnusableReason {
    /// 401/403, "not logged in", "invalid api key", "re-authenticate".
    Auth,
    /// "no provider configured", "set …_API_KEY", "run … configure".
    NoProvider,
    /// "connection refused", "is the server running", "no such model".
    DaemonDown,
    /// "rate limit", 429, "insufficient credits", 402.
    Quota,
    /// The per-CLI deadline elapsed.
    Timeout,
    /// Not detected on PATH at all.
    NotFound,
    /// Non-zero exit / unrecognised signature (never silently trusted).
    Error,
}

/// The lifecycle state of a queued council, mirrored in the ledger (ARCHITECTURE §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskState {
    /// Persisted, not yet picked up by the worker.
    Queued,
    /// The detached worker is dispatching CLIs.
    Running,
    /// A verdict was synthesized.
    Voted,
    /// The deadline elapsed before enough votes landed.
    TimedOut,
    /// The council could not run (e.g. no usable CLIs).
    Failed,
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// A registry record for one agentic/chat/local-LLM CLI seat.
///
/// This is the de-drift source of truth (ADR-0001): flags are encoded here, never
/// re-derived per call. Built-in records ship `Verified`; user TOML records default
/// to `ConfirmOnProbe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgenticCli {
    /// Stable registry key (e.g. "codex", "gemini").
    pub key: String,
    /// Human-facing name.
    pub display_name: String,
    /// The binary name resolved on `PATH`.
    pub binary: String,
    /// Headless invocation template (contains `{PROMPT}`).
    pub headless_invocation: String,
    /// What kind of seat this is.
    #[serde(default)]
    pub category: Category,
    /// How the prompt is delivered.
    #[serde(default)]
    pub input_mode: InputMode,
    /// argv that prints a version (collision disambiguation). Empty = skip probe.
    #[serde(default)]
    pub version_probe: Vec<String>,
    /// Flags appended for headless runs so the CLI never blocks on a prompt.
    #[serde(default)]
    pub trust_flags: Vec<String>,
    /// Alternate binary names to also scan on PATH.
    #[serde(default)]
    pub alt_binaries: Vec<String>,
    /// Trust level for the headless flag before the council relies on it.
    #[serde(default)]
    pub confidence: Confidence,
    /// Whether this seat may be convened.
    #[serde(default = "default_true")]
    pub enabled_for_council: bool,
}

fn default_true() -> bool {
    true
}

/// A council request: a topic, the options under consideration, and the criteria.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CouncilTask {
    /// Task identifier (sortable id string assigned by the engine).
    pub id: String,
    /// The decision topic.
    pub topic: String,
    /// The options being weighed.
    pub options: Vec<String>,
    /// The evaluation criteria (e.g. "blast-radius", "operational-cost").
    pub criteria: Vec<String>,
    /// The requesting agent's session id.
    pub session_id: String,
}

/// The outcome of a two-stage probe of one CLI (ARCHITECTURE §3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeOutcome {
    /// The CLI key probed.
    pub cli: String,
    /// Whether the CLI is a usable council seat (detected AND answered).
    pub usable: bool,
    /// Why it is unusable, if it is not.
    pub reason: Option<UnusableReason>,
    /// The resolved path on PATH, if detected.
    pub resolved_path: Option<String>,
    /// The captured version string, if a version probe ran.
    pub version: Option<String>,
}

/// One CLI's answer to the fixed 4-question scaffold.
///
/// Confidence is **never** an averaged model number — consensus is measured by
/// risk convergence (ARCHITECTURE §5). `provenance` records which CLI/version/isolation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vote {
    /// The CLI that produced this vote.
    pub cli: String,
    /// The recommended option + trade-offs.
    pub recommendation: String,
    /// The single biggest risk in the recommendation.
    pub top_risk: String,
    /// The evidence/condition that would reverse it.
    pub change_my_mind: String,
    /// Any option deemed fundamentally unviable (None = all viable).
    pub disqualifier: Option<String>,
    /// The CLI's self-reported confidence label (carried, never averaged into the verdict).
    #[serde(default)]
    pub confidence: Confidence,
    /// Which CLI, which version, run under what isolation.
    pub provenance: String,
}

/// The synthesized council verdict for a task.
///
/// `kind` is the copy-pasteable summary string ("Consensus: A (2/2)" /
/// "NoConsensus: A vs B"); structured fields carry the machine-readable shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verdict {
    /// The task this verdict belongs to.
    pub task_id: String,
    /// Human/machine summary: "Consensus" | "NoConsensus" prefix.
    pub kind: String,
    /// `true` when a strict majority of votes converge on one recommendation.
    pub consensus: bool,
    /// The recommendation the most votes converged on (the winner), if any.
    pub winning_recommendation: Option<String>,
    /// Agreement ratio in `[0.0, 1.0]`: winning vote count / total votes.
    /// Emitted on `wicked.council.voted`. Counts agreement, NOT averaged confidence.
    pub agreement_ratio: f32,
    /// Risk convergence: each distinct `top_risk` and how many CLIs cited it,
    /// most-cited first. The high-signal axis (ARCHITECTURE §5).
    pub risk_convergence: Vec<(String, u32)>,
    /// Recommendations cited by a minority (the dissent / fault lines).
    pub dissent: Vec<String>,
}

/// A per-`(cli × work-kind)` ranking entry returned by [`RankStore::best_for`].
///
/// Carries a score **and provenance** — never a bare number (ADR-0003 / §5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ranking {
    /// The CLI key.
    pub cli: String,
    /// The work-kind this ranking is for.
    pub work_kind: String,
    /// Score in `[0.0, 1.0]` — a success-rate signal, not a model confidence.
    pub score: f32,
    /// Number of observations behind the score (cold-start honesty).
    pub n: u32,
    /// Human-readable provenance ("agreement_with_consensus↑, latency↓").
    pub provenance: String,
}

/// One outcome observation recorded after a council, per participating CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankSignal {
    /// Did the CLI produce a usable vote?
    pub success: bool,
    /// Did the CLI's recommendation agree with the eventual consensus?
    pub agreement_with_consensus: bool,
    /// How long the dispatch took.
    pub latency_ms: u64,
}

// ---------------------------------------------------------------------------
// Traits (the seams — real impls live in the engine; tests inject fakes)
// ---------------------------------------------------------------------------

/// Stage-2 usability probe: does this CLI actually answer (not merely exist)?
///
/// The real implementor shells a subprocess; tests inject a fake so `cargo test`
/// stays offline + deterministic.
pub trait Prober {
    /// Probe one CLI; returns the classified outcome.
    fn probe(&self, cli: &AgenticCli) -> ProbeOutcome;
}

/// Isolated, timeboxed dispatch of the 4-question scaffold to one CLI.
pub trait Dispatcher {
    /// Dispatch the scaffold to one CLI and collect its vote (`None` on failure/timeout).
    fn dispatch(&self, cli: &AgenticCli, task: &CouncilTask) -> Option<Vote>;
}

/// Per-`(cli × work-kind)` ranking memory (the `wicked-memory` adapter seam).
///
/// In this batch the impl is a local JSON projection; full `wicked-memory`
/// integration (salience/decay) is a follow-up (ADR-0003).
pub trait RankStore {
    /// Record an outcome signal for a CLI on a kind of work.
    fn record(&self, cli: &str, work_kind: &str, signal: &RankSignal);
    /// Return the top-N rankings for a kind of work, best first.
    fn best_for(&self, work_kind: &str, top: usize) -> Vec<Ranking>;
}

/// Event emission seam (the `wicked-bus` adapter); **degrades to no-op if absent**.
pub trait EventSink {
    /// Emit an event by name with a JSON payload. Fire-and-forget.
    fn emit(&self, event: &str, payload: &serde_json::Value);
}

/// A trivial no-op [`EventSink`] used when the bus is absent (degrade cleanly, §7).
#[derive(Debug, Default, Clone)]
pub struct NoopEventSink;

impl EventSink for NoopEventSink {
    fn emit(&self, _event: &str, _payload: &serde_json::Value) {}
}

/// Helper kept on the spine so install-hints round-trip in the registry record
/// without forcing the engine to know the map shape. Empty by default.
pub type InstallHints = BTreeMap<String, String>;
