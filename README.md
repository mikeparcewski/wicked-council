# wicked-council

**A council of real CLIs that votes while your agent does something else.** Discover the agentic/chat/local LLM CLIs actually installed on this machine, probe which ones *work* (not just exist), dispatch a question to them in isolation — then let the agent **queue the work and walk away**, polling later for a verdict instead of sitting in-context burning tokens. Each CLI's vote carries confidence + provenance; over time the council learns *which CLI is best for which kind of work*.

> **Status: design — not built.** This repo currently contains the design (`README`, `ARCHITECTURE`, `docs/adr/`) and references the shared spine in [`../wicked-governance/docs/REUSE-MAP.md`](../wicked-governance/docs/REUSE-MAP.md). No code, no tests, no green to claim. The next gate is a scaffold that compiles with `cargo build --workspace` at 0 warnings + a `council-core` types/traits crate locked before fan-out. **Falsifier for "this design is sound": if the agent must stay resident in-context to collect CLI outputs, the design failed** (reuse map §6.2). The whole point is queue-and-poll: the agent emits a request and *returns*; a detached worker does the subprocess fan-out; the agent polls for the verdict later.

---

## Why

wicked-garden already proved the *council* idea: convene several independent LLM CLIs, ask them all the same fixed questions, and synthesize a verdict by **risk convergence** — not by averaging uncalibrated model confidence. That template (Python, `agents/jam/council.md` + `scripts/jam/agentic_cli_registry.py` + `detect_clis.py`) is the **pattern** this repo reimplements. wicked-council keeps the pattern and fixes three things the original couldn't do:

1. **No precanned CLI list.** The garden registry hardcodes ~30 CLIs. wicked-council **discovers** what's installed and **probes** each for usability, and lets the *user* add their own CLIs via a TOML registry. A binary on `PATH` is not a usable seat — it can be auth-revoked (401), have no provider configured, or a dead local daemon. Probing is the difference between "installed" and "the council can get a real answer out of it" (ADR-0001).
2. **Token/context relief.** In the garden, the orchestrating agent runs every subprocess *itself* and stays resident to collect output — expensive in tokens and context, and it blocks. wicked-council moves the heavy subprocess fan-out into a **detached Rust worker**: the agent emits `wicked.council.requested` and **returns**; the worker dispatches the CLIs in the background and emits `wicked.council.voted` when done (or on timeout); the agent **polls** the bus / a status API for the verdict (ADR-0002). This is the headline improvement.
3. **Memory-ranked CLIs.** The council records, per `(cli × work-kind)`, how each CLI did — `{success, agreement_with_consensus, latency, cost-signal}` — into **`wicked-memory`** (salience/decay) and emits `wicked.cli.ranked`. The agent can then ask "best CLI for code-review" via memory recall, and weak/never-useful CLIs sink in ranking over time (ADR-0003).

It does **not** invent its own model-runner, its own event bus, or its own memory store. It runs the CLIs the user already has, emits over `wicked-bus`, and ranks via `wicked-memory`. Reuse where it's smart; don't overcomplicate.

## Where this fits

| Layer | Tool | Role |
|-------|------|------|
| Discovery | **wicked-council** (registry + probe) | **detect installed CLIs · headless usability probe · user-extensible TOML** |
| **Execution** | **wicked-council** (detached worker) | **isolated parallel dispatch · queue/poll · 3-layer synthesis** |
| Events | `wicked-bus` | `wicked.council.requested` / `.voted` / `wicked.cli.ranked` (fire-and-forget) |
| Ranking memory | `wicked-memory` | per-`(cli × work-kind)` salience/decay rankings — "best CLI for X" |
| Evidence (optional) | `wicked-vault` | council transcript recorded as tamper-evident evidence |
| Consumers | `wicked-agent`, `wicked-orchestration` | distribute a decision to the council, consume the verdict at a gate |

Shared contracts live in [`../wicked-governance/docs/REUSE-MAP.md`](../wicked-governance/docs/REUSE-MAP.md). wicked-council is the **Rust** member of the estate (the Rust engine family: `estate` → `memory` → `knowledge` → `overlay`), so its conventions are Cargo `[workspace]` + `crates/council-core` (types + traits), a CLI + a thin Node skill surface, local-first SQLite, and a CI gate of `build` (0 warnings) · `clippy -D warnings` · `test` · `fmt`.

## Install (planned)

```sh
cargo install wicked-council          # the CLI + the detached worker
cargo install wicked-council-mcp      # the MCP/skill surface the agent calls
```

The thin **Node skill surface** (`council:queue`, `council:poll`, `council:rank`) is what the agent invokes; it shells the Rust CLI. Same as how the estate engines are reached via skills/MCP (reuse map §1).

## Quickstart (designed surface)

**List + probe what's installed** (discover, don't hardcode):

