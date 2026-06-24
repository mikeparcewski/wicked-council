# wicked-council — Architecture

**Status:** design. Shared contracts in [`../wicked-governance/docs/REUSE-MAP.md`](../wicked-governance/docs/REUSE-MAP.md); decisions in [`docs/adr/`](docs/adr/).

wicked-council is the **Rust** member of the estate (the engine family: `estate` → `memory` → `knowledge` → `overlay`). It owns **discovery + isolated execution + the detached queue/poll worker + synthesis**. It reuses `wicked-memory` for CLI rankings and `wicked-bus` for events. The discipline mirrors the Rust engines: a `*-core` types/traits crate locked before fan-out, local-first SQLite, bounded everything, **confidence + provenance on every ranking — never a heuristic presented as fact.**

The original is wicked-garden's council (Python: `agents/jam/council.md`, `scripts/jam/agentic_cli_registry.py`, `scripts/jam/detect_clis.py`). That is the **pattern**; this is a Rust reimplementation that adds discovery, a user-extensible registry, the detached worker, and memory ranking.

## 1. What it owns vs. reuses

| Concern | Owner | Where |
|--------|-------|-------|
| CLI registry record + built-in registry | **own** | `council-core` (`AgenticCli`) + `crates/wicked-council/src/registry.rs` |
| User-extensible registry (TOML merge) | **own** | `~/.config/wicked-council/clis.toml`, probed-on-load |
| Two-stage detection (PATH scan + headless probe) | **own** | `crates/wicked-council/src/probe.rs` |
| Isolated parallel dispatch + 4-question scaffold | **own** | `crates/wicked-council/src/dispatch.rs` |
| **Detached worker + queue/poll state** | **own** | `crates/wicked-council/src/worker.rs` |
| 3-layer synthesis (votes → matrix → verdict) | **own** | `crates/wicked-council/src/synthesis.rs` |
| Task / run / vote / ranking ledger | **own** | local SQLite |
| Per-`(cli × work-kind)` ranking memory | **reuse** | `wicked-memory` (salience/decay, recall) |
| Event emission/consumption | **reuse** | `wicked-bus` (fire-and-forget) |
| Transcript-as-evidence (optional) | **reuse (seam)** | `wicked-vault` adapter |

Council stores **no ranking math of its own beyond what feeds memory** — the rise/fall of "best CLI for X" is `wicked-memory`'s salience/decay, exactly as governance stores no policy text of its own (reuse map §3.4, "don't build a third storage layer"). The local SQLite is the **operational ledger** (what was queued, who voted, the verdict), not a second memory store.

## 2. Crate topology (spine before fan-out)

Cargo `[workspace]` + `[workspace.package]` (edition 2024, MIT, `resolver = "3"`), `members = ["crates/*"]`, mirroring `wicked-memory`'s layout. The `*-core` crate is **locked before any fan-out** — every other crate depends on its types and traits, so they can be built in parallel against a stable contract.

```
wicked-council/
├── Cargo.toml                      # [workspace] + [workspace.package] + [workspace.dependencies]
└── crates/
    ├── council-core/               # types + traits — LOCKED FIRST, no I/O, no subprocess
    │     AgenticCli, CliRegistry, CouncilTask, Probe outcome, Vote, Verdict,
    │     Ranking; traits: Prober, Dispatcher, RankStore, EventSink
    ├── wicked-council/             # the engine + the `wicked-council` CLI (clap)
    │     registry · probe · dispatch · worker (queue/poll) · synthesis · SQLite ledger
    └── wicked-council-mcp/         # thin MCP/skill surface the agent calls (shells the engine)
```

Optional later: `wicked-council-py` / `-ts` bindings (excluded from the workspace gate, built standalone — the memory pattern). The CI gate runs on the default feature set so it pulls no network and stays deterministic.

### core types (the locked contract — sketch)

