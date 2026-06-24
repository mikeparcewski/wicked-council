# ADR-0002 — The council runs detached; the agent queues and polls, never stays resident

> **Status: Implemented (2026-06-24)** — non-blocking queue + detached worker thread + poll (proven non-blocking).

**Status:** Accepted (design). **Date:** 2026-06-23.

## Context

In wicked-garden's council, the orchestrating agent does the work itself: it runs `detect_clis.py`, then dispatches every external CLI via its own `Bash` tool calls, **stays in-context** to collect each subprocess's output, and only then synthesizes. For a council of several agentic coders — each a cold-starting subprocess that can take tens of seconds — this is expensive on two axes the estate cares about: **tokens** (the resident agent's context is held open across the whole fan-out) and **latency/blocking** (the agent can do nothing else until the slowest CLI returns or times out).

The reuse map names this as the council's defining risk and its reason to exist (§6.2): *"The whole point is the agent doesn't sit in-context waiting. Requires a detached worker + bus/poll. Falsifier: if the agent must stay resident to collect outputs, the design failed."* A design that merely re-implements the garden's resident fan-out in Rust would fail that falsifier.

## Decision

**Sever execution from the requesting agent.** The agent's only synchronous interaction is to *queue* a council; a detached worker owns everything after that; the agent re-enters only to *poll* (or by reacting to a bus event).

- `queue` persists a `CouncilTask {id, topic, options, criteria, session_id, deadline}`, emits `wicked.council.requested`, and **returns a `task_id` immediately**. The agent is now free — out of context, spending no tokens waiting.
- A **detached Rust worker** (async) owns the fan-out behind three methods:
  - `dispatch(task)` — probe → isolated parallel dispatch of the usable CLIs (own tempdir, `/dev/null` stdin, per-CLI timeout, trust flags); state `running`.
  - `poll_results(task_id)` — collect votes as they land; report `{returned, pending}`.
  - `check_timeout(task_id)` — transition stragglers to `timed_out` so one hung CLI (e.g. `cursor-agent -p`) can never block the verdict.
  When the council resolves (or the deadline elapses), the worker synthesizes the 3-layer output and emits **`wicked.council.voted`** with `agreement_ratio`, then records rankings and emits `wicked.cli.ranked`.
- `poll(task_id)` is a **cheap status read** of the SQLite ledger: `queued → running → {voted | timed_out | failed}`, plus the verdict when ready. The agent calls it on a later turn, or simply consumes `wicked.council.voted` off the bus. Either way it spent ~0 tokens during the wait.

State lives in the local SQLite ledger (`tasks`, `runs`, `votes`); the bus carries the *signals* (fire-and-forget, degrade to no-op if absent — reuse map §3.2). The verdict is reproducible from the ledger regardless of whether the bus was up.

## Consequences

- ➕ The token/context-relief argument is now structural, not aspirational: nothing in the dispatch path requires the requesting agent to be resident. The headline improvement over the garden template is real.
- ➕ Non-blocking: the agent queues a council and continues other work; the council runs while it does, which is exactly the "take the burden off the agent" goal.
- ➕ Robust to a slow/hung CLI — `check_timeout` bounds the council; the verdict ships with a `timed_out` seat noted rather than hanging forever.
- ➕ The verdict is auditable + replayable from the ledger; `wicked.council.voted` lets `wicked-agent` / `wicked-orchestration` consume it at a gate without coupling to council's internals.
- ➖ A worker lifecycle to own (spawn / supervise / restart). The garden's HTTP `daemon/council.py` was retired as unmaintained — we must not re-derive that; the runtime (daemon vs spawned-per-task vs thread pool) is deliberately left open (ARCHITECTURE §8.3).
- ➖ Eventual, not immediate: the agent must poll or subscribe, so a verdict isn't available in the same breath as the request. Acceptable — the whole premise is that waiting in-context is the thing we're removing.
- ➖ Two surfaces (`queue` + `poll`) instead of one blocking call — slightly more for the skill layer to wire. The cost is the token saving.

## Falsifier

If the dispatch path cannot run to a `voted` state with the requesting agent **absent** — i.e. collecting CLI outputs requires the agent to remain in-context — the design has failed its core promise (reuse map §6.2) and we revisit. This becomes a concrete test: queue a council, terminate the requesting session, and assert the worker still reaches `voted` and emits `wicked.council.voted`, with the verdict readable by a fresh `poll`.