```sh
wicked-council registry list                 # built-in registry ∪ your ~/.config/wicked-council/clis.toml
wicked-council probe --json
# -> { detected:[{key,binary,resolved_path,version,...}],
#      usable:["gemini","codex"], unusable:[{cli:"goose",reason:"no-provider: ..."}],
#      collisions:[{binary:"grok",keys:["grok","grok-cli"]}] }
```

**Add your own CLI** (user-extensible registry — append a record to the TOML, then re-probe):

```toml
# ~/.config/wicked-council/clis.toml
[[cli]]
key = "my-internal-agent"
display_name = "Acme Agent"
binary = "acme"
category = "agentic-coder"
headless_invocation = 'acme run "{PROMPT}" --quiet'
input_mode = "prompt-arg"
version_probe = ["acme", "--version"]
trust_flags = ["--yes"]
confidence = "confirm-on-probe"        # probe verifies the headless flag before the council relies on it
```

**Queue a council and walk away** (the agent does NOT block — it gets a task id back immediately):

```sh
wicked-council queue \
  --topic "JWT vs sessions for the auth service" \
  --option "JWT (stateless, 15m/7d)" --option "server sessions (Redis-backed)" \
  --criteria "blast-radius,operational-cost,revocation" \
  --session-id "org:acme/agent:claude"
# -> { task_id: "01J...", state: "queued", clis: ["codex","gemini","copilot"] }   (returns at once; emits wicked.council.requested)
```

**Poll for the verdict later** (cheap status check — no tokens spent waiting; the worker did the work):

```sh
wicked-council poll --task-id 01J...
# while running: { state: "running", returned: 1, pending: 2, deadline_in_s: 71 }
# when done:     { state: "voted", verdict: {...}, agreement_ratio: 0.67, transcript_ref: "..." }
```

**Ask which CLI is best for a kind of work** (memory-ranked, recall-backed):

```sh
wicked-council rank --work-kind code-review --top 3
# -> [ {cli:"codex", score:0.81, n:14, provenance:"agreement_with_consensus↑, latency↓"},
#      {cli:"gemini", score:0.74, ...}, ... ]      # confidence + provenance on every ranking
```

**As a skill**, the agent calls `council:queue` then returns control to the user; on a later turn it calls `council:poll` (or reacts to a `wicked.council.voted` event from the bus). The agent never stays in-context shepherding subprocesses — that is the design (ADR-0002).

## Architecture

See [`ARCHITECTURE.md`](ARCHITECTURE.md). In one breath: a Rust workspace mirroring the estate engines — `council-core` (the `AgenticCli`, `CouncilTask`, `Vote`, `Verdict` types + the `Probe` / `Dispatch` / `RankStore` traits, locked before fan-out), a `wicked-council` engine crate (the registry, the two-stage probe, the **detached worker** with `dispatch` / `poll_results` / `check_timeout`, isolation, and 3-layer synthesis), the `wicked-council` CLI, and a thin `wicked-council-mcp` skill surface — over local-first SQLite (`tasks`, `runs`, `votes`, `rankings`), with `wicked-memory` for rankings and `wicked-bus` for events behind narrow seams that degrade to no-op when absent.

## Build / test (planned gate)

```sh
cargo build --workspace --all-targets            # 0 warnings (RUSTFLAGS="-D warnings")
cargo clippy --workspace --all-targets -- -D warnings
cargo test  --workspace                          # deterministic, offline (probe + dispatch faked behind the traits)
cargo fmt --all -- --check
```

The non-negotiable CI gate is **build (0 warnings) · clippy (-D warnings) · test · fmt** — the estate Rust-family gate (reuse map §5). crates.io publish via tag. Nothing is "done" on a claim — prove mechanically, verify independently, cross-check (reuse map §5); every "done" carries an evidence path + falsifier + still-not-done.

## Roadmap

1. Scaffold (`[workspace]`, `council-core` types + traits, CLI dispatcher stubs, SQLite schema) — compiles + installs at 0 warnings.
2. Registry + two-stage probe (`registry list`, `probe --json`); built-in records + user TOML merge; error-signature classification (`auth` / `no-provider` / `daemon-down` / `quota` / `timeout`); collision disambiguation by version.
3. Isolated parallel dispatch + 4-question scaffold + 3-layer synthesis (raw votes → matrix + risk convergence → verdict); emit `wicked.council.voted`.
4. The detached worker + queue/poll state machine (`queue` returns immediately; `poll` reads status; `check_timeout` bounds it); the token/context-relief falsifier becomes a test.
5. Memory-ranked CLIs: record per-`(cli × work-kind)` into `wicked-memory`, emit `wicked.cli.ranked`, `rank` reads recall.
6. Optional `wicked-vault` adapter (transcript-as-evidence); optional brain memory store.

## License

MIT.