```rust
// council-core — no subprocess, no SQLite, no bus; pure types + traits.
pub struct AgenticCli {
    pub key: String, pub display_name: String, pub binary: String, pub vendor: String,
    pub category: Category,                 // AgenticCoder | Chat | LocalRunner
    pub headless_invocation: String,        // template with {PROMPT} (and {MODEL})
    pub input_mode: InputMode,              // PromptArg | Stdin | AtFile | MessageFile | ModelArg
    pub model_flag_style: ModelFlagStyle,
    pub version_probe: Vec<String>,         // argv that prints a version (collision disambiguation)
    pub auth_hint: String,
    pub install: BTreeMap<String, String>,  // {darwin,linux,generic}
    pub trust_flags: Vec<String>,           // appended for headless runs (no interactive prompt)
    pub alt_binaries: Vec<String>,
    pub confidence: Confidence,             // Verified | ConfirmOnProbe
    pub enabled_for_council: bool,
}

pub struct CouncilTask { pub id: Ulid, pub topic: String, pub options: Vec<String>,
                         pub criteria: Vec<String>, pub session_id: String, pub deadline: Instant }
pub struct Vote   { pub cli: String, pub recommendation: String, pub top_risk: String,
                    pub change_my_mind: String, pub disqualifier: Option<String>,
                    pub confidence: Confidence, pub provenance: String }   // provenance: which CLI, version, isolation
pub struct Verdict { pub task_id: Ulid, pub kind: VerdictKind,            // Consensus { for, n, m } | NoConsensus { fault_lines }
                     pub agreement_ratio: f32, pub risk_convergence: Vec<(String, u8)> }

pub trait Prober    { fn probe(&self, cli: &AgenticCli) -> ProbeOutcome; }   // {usable, reason, version}
pub trait Dispatcher{ fn dispatch(&self, cli: &AgenticCli, scaffold: &Path) -> RunResult; }
pub trait RankStore { fn record(&self, cli: &str, kind: &str, signal: RankSignal);
                      fn best_for(&self, kind: &str, top: usize) -> Vec<Ranking>; } // wicked-memory adapter
pub trait EventSink { fn emit(&self, event: &str, payload: &serde_json::Value); }    // wicked-bus, no-op if absent
```

Traits are the seams: the real `Prober`/`Dispatcher` shell subprocesses; tests inject fakes so `cargo test` stays offline and deterministic.

## 3. The registry + two-stage probe model

The garden's lesson, preserved: **a binary on `PATH` is not a usable seat.** Detection has two stages.

```
              registry (built-in ∪ ~/.config/wicked-council/clis.toml)
                                   │
   ┌──────────────── STAGE 1: PATH scan ────────────────┐
   │  shutil.which-equivalent over binary + alt_binaries  │   pure, no subprocess → "detected"
   └───────────────────────────┬────────────────────────┘
                               │
   ┌──────────────── STAGE 2: headless PROBE ───────────┐
   │  render headless_invocation on a trivial prompt      │
   │  ("Reply with the single word: pong"), append        │   subprocess, bounded → "usable" | "unusable: <reason>"
   │  trust_flags, classify stdout+stderr                 │
   └───────────────────────────┴────────────────────────┘
```

- **Built-in registry** ships the verified CLIs (claude, codex, gemini, copilot, opencode, pi, aider, goose, cursor-agent, amp, droid, qwen, ollama, llm, aichat, mods, sgpt, q, …) with their `headless_invocation`, `input_mode`, `trust_flags`, `version_probe`, `auth_hint`, `install`, and `confidence`. **User TOML** is merged on load; user records default to `confirm-on-probe` so the probe verifies their headless flag before the council relies on them. This is the de-drift source of truth — flags are encoded, never re-derived per call.
- **Error-signature classification.** A `confirm-on-probe` or installed-but-broken CLI fails recognisably. The probe matches the combined output against ordered signatures and labels *why* the seat is unusable, so the agent hears "codex: auth revoked" not a generic failure:

  | reason class | signal (examples) |
  |---|---|
  | `auth` | 401/403, "not logged in", "invalid api key", "re-authenticate" |
  | `no-provider` | "no provider configured", "set …_API_KEY", "run … configure" |
  | `daemon-down` | "connection refused", "is the server running", "no such model, try pulling" (ollama) |
  | `quota` | "rate limit", 429, "insufficient credits", 402 |
  | `timeout` | the per-CLI deadline elapsed |
  | `error` | non-zero exit, no recognised signature (never silently trusted) |

- **Collision disambiguation.** `grok` (xAI vs community), `agent`, `forge`, `q` (renamed `kiro-cli` Nov 2025) collide on binary name; the probe captures each `version_probe` string to tell them apart. Confidence + provenance, never a guess (reuse map §5).

## 4. The detached worker + queue/poll state (the headline)

