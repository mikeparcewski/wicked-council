//! A local JSON ranking projection — the `RankStore` impl for this batch.
//!
//! ADR-0003: rankings ultimately belong in `wicked-memory` (salience/decay), and the
//! council owns only the *measurement + the seam*. Full `wicked-memory` integration is
//! a **follow-up**; here we implement the seam against a local JSON projection (the
//! `rankings` cache from ARCHITECTURE §6). The score is a plain success-rate signal,
//! NOT a model confidence — and every [`Ranking`] returned carries provenance, per
//! the §5 rule "confidence + provenance on every ranking, never a heuristic as fact."

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use council_core::{RankSignal, RankStore, Ranking};
use serde::{Deserialize, Serialize};

/// Accumulated observations for one `(cli, work_kind)` pair.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Tally {
    /// Total observations.
    n: u32,
    /// How many produced a usable vote.
    successes: u32,
    /// How many agreed with the eventual consensus.
    agreements: u32,
    /// Sum of latencies (for an average).
    latency_ms_sum: u64,
}

/// The on-disk projection: `"cli\u{1f}work_kind"` → tally.
#[derive(Debug, Default, Serialize, Deserialize)]
struct RankFile {
    tallies: BTreeMap<String, Tally>,
}

fn key(cli: &str, work_kind: &str) -> String {
    format!("{cli}\u{1f}{work_kind}")
}

/// File-backed (or in-memory) local ranking projection.
#[derive(Clone)]
pub struct LocalRankStore {
    inner: Arc<Mutex<BTreeMap<String, Tally>>>,
    path: Option<PathBuf>,
}

impl LocalRankStore {
    /// In-memory-only store (unit tests).
    pub fn in_memory() -> Self {
        LocalRankStore {
            inner: Arc::new(Mutex::new(BTreeMap::new())),
            path: None,
        }
    }

    /// File-backed store; loads existing tallies if present.
    pub fn at_path(path: PathBuf) -> Self {
        let map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<RankFile>(&raw).ok())
            .map(|f| f.tallies)
            .unwrap_or_default();
        LocalRankStore {
            inner: Arc::new(Mutex::new(map)),
            path: Some(path),
        }
    }

    fn flush(&self) {
        if let Some(path) = &self.path {
            let guard = self.inner.lock().expect("rank mutex poisoned");
            let file = RankFile {
                tallies: guard.clone(),
            };
            if let Ok(raw) = serde_json::to_string_pretty(&file) {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(path, raw);
            }
        }
    }
}

impl RankStore for LocalRankStore {
    fn record(&self, cli: &str, work_kind: &str, signal: &RankSignal) {
        {
            let mut guard = self.inner.lock().expect("rank mutex poisoned");
            let tally = guard.entry(key(cli, work_kind)).or_default();
            tally.n += 1;
            if signal.success {
                tally.successes += 1;
            }
            if signal.agreement_with_consensus {
                tally.agreements += 1;
            }
            tally.latency_ms_sum = tally.latency_ms_sum.saturating_add(signal.latency_ms);
        }
        self.flush();
    }

    fn best_for(&self, work_kind: &str, top: usize) -> Vec<Ranking> {
        let guard = self.inner.lock().expect("rank mutex poisoned");
        let suffix = format!("\u{1f}{work_kind}");

        let mut rankings: Vec<Ranking> = guard
            .iter()
            .filter(|(k, _)| k.ends_with(&suffix))
            .map(|(k, tally)| {
                let cli = k.trim_end_matches(&suffix).to_string();
                // Score blends success rate and agreement-with-consensus rate.
                // Plain rates — explicitly NOT averaged model confidence (§5).
                let success_rate = ratio(tally.successes, tally.n);
                let agreement_rate = ratio(tally.agreements, tally.n);
                let score = 0.5 * success_rate + 0.5 * agreement_rate;
                let avg_latency = if tally.n > 0 {
                    tally.latency_ms_sum / tally.n as u64
                } else {
                    0
                };
                Ranking {
                    cli,
                    work_kind: work_kind.to_string(),
                    score,
                    n: tally.n,
                    provenance: format!(
                        "success_rate={:.2} ({}/{}), agreement_with_consensus={:.2} ({}/{}), avg_latency_ms={} \
                         [local projection; wicked-memory salience/decay is a follow-up]",
                        success_rate, tally.successes, tally.n,
                        agreement_rate, tally.agreements, tally.n,
                        avg_latency,
                    ),
                }
            })
            .collect();

        // Best first: score desc, then more observations, then cli name.
        rankings.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.n.cmp(&a.n))
                .then_with(|| a.cli.cmp(&b.cli))
        });
        rankings.truncate(top);
        rankings
    }
}

fn ratio(num: u32, den: u32) -> f32 {
    if den == 0 {
        0.0
    } else {
        num as f32 / den as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_ranks_with_provenance() {
        let store = LocalRankStore::in_memory();
        store.record(
            "codex",
            "code-review",
            &RankSignal {
                success: true,
                agreement_with_consensus: true,
                latency_ms: 1200,
            },
        );
        store.record(
            "gemini",
            "code-review",
            &RankSignal {
                success: true,
                agreement_with_consensus: false,
                latency_ms: 800,
            },
        );

        let top = store.best_for("code-review", 3);
        assert_eq!(top.len(), 2);
        // codex agreed with consensus → ranks above gemini.
        assert_eq!(top[0].cli, "codex");
        assert!(top[0].score > top[1].score);
        assert!(top[0].provenance.contains("agreement_with_consensus"));
        // Cold-start honesty: n is exposed.
        assert_eq!(top[0].n, 1);
    }

    #[test]
    fn empty_work_kind_returns_nothing() {
        let store = LocalRankStore::in_memory();
        assert!(store.best_for("architecture", 3).is_empty());
    }
}
