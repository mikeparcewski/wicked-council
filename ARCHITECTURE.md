# wicked-council — Architecture

A registry-driven multi-CLI council, shipped as a single Rust crate on the shared **wicked-estate** store: discover/probe real CLIs, queue a question and walk away, poll later for a risk-convergence verdict.

**Status:** built · `cargo test` 26 passed · `clippy -D warnings` clean. Real CLIs (`claude`/`agy`/`pi`) probed + convened. Decisions in [`docs/adr/`](docs/adr/); refreshed overview in [`README.md`](README.md).

## What it owns vs reuses

| Concern | Owner | Where |
|---|---|---|
| CLI registry record + built-in roster | **own** | `types::AgenticCli`, `registry.rs` |
| User-extensible registry (TOML merge) | **own** | `registry::load` (`~/.config/wicked-council/clis.toml`) |
| Two-stage detection (PATH scan + headless probe) | **own** | `probe.rs` (`RealProber`, `which`, `classify`) |
| Isolated dispatch + 4-question scaffold | **own** | `dispatch.rs` (`RealDispatcher`, `render_scaffold`, `parse_vote`) |
| Non-blocking queue/poll worker | **own** | `worker.rs` (`Worker`, `run_council`) |
| Synthesis by risk convergence | **own** | `synthesis.rs` (`synthesize`, `build_matrix`) |
| Per-`(cli × work-kind)` ranking | **own (seam)** | `types::RankStore` → `store::EstateRankStore` |
| Domain types + seam traits | **own** | `types.rs` |
| Estate persistence (store/emit) | **reuse** | `wicked-apps-core` (`SqliteStore`, `emit_event`) over `wicked-estate` |
| Event emission | **reuse** | `wicked-apps-core` emit seam → `wicked-bus` (`bus.rs`) |

> The standalone `council-core` types/traits crate from the design era **was folded into `types.rs`** — there is no separate `-core` crate in this repo. The wicked-apps workspace already locks its spine in `wicked-apps-core`, so council's types live directly in the `wicked-council` lib (`types.rs` carries types + traits only — no I/O, no subprocess, no SQLite, no bus).

## Data model on the estate store

Persistence rides on the shared estate `SqliteStore` (via `wicked-apps-core`). `store.rs` **replaced the old local-JSON ledger and JSON rank projection** — three domain objects map onto estate `Node`s with `to_node`/`from_node` round-trips, identity minted by `wicked_apps_core::synthetic_symbol(kind, id)`:

- **Council task** → `Node(NodeKind::Other("council_task"))` (`wicked_apps_core::COUNCIL_TASK`). Metadata carries `{id, topic, options, criteria, state, session_id, convened, votes}`.
- **Verdict** → `Node(NodeKind::Other("council_verdict"))` (`COUNCIL_VERDICT`), **plus a task → verdict edge** `Edge(kind = Other("decides"))` (`DECIDES`) so the graph links each decision to its task. One verdict per task (its stable id is the `task_id`).
- **Per-`(cli × work-kind)` ranking** → `Node(NodeKind::Other("cli_ranking"))` (`CLI_RANKING`), one node per pair, holding the accumulated `Tally {n, successes, agreements, latency_ms_sum}`. This is what replaces the old JSON rank projection.

`bus.rs` likewise uses **wicked-apps-core's emit seam, not a JSONL file**: `EmitSink` publishes through `wicked_apps_core::emit::emit_event` (which shells the canonical `wicked-bus emit` CLI, fire-and-forget, dead-lettering loudly on failure). Payloads are coarse — counts and ids only, never raw vote text.

## Modules