The garden agent runs the subprocesses itself and stays resident. wicked-council severs that: the agent's only synchronous act is `queue`, which **persists a `CouncilTask`, emits `wicked.council.requested`, and returns a `task_id` at once.** A detached Rust worker (async, e.g. tokio) owns the subprocess fan-out from there.

```
agent                worker (detached, async)                          bus / ledger
  │  queue ───────────► persist task (state=queued) ───────────────────► emit wicked.council.requested
  │ ◄─ {task_id} ──────  (agent RETURNS — no longer in-context)
  │                      dispatch() all usable CLIs in parallel,
  │                      each isolated + timeboxed (state=running)
  │                      poll_results(): collect votes as they land
  │                      check_timeout(): bound the slowest seat
  │                      synthesize → Verdict (state=voted | timed_out) ─► emit wicked.council.voted {agreement_ratio}
  │                                                                        record rankings → emit wicked.cli.ranked
  │  poll(task_id) ────► read ledger state ──────────────────────────────► {state, verdict?}
  │ ◄─ {verdict} ──────  (cheap status read; agent spent ~0 tokens waiting)
```

**Worker surface** (on the engine, behind the `Dispatcher` seam): `dispatch(task)` starts the fan-out; `poll_results(task_id)` returns votes-so-far + counts; `check_timeout(task_id)` transitions stragglers to `timed_out` so the verdict is never blocked by one hung CLI (e.g. cursor-agent `-p` is known to hang — the per-CLI timeout bounds it). State machine: `queued → running → {voted | timed_out | failed}`. The agent re-enters only to `poll` (or reacts to `wicked.council.voted` off the bus). **This is the falsifier made structural** (reuse map §6.2): nothing in the dispatch path requires the requesting agent to be resident. See ADR-0002.

## 5. Isolation + scaffold + 3-layer synthesis (the preserved pattern)

**Isolation (non-negotiable).** Each CLI runs in its **own tempdir**, **in parallel**, under a **per-CLI timeout**, with **stdin from `/dev/null`**, and its registry `trust_flags` appended so it never blocks on a permission/trust/git-repo prompt. **No CLI sees another's output.** Local runners get a longer timeout (cold model load); a CLI needing a model we can't guess (ollama with no model) is reported, not guessed-at.

**Fixed 4-question scaffold** — written to a temp file once (avoids shell-quoting issues with apostrophes/special chars in the topic), delivered per the record's `input_mode` (`prompt-arg` → substitute `{PROMPT}`; `stdin` → pipe; `at-file`/`message-file` → attach):

1. **RECOMMENDATION** — which option, and the trade-offs.
2. **TOP RISK** — the single biggest risk in the recommended option.
3. **WHAT WOULD CHANGE YOUR MIND** — the evidence/condition that reverses it.
4. **DISQUALIFIER** — is any option fundamentally unviable? If all viable, "None."

**Quorum** (counted over **usable external** CLIs, never raw detections): `0` → fall back to in-process subagents (weaker diversity — labelled as such); `1` → "single guest" warning; `2+` → full council.

**3-layer output:**
- **(a) Raw votes** — each `{cli, recommendation, top_risk, change_my_mind, disqualifier, confidence, provenance}`, presented separately, isolation stated, no editorial gloss.
- **(b) Synthesis matrix** — model × recommendation × top-risk × disqualifier, plus **risk convergence** (which risks 3+ CLIs cite vs 1–2).
- **(c) Verdict** — `Consensus {for, n-m}` or `NoConsensus {fault_lines}`, copy-pasteable.

**Consensus is measured by RISK CONVERGENCE** (3+ CLIs citing the same risk = high signal), **NOT by averaging uncalibrated model confidence numbers** — the cardinal rule carried from the garden template. `agreement_ratio ∈ [0.0, 1.0]` is emitted on `wicked.council.voted`.

## 6. Storage (owned: the operational ledger)

Local-first SQLite (the estate default), `PRAGMA user_version` migrations. The ledger records *what happened*; rankings live in `wicked-memory`, not here.

