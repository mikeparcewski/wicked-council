> **DEPRECATED**: This repository is no longer maintained. Its functionality is superseded by
> [wicked-estate v0.13+](https://github.com/mikeparcewski/wicked-estate). This repository
> will be archived. No further updates will be made.

```
          _      _            _                                  _ _ 
__      _(_) ___| | _____  __| |       ___ ___  _   _ _ __   ___(_) |
\ \ /\ / / |/ __| |/ / _ \/ _` |_____ / __/ _ \| | | | '_ \ / __| | |
 \ V  V /| | (__|   <  __/ (_| |_____| (_| (_) | |_| | | | | (__| | |
  \_/\_/ |_|\___|_|\_\___|\__,_|      \___\___/ \__,_|_| |_|\___|_|_|
                                                                     
```

**A council of real CLIs that votes while your agent does something else.** Discover the agentic/chat/local LLM CLIs actually installed, probe which ones *work* (not just exist), dispatch a question to them in isolation — then **queue and walk away**, polling later for a verdict instead of sitting in-context burning tokens. Every vote carries confidence + provenance; over time the council learns which CLI is best for which kind of work.

> **Status:** built · `cargo test` **26 passed** · `clippy -D warnings` clean. Real CLIs (`claude`/`agy`/`pi`) probed + convened. Part of the **wicked-estate universe** (polyrepo — one product per repo). Depends on [`wicked-estate`](../wicked-estate)'s graph store via path locally; pin a published version at release (as `wicked-memory` pins `wicked-estate-core`).

## Architecture (on the estate store)
- **Registry + two-stage probe** — PATH scan then a headless usability probe; user-extensible via TOML.
- **Non-blocking queue/poll (ADR-0002):** `queue` returns a task id immediately; a detached `std::thread` dispatches the CLIs in isolation; `poll` retrieves state → verdict. (Proven: the call returns in <800 ms even when a voter sleeps 2 s.)
- **Synthesis by risk convergence** — agreement counts, never averaged confidence.
- Tasks, verdicts, and per-`(cli × work-kind)` **rankings** persist as estate nodes; events emit coarse via [`wicked-apps-core`](../wicked-apps-core).

See [`ARCHITECTURE.md`](ARCHITECTURE.md) and [`docs/adr/`](docs/adr/).

## Build
```sh
cargo test                                  # 26 passed
cargo clippy --all-targets -- -D warnings
```

## License
MIT.