- **`registry`** — the built-in verified roster (`claude`, `agy`, `pi`) ∪ an optional user TOML merged on load (user records default to `ConfirmOnProbe`; on key collision the user record wins). The `AgenticCli` record is the de-drift source of truth — flags are encoded, never re-derived per call.
- **`probe`** — two-stage detection. Stage 1 is a pure `which`-equivalent PATH scan over `binary` ∪ `alt_binaries` (no subprocess). Stage 2 runs the record's `version_probe` argv bounded + isolated (stdin from null, std-only watcher loop — no tokio) and `classify`es combined stdout+stderr into an `UnusableReason` (`auth` / `no-provider` / `daemon-down` / `quota` / `timeout` / `not-found` / `error`). A binary on PATH is not a usable seat until stage 2.
- **`dispatch`** — isolated subprocess per CLI: its own tempdir, stdin from null, a per-CLI timeout (longer for `Category::LocalRunner`), and `trust_flags` appended so it never blocks on a prompt. The fixed 4-question scaffold (`render_scaffold`) is delivered per the record's `InputMode` (`prompt-arg` / `stdin` / `at-file` / `message-file`); the template is tokenized into argv directly (no shell) to sidestep quoting foot-guns. `parse_vote` reads `KEY: value` lines back into a `Vote`.
- **`worker`** — the non-blocking queue/poll state machine (see below).
- **`synthesis`** — 3-layer output by risk convergence (see below).
- **`store`** — estate-backed persistence and the in-memory `Ledger` (`EstateHandle`, `EstateRankStore`, node mappers).
- **`bus`** — the coarse emit seam (`EmitSink`) and `NoopEventSink` for read-only paths.

## The non-blocking model

The headline. `Worker::queue(task)` is **non-blocking**: it persists the task as `Queued` (a `COUNCIL_TASK` node), emits `wicked.council.requested`, spawns a **detached `std::thread`**, and **returns `(task_id, JoinHandle)` immediately** — the requesting agent is free, spending no tokens waiting. The spawned thread runs `run_council` (a free function holding only cloned `Arc` handles, never `&self`, so structurally nothing in the fan-out needs the agent resident): dispatch each roster CLI in isolation → collect votes → `synthesize` → record per-CLI rank signals → persist the verdict (`COUNCIL_VERDICT` node + `DECIDES` edge) → emit `wicked.council.voted` + `wicked.cli.ranked`.

`Worker::poll(task_id)` is a cheap status read of the shared `Ledger` returning `PollStatus {state, returned, pending, verdict?}`. State machine: `Queued → Running → {Voted | TimedOut | Failed}` (empty roster ⇒ `Failed`; all seats abstain/timeout ⇒ `TimedOut`). `queue_blocking` (`join`s the thread) exists only for deterministic tests.

*Proven non-blocking* (`tests/council_e2e.rs::e2e_queue_is_non_blocking_then_poll_to_verdict_persisted`): two fake CLIs each `sleep 2`, yet `queue` returns in **< 800 ms** — a blocking implementation would take ≥ 2 s — and a later `poll` retrieves the synthesized verdict, with the task + verdict + rankings then asserted retrievable straight from the estate store as nodes.

> Dispatch is currently **sequential** inside `run_council` (the contract is "the agent isn't resident", not "maximally parallel"); the isolation makes each dispatch independent, so parallelism is a straightforward follow-up. The shared `Arc<Mutex<..>>` ledger is for live coordination between the worker thread and `poll`; the durable records live on the estate store.

## Synthesis

**Consensus is measured by risk convergence, not by averaging model confidence** — the cardinal rule. `synthesize` builds a matrix (`build_matrix`) of recommendation counts and `top_risk` counts (free text normalised: lowercased, trimmed, whitespace collapsed; empty risks dropped), then:

- **winner** = the recommendation with the most votes (deterministic name tie-break);
- **`agreement_ratio`** = winning vote count / total votes, in `[0.0, 1.0]` — emitted on `wicked.council.voted`;
- **consensus** = a strict majority (`winning_count * 2 > total`);
- **`risk_convergence`** = each distinct `top_risk` with how many CLIs cited it, most-cited first (the high-signal axis);
- **`dissent`** = the non-winning recommendations (fault lines).

A `Vote`'s self-reported `confidence` label is carried for provenance but **never averaged into the verdict**. Rankings (`EstateRankStore`) are likewise plain success/agreement rates, never a model confidence; every `Ranking` carries provenance.

## Build

```sh
cargo test                                  # 26 passed
cargo clippy --all-targets -- -D warnings   # clean
```

Single crate, edition 2021. Depends on `wicked-apps-core` and `wicked-estate` (`wicked-estate-core` / `wicked-estate-store`) by path locally; pin published versions at release (as `wicked-memory` pins `wicked-estate-core`). The default-feature build pulls no network and stays deterministic — hermetic tests use `SqliteStore::in_memory` and inject fakes behind the `Prober` / `Dispatcher` / `RankStore` / `EventSink` seams.