```sql
-- queued/dispatched councils
tasks(task_id TEXT PK, topic TEXT, options TEXT, criteria TEXT, session_id TEXT,
      state TEXT,                      -- queued|running|voted|timed_out|failed
      deadline_at TEXT, created_at TEXT, verdict_kind TEXT, agreement_ratio REAL,
      transcript_ref TEXT)             -- optional vault evidence_id

-- one row per CLI invocation in a task (the isolation + probe record)
runs(run_id TEXT PK, task_id TEXT, cli_key TEXT, cli_version TEXT,
     usable INT, unusable_reason TEXT, -- auth|no-provider|daemon-down|quota|timeout|error
     started_at TEXT, finished_at TEXT, latency_ms INT, exit_code INT,
     FOREIGN KEY(task_id) REFERENCES tasks(task_id))

-- one row per collected vote (the 4 scaffold answers, parsed)
votes(vote_id TEXT PK, run_id TEXT, recommendation TEXT, top_risk TEXT,
      change_my_mind TEXT, disqualifier TEXT, confidence TEXT, provenance TEXT,
      FOREIGN KEY(run_id) REFERENCES runs(run_id))

-- a local mirror of what we pushed to wicked-memory (cache/audit; memory is source of truth)
rankings(cli_key TEXT, work_kind TEXT, success INT, agreement_with_consensus REAL,
         latency_ms INT, cost_signal REAL, updated_at TEXT,
         PRIMARY KEY(cli_key, work_kind))

meta(k TEXT PK, v TEXT)   -- schema_version
```

`rankings` is a projection for fast local `rank` answers and an audit trail of what was written to memory; if it's lost, `wicked-memory` recall still answers "best CLI for X" (slower). Cache, not fork — the §3.4 rule.

## 7. Seams (only these touch the outside)

- **`wicked-memory` (RankStore)** — after each council, `record(cli, work_kind, {success, agreement_with_consensus, latency, cost-signal})` as a memory entry so rankings rise/fall with salience/decay; `best_for(kind, top)` is a memory recall. Council **writes**; agent/council **read** (reuse map §3.4). Degrade: if memory is absent, fall back to the local `rankings` projection.
- **`wicked-bus` (EventSink)** — emit `wicked.council.requested` (`council.request`), `wicked.council.voted` (`council.verdict`, payload = ids + counts + `agreement_ratio`, **never raw model text**), `wicked.cli.ranked` (`council.ranking`). Fire-and-forget; **degrade to no-op if the bus is absent** (reuse map §3.2). Idempotent on `idempotency_key`.
- **`wicked-vault` (optional adapter)** — record the council transcript as tamper-evident evidence (`transcript_ref`), so "the council reached this verdict" is verifiable later. Optional 🔌 (reuse map §4) — degrade cleanly if no vault.
- **Subprocess boundary** — the CLIs themselves, run under isolation (§5). Treated as untrusted output (one registry entry, Open Interpreter, *executes code by design* — output is never trusted, never re-run).

## 8. Open questions (honest)

1. **Token/context burden** (reuse map §6.2) — the dominant risk and the reason this exists. The detached worker + queue/poll (§4) is the mitigation. *Falsifier:* if the agent must stay resident to collect outputs, the design failed. This becomes a test: the dispatch path must run to a `voted` state with the requesting agent absent.
2. **Probe cost vs. freshness.** Probing every CLI on every `queue` is expensive (each probe is a real subprocess). Open: cache probe results with a short TTL per `(binary, version)` and re-probe lazily? A stale "usable" that has since lost auth would seat a dead CLI — caught at dispatch as a `timed_out`/`error` run, but it wastes a seat. Needs a TTL spec + an antagonist test.
3. **Worker runtime + lifecycle.** Is the detached worker a long-lived daemon, a per-task spawned process, or a thread pool inside a resident service? The garden retired its `daemon/council.py` HTTP daemon as unmaintained — we must not re-derive that mistake. Likely a spawned worker writing to the SQLite ledger that `poll` reads, but the supervision/restart story is unresolved (ADR-0002 records the seam, not the runtime).
4. **Cost-signal calibration.** `cost-signal` in the ranking feeds "best CLI for X", but CLIs report cost inconsistently (some not at all). Risk: ranking skews toward CLIs that simply don't report cost. Open: treat missing cost as a neutral prior, not zero; needs a worked spec so a free-but-weak CLI doesn't out-rank a paid-but-strong one purely on cost.
5. **Work-kind taxonomy.** Memory ranking is per-`(cli × work-kind)` — but who defines `work-kind` (code-review, architecture, security, …)? If it's free-text, recall fragments; if it's a fixed enum, it can't grow. Likely a small seed enum the user extends, mirroring the registry's extensibility — but unresolved.
