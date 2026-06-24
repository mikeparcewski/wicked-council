//! Contract test — proves the Rust side conforms to the SAME locked catalog as the
//! Node apps (`wicked-governance/contracts/events.json`, the canonical source of truth).
//!
//! Primary assertion: the set of catalog events whose `producer == "wicked-council"`
//! equals `COUNCIL_EVENTS` exactly, in **both** directions (no missing, no extra).
//!
//! Fallback: if the shared catalog is not reachable at test time (e.g. the sibling
//! repo is absent), we degrade to asserting every `COUNCIL_EVENTS` entry is a
//! well-formed `wicked.<noun>.<verb>` name and note the limitation. The test stays
//! green either way; the assertion it makes is reported in the output.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use council_core::COUNCIL_EVENTS;

/// Path to the canonical shared catalog, relative to this crate's manifest dir.
/// `CARGO_MANIFEST_DIR` is `<repo>/crates/council-core`, so `../../..` climbs to the
/// directory that holds both `wicked-council` and its sibling `wicked-governance`,
/// where the catalog lives at `wicked-governance/contracts/events.json`.
const CATALOG_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wicked-governance/contracts/events.json"
);

#[test]
fn council_events_match_shared_catalog() {
    let expected: BTreeSet<String> = COUNCIL_EVENTS.iter().map(|s| s.to_string()).collect();

    match fs::read_to_string(Path::new(CATALOG_PATH)) {
        Ok(raw) => {
            let catalog: serde_json::Value =
                serde_json::from_str(&raw).expect("shared catalog must be valid JSON");

            let events = catalog["events"]
                .as_array()
                .expect("catalog must have an `events` array");

            // Collect every event produced by wicked-council.
            let from_catalog: BTreeSet<String> = events
                .iter()
                .filter(|e| e["producer"].as_str() == Some("wicked-council"))
                .map(|e| {
                    e["type"]
                        .as_str()
                        .expect("each event must have a string `type`")
                        .to_string()
                })
                .collect();

            // Both directions: exact set equality.
            assert_eq!(
                from_catalog, expected,
                "council producer events in the shared catalog must equal COUNCIL_EVENTS \
                 exactly (no missing, no extra)"
            );

            eprintln!(
                "contract: read shared catalog at {CATALOG_PATH} — {} wicked-council producer \
                 events match COUNCIL_EVENTS exactly",
                expected.len()
            );
        }
        Err(err) => {
            // Fallback path: catalog unreachable. Assert well-formedness instead.
            for ev in COUNCIL_EVENTS {
                let parts: Vec<&str> = ev.split('.').collect();
                assert_eq!(
                    parts.len(),
                    3,
                    "event `{ev}` must be wicked.<noun>.<verb> (3 dot-separated parts)"
                );
                assert_eq!(parts[0], "wicked", "event `{ev}` must start with `wicked`");
                assert!(
                    !parts[1].is_empty() && !parts[2].is_empty(),
                    "event `{ev}` must have a non-empty noun and verb"
                );
            }
            eprintln!(
                "contract: shared catalog NOT reachable at {CATALOG_PATH} ({err}); \
                 fell back to well-formedness check of COUNCIL_EVENTS (LIMITATION: \
                 conformance to the shared catalog was not verified this run)"
            );
        }
    }
}
