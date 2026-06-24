# ADR-0001 — Rust engine; CLIs are discovered + probed from an extensible registry, never hardcoded

> **Status: Implemented (2026-06-24)** — registry + two-stage probe shipped; real CLIs claude/agy/pi.

**Status:** Accepted (design). **Date:** 2026-06-23.

## Context

wicked-council reimplements wicked-garden's council (Python). Two foundational choices must be made before any other design.

**Family.** The estate has two families: Node agent-facing primitives (`brain`/`vault`/`bus`/`testing`) and Rust semantic engines (`estate` → `memory` → `knowledge` → `overlay`). Council is a *compute/execution* engine — subprocess fan-out, headless probing, queue/poll, ranking math — that wants to run detached and cheap. That is the Rust engines' shape, not the thin-skill Node shape. The reuse map already places it there (§1, §2): **council → Rust**, exposing a thin Node skill surface for the agent the way the Rust engines are reached via skills/MCP.

**CLI sourcing.** The garden registry hardcodes ~30 CLIs in a Python module. Two problems: (1) it drifts as CLIs are added/renamed/removed and the user can't extend it without editing the package; (2) it conflates "this CLI exists in the registry" with "this CLI is usable here" — but a binary on `PATH` can be auth-revoked, unconfigured, or backed by a dead daemon. The garden already learned the second half (it *probes*); we must keep the probe and fix the first half (extensibility).

## Decision

1. **Build council in Rust**, mirroring the estate engines: Cargo `[workspace]` + `[workspace.package]`; a `council-core` crate (types + traits) **locked before fan-out**; a `wicked-council` engine+CLI crate; a thin `wicked-council-mcp` skill surface; local-first SQLite; the CI gate `build` (0 warnings) · `clippy -D warnings` · `test` · `fmt`; crates.io publish via tag (reuse map §5).
2. **Discover, don't hardcode.** Ship a built-in registry of verified CLIs, but make it a **user-extensible** set: a TOML at `~/.config/wicked-council/clis.toml` is merged on load. The `AgenticCli` record (key, display_name, binary, category, `headless_invocation` template, `input_mode`, `model_flag_style`, `version_probe`, `auth_hint`, `install`, `trust_flags`, `alt_binaries`, `confidence`, `enabled_for_council`) is the de-drift source of truth — it is the garden's dataclass pattern carried to Rust.
3. **Two-stage detection is mandatory.** Stage 1 is a pure PATH scan (`detected`). Stage 2 is a **headless probe**: render the CLI's invocation on a trivial prompt ("Reply with the single word: pong"), append `trust_flags`, run it **isolated** (own tempdir, `/dev/null` stdin, per-CLI timeout), and classify the output into `usable` or `unusable` with a *reason* (`auth` / `no-provider` / `daemon-down` / `quota` / `timeout` / `error`). Only `usable` external CLIs are convened. User-added records default to `confidence = confirm-on-probe` so the probe verifies their headless flag before the council relies on them. Binary collisions (`grok`, `agent`, `forge`, `q`/`kiro-cli`) are disambiguated by the captured `version_probe` string.

## Consequences

- ➕ Council fits the Rust family it belongs to — detached, cheap, type-safe — and reuses the estate's workspace/CI/publish conventions instead of inventing them.
- ➕ The user can add an internal or niche CLI without forking the package; the registry can't silently drift from reality because the probe gates every seat.
- ➕ "Installed" is never mistaken for "usable" — the agent gets an honest, reasoned roster ("codex: auth revoked; ollama: daemon down") it can act on, not a generic failure.
- ➕ `council-core` locked first means the engine, CLI, and skill surface fan out in parallel against a stable contract (the parallel-fanout discipline).
- ➖ Probing is a real subprocess per CLI — slower and more expensive than a static list. Mitigated by isolation + bounded timeout, and by caching probe results (open question — ARCHITECTURE §8.2).
- ➖ A user-supplied `headless_invocation` is executed locally; a malformed or malicious template is a foot-gun. Mitigated by `confirm-on-probe` default + isolation + treating all CLI output as untrusted, but the trust boundary must be documented.

## Falsifier

If the probe cannot reliably distinguish a *usable* CLI from an *installed-but-unusable* one — i.e. if auth-revoked / unconfigured / daemon-down seats still pass the probe and get counted toward quorum — then the discovery model is unsound and we revert to a curated, manually-verified roster (a material capability cut that must be surfaced, not hidden). Equally, if a user cannot add a working CLI purely via the TOML (no package edit), the "user-extensible" claim is false and the registry design has failed.
