# ADR-0003 — CLI rankings live in wicked-memory, not a bespoke score table

> **Status: Partially implemented (2026-06-24)** — rankings as estate nodes via the RankStore seam; full wicked-memory salience/decay is future.

**Status:** Accepted (design). **Date:** 2026-06-23.

## Context

wicked-council wants the agent to learn *which CLI is best for which kind of work* — codex may shine at code-review while gemini is stronger on architecture — and to have weak or never-useful CLIs sink over time. That is an **experiential, decaying** signal: it accrues per council, some evidence is fresher than other evidence, and a CLI that was great last quarter but now consistently disagrees with the consensus should fall in rank.

The naive path is a local `cli_score` table owned by council with hand-rolled rise/fall arithmetic. But the estate already has a purpose-built engine for exactly this shape of data, and the reuse map both forbids a third storage layer and names the seam explicitly (§3.4): *"Council records, per (cli × work-kind), {success, agreement_with_consensus, latency, cost-signal} as wicked-memory entries so rankings rise/fall with salience/decay. The agent queries 'best CLI for code-review' via memory recall. Council writes; agent/council read."*

## Decision

**Store CLI rankings in `wicked-memory`; keep only a local projection.** Council owns the *measurement and the seam*, not the ranking math.

- After each council, for every participating CLI, `record(cli, work_kind, {success, agreement_with_consensus, latency, cost-signal})` as a **`wicked-memory`** entry. `wicked-memory`'s salience/decay and Wilson-style reinforcement do the rise/fall: confirmation (a CLI that keeps agreeing with the eventual consensus, fast, cheap) raises its rank; contradiction and staleness lower it. No bespoke decay curve in council.
- `rank --work-kind code-review --top N` is a **memory recall** over those entries — returning each CLI with a **score plus provenance** ("agreement_with_consensus↑, latency↓"), because the reuse-map / Rust-family rule is *confidence + provenance on every ranking, never a heuristic presented as fact* (§5).
- Emit **`wicked.cli.ranked`** (`council.ranking`) on each update so the signal is observable; fire-and-forget, degrade to no-op without the bus.
- Council keeps a **local `rankings` projection** in its SQLite ledger — a cache for fast local answers and an audit trail of what was pushed to memory. It is rebuildable and non-authoritative: if it's lost, memory recall still answers (slower). Cache, not fork.

This is the same lineage as governance storing policies in the collection rather than a bespoke store (governance ADR-0002): reuse the substrate engine that already solves "ranked, decaying, recallable," own only the selection/measurement seam.

## Consequences

- ➕ Rankings rise/fall with real salience/decay for free — no hand-rolled scoring to get subtly wrong, no second decay implementation to drift from `wicked-memory`'s.
- ➕ "Best CLI for X" is a recall the agent can issue directly against memory, with confidence + provenance, so the answer is honest and inspectable rather than an opaque number.
- ➕ No storage duplication; `wicked-memory` stays the single source of truth for experiential signal, consistent with the estate's "don't build a third storage layer" rule.
- ➖ Hard dependency on `wicked-memory` for full-strength ranking. Cold-start (no history) means `rank` returns low-confidence or empty — stated honestly to callers; council degrades to the local `rankings` projection or to convening-order when memory is absent.
- ➖ Ranking quality depends on the `agreement_with_consensus` and `cost-signal` measurements being meaningful; `cost-signal` is reported inconsistently across CLIs and the `work-kind` taxonomy is unsettled (ARCHITECTURE §8.4–8.5). Garbage measurement in → skewed rank out, independent of how good memory's math is.

## Falsifier

If memory-backed ranking is no better than a flat "most-recently-usable" ordering — measured on a labelled "which CLI actually produced the consensus-aligned, useful answer for this work-kind" set — then `wicked-memory` isn't earning its dependency for this use case and we collapse to council's own local `rankings` table with a simple recency/success heuristic (a reuse cut that must be surfaced, mirroring governance ADR-0002's falsifier).
