//! Batch C end-to-end: queue → dispatch → vote → synthesize, plus a real probe.
//!
//! DETERMINISTIC + OFFLINE. No real LLM CLIs: the council is convened over **fake-CLI
//! shell scripts** the test writes into a tempdir, each echoing a canned vote in the
//! scaffold's `KEY: value` format. This exercises the real dispatch path (spawn an
//! isolated subprocess, parse stdout into a `Vote`) and the real synthesis + worker.
//!
//! The shell-script tests are Unix-gated (`cfg(unix)`); the cross-process surface is
//! the CLI binary, but these tests drive the in-process engine directly so the
//! non-blocking `queue` / retrieving `poll` contract (ADR-0002) is asserted without
//! relying on OS process lifetime.

use std::sync::Arc;
use std::time::{Duration, Instant};

use council_core::{AgenticCli, Category, Confidence, CouncilTask, InputMode, Prober, TaskState};
use wicked_council::{
    dispatch::RealDispatcher, ids, probe::RealProber, rank::LocalRankStore, store::Ledger,
    worker::Worker, FileEventSink,
};

/// Create a fresh, unique temp directory for one test.
fn unique_tempdir(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("wc-test-{tag}-{pid}-{nanos}-{n}"));
    std::fs::create_dir_all(&dir).expect("create tempdir");
    dir
}

/// Write an executable fake-CLI shell script that echoes the four scaffold lines.
#[cfg(unix)]
fn write_fake_cli(dir: &std::path::Path, name: &str, recommendation: &str, risk: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    let script = format!(
        "#!/bin/sh\n\
         echo \"RECOMMENDATION: {recommendation}\"\n\
         echo \"TOP_RISK: {risk}\"\n\
         echo \"CHANGE_MY_MIND: depends on the benchmark\"\n\
         echo \"DISQUALIFIER: None\"\n"
    );
    std::fs::write(&path, script).expect("write fake cli");
    let mut perms = std::fs::metadata(&path).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod");
    path.display().to_string()
}

/// Build an `AgenticCli` record pointing at a fake-CLI script path.
#[cfg(unix)]
fn fake_cli_record(key: &str, script_path: &str) -> AgenticCli {
    AgenticCli {
        key: key.to_string(),
        display_name: format!("Fake {key}"),
        binary: script_path.to_string(),
        // The script ignores its args; we still pass the prompt to exercise argv build.
        headless_invocation: format!("{script_path} \"{{PROMPT}}\""),
        category: Category::AgenticCoder,
        input_mode: InputMode::PromptArg,
        version_probe: vec![],
        trust_flags: vec![],
        alt_binaries: vec![],
        confidence: Confidence::Verified,
        enabled_for_council: true,
    }
}

/// THE HEADLINE TEST: queue returns a task_id immediately, a background thread does
/// the fan-out, and poll retrieves the synthesized verdict — with risk convergence.
#[cfg(unix)]
#[test]
fn e2e_queue_dispatch_vote_synthesize() {
    let dir = unique_tempdir("e2e");

    // Two fake CLIs: both recommend "A", both cite the "latency" risk → consensus
    // with a shared risk that must surface in risk_convergence.
    let a = write_fake_cli(&dir, "fake-a.sh", "Option A (stateless)", "latency");
    let b = write_fake_cli(&dir, "fake-b.sh", "Option A (stateless)", "latency");
    let roster = vec![fake_cli_record("fake-a", &a), fake_cli_record("fake-b", &b)];

    // File-backed ledger so this mirrors the real cross-invocation shape; events to a
    // JSONL file so emission is observable.
    let ledger = Ledger::at_path(dir.join("ledger.json"));
    let rank_store = Arc::new(LocalRankStore::at_path(dir.join("rankings.json")));
    let events = Arc::new(FileEventSink::at_path(dir.join("events.jsonl")));
    let dispatcher = Arc::new(RealDispatcher {
        timeout: Duration::from_secs(10),
        local_runner_timeout: Duration::from_secs(10),
    });

    let worker = Worker::new(
        ledger.clone(),
        dispatcher,
        rank_store.clone(),
        events,
        roster,
        "architecture",
    );

    let task = CouncilTask {
        id: ids::new_task_id(),
        topic: "JWT vs sessions for the auth service".into(),
        options: vec!["Option A (stateless)".into(), "Option B (sessions)".into()],
        criteria: vec!["blast-radius".into(), "operational-cost".into()],
        session_id: "org:test/agent:e2e".into(),
    };

    // queue() returns IMMEDIATELY with a task_id (the agent is not resident).
    let (task_id, handle) = worker.queue(task);
    assert!(!task_id.is_empty(), "queue must return a task_id at once");

    // The state right after queue is queued or already running — never blocked.
    let immediate = worker.poll(&task_id).expect("task exists after queue");
    assert!(
        matches!(
            immediate.state,
            TaskState::Queued | TaskState::Running | TaskState::Voted
        ),
        "immediately after queue the state is queued/running (or voted if fast), got {:?}",
        immediate.state
    );

    // Poll until voted (bounded loop). This is the agent re-entering cheaply — it did
    // NOT shepherd the subprocesses; the detached thread did.
    let deadline = Instant::now() + Duration::from_secs(15);
    let final_status = loop {
        let status = worker.poll(&task_id).expect("task exists");
        if status.state == TaskState::Voted {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "council did not reach `voted` within the bound (state={:?})",
            status.state
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    // The worker thread is done by now; join to be tidy (not required for poll).
    let _ = handle.join();

    // --- Assert the synthesized verdict reflects RISK CONVERGENCE. ---
    let verdict = final_status.verdict.expect("voted ⇒ verdict present");
    assert!(verdict.consensus, "both CLIs cite A ⇒ consensus");
    assert_eq!(
        verdict.winning_recommendation.as_deref(),
        Some("Option A (stateless)"),
        "the converged recommendation wins"
    );
    assert!(
        (verdict.agreement_ratio - 1.0).abs() < f32::EPSILON,
        "2/2 agreement ⇒ ratio 1.0, got {}",
        verdict.agreement_ratio
    );
    // The shared risk surfaces, cited by both CLIs.
    let latency = verdict
        .risk_convergence
        .iter()
        .find(|(risk, _)| risk == "latency")
        .expect("shared risk `latency` must surface in risk_convergence");
    assert_eq!(latency.1, 2, "both CLIs cite latency ⇒ count 2");

    // --- Ranking was recorded for both seats under the work-kind. ---
    use council_core::RankStore;
    let rankings = rank_store.best_for("architecture", 5);
    assert_eq!(rankings.len(), 2, "both seats recorded");
    assert!(
        rankings
            .iter()
            .all(|r| r.provenance.contains("agreement_with_consensus")),
        "rankings carry provenance, never a bare number"
    );

    // --- The bus events were emitted (degrade-to-file seam). ---
    let events_raw = std::fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
    assert!(
        events_raw.contains("wicked.council.requested"),
        "requested event emitted on queue"
    );
    assert!(
        events_raw.contains("wicked.council.voted"),
        "voted event emitted on synthesis"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Write an executable fake-CLI that exits 0 but prints NON-`KEY:` garbage. The
/// dispatcher sees a clean exit and hands the stdout to `parse_vote`, which finds no
/// `KEY:` lines and yields an empty recommendation + empty risk — i.e. an ABSTAIN.
#[cfg(unix)]
fn write_garbage_cli(dir: &std::path::Path, name: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    // Exit 0 (the seat "ran"), but emit prose with no `KEY:` prefixes at all.
    let script = "#!/bin/sh\n\
         echo \"I am sorry, but I cannot help with that request.\"\n\
         echo \"Here are some unrelated musings instead.\"\n\
         exit 0\n";
    std::fs::write(&path, script).expect("write garbage cli");
    let mut perms = std::fs::metadata(&path).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod");
    path.display().to_string()
}

/// ROBUSTNESS (C-AC5): one valid vote + one unparseable (abstain) vote must NOT
/// manufacture a false consensus, the valid recommendation must still surface, and
/// the council must reach `voted` without panicking. The lone parseable vote is 1 of
/// 2 cast votes, so `winning_count * 2 > total` (1*2 > 2) is false ⇒ no majority.
#[cfg(unix)]
#[test]
fn e2e_unparseable_output_does_not_manufacture_consensus() {
    let dir = unique_tempdir("garbage");

    // CLI-1: a real, well-formed vote. CLI-2: exits 0 but prints non-`KEY:` garbage,
    // so the parser yields an empty/abstain vote (no recommendation, no risk).
    let good = write_fake_cli(&dir, "good.sh", "Option A", "latency");
    let garbage = write_garbage_cli(&dir, "garbage.sh");
    let roster = vec![
        fake_cli_record("good", &good),
        fake_cli_record("garbage", &garbage),
    ];

    let ledger = Ledger::at_path(dir.join("ledger.json"));
    let rank_store = Arc::new(LocalRankStore::at_path(dir.join("rankings.json")));
    let events = Arc::new(FileEventSink::at_path(dir.join("events.jsonl")));
    let dispatcher = Arc::new(RealDispatcher {
        timeout: Duration::from_secs(10),
        local_runner_timeout: Duration::from_secs(10),
    });

    let worker = Worker::new(
        ledger,
        dispatcher,
        rank_store,
        events,
        roster,
        "architecture",
    );

    let task = CouncilTask {
        id: ids::new_task_id(),
        topic: "robustness: one valid vote, one abstain".into(),
        options: vec!["Option A".into(), "Option B".into()],
        criteria: vec!["blast-radius".into()],
        session_id: "org:test/agent:garbage".into(),
    };

    // queue() returns immediately; the detached thread fans out. Poll until voted —
    // same bounded-loop pattern as the headline test.
    let (task_id, handle) = worker.queue(task);
    assert!(!task_id.is_empty(), "queue must return a task_id at once");

    let deadline = Instant::now() + Duration::from_secs(15);
    let final_status = loop {
        let status = worker.poll(&task_id).expect("task exists");
        if status.state == TaskState::Voted {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "council did not reach `voted` within the bound (state={:?})",
            status.state
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = handle.join();

    let verdict = final_status.verdict.expect("voted ⇒ verdict present");

    // The lone valid vote must NOT manufacture a majority while the other abstains.
    assert!(
        !verdict.consensus,
        "1 valid vote of 2 cast (the other abstains) is not a strict majority, got kind={:?}",
        verdict.kind
    );
    // ...but the real recommendation is still surfaced as the (non-consensus) winner.
    assert_eq!(
        verdict.winning_recommendation.as_deref(),
        Some("Option A"),
        "the single parseable recommendation still wins (without consensus)"
    );
    // Reaching this line at all is the proof that no panic occurred on garbage stdout.

    let _ = std::fs::remove_dir_all(&dir);
}

/// A split council (each CLI recommends a different option) is NoConsensus, but the
/// council still reaches `voted` — the worker never hangs on disagreement.
#[cfg(unix)]
#[test]
fn e2e_split_vote_reaches_no_consensus() {
    let dir = unique_tempdir("split");
    let a = write_fake_cli(&dir, "fa.sh", "Option A", "latency");
    let b = write_fake_cli(&dir, "fb.sh", "Option B", "cost");
    let roster = vec![fake_cli_record("fa", &a), fake_cli_record("fb", &b)];

    let worker = Worker::new(
        Ledger::at_path(dir.join("ledger.json")),
        Arc::new(RealDispatcher {
            timeout: Duration::from_secs(10),
            local_runner_timeout: Duration::from_secs(10),
        }),
        Arc::new(LocalRankStore::in_memory()),
        Arc::new(FileEventSink::noop()),
        roster,
        "general",
    );

    let task = CouncilTask {
        id: ids::new_task_id(),
        topic: "split decision".into(),
        options: vec!["Option A".into(), "Option B".into()],
        criteria: vec![],
        session_id: "s".into(),
    };
    let id = worker.queue_blocking(task);
    let status = worker.poll(&id).expect("exists");
    assert_eq!(status.state, TaskState::Voted);
    let verdict = status.verdict.expect("verdict");
    assert!(!verdict.consensus, "1-1 split is not consensus");
    assert!(verdict.kind.starts_with("NoConsensus"));
    assert!((verdict.agreement_ratio - 0.5).abs() < f32::EPSILON);

    let _ = std::fs::remove_dir_all(&dir);
}

/// PROBE TEST: a known real binary (`sh`) is detected usable by the two-stage probe.
#[cfg(unix)]
#[test]
fn probe_detects_sh_as_usable() {
    // `sh --version` may exit non-zero on some shells, so use a version_probe we know
    // exits 0 on POSIX sh: `sh -c "exit 0"`. The point is the PATH scan + a bounded
    // subprocess that classifies clean → usable.
    let sh = AgenticCli {
        key: "sh".into(),
        display_name: "POSIX shell".into(),
        binary: "sh".into(),
        headless_invocation: "sh -c \"{PROMPT}\"".into(),
        category: Category::Chat,
        input_mode: InputMode::PromptArg,
        version_probe: vec!["sh".into(), "-c".into(), "exit 0".into()],
        trust_flags: vec![],
        alt_binaries: vec![],
        confidence: Confidence::Verified,
        enabled_for_council: true,
    };

    let prober = RealProber::default();
    let outcome = prober.probe(&sh);
    assert!(
        outcome.usable,
        "sh must probe usable (reason: {:?})",
        outcome.reason
    );
    assert!(outcome.resolved_path.is_some(), "sh resolved on PATH");
}

/// An unusable seat is classified honestly: a fake CLI that prints an auth error and
/// exits non-zero is `unusable: auth`, not a generic failure.
#[cfg(unix)]
#[test]
fn probe_classifies_auth_failure() {
    let dir = unique_tempdir("auth");
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("revoked.sh");
    std::fs::write(
        &path,
        "#!/bin/sh\necho 'Error: 401 not logged in' >&2\nexit 1\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    let p = path.display().to_string();

    let cli = AgenticCli {
        key: "revoked".into(),
        display_name: "Revoked CLI".into(),
        binary: p.clone(),
        headless_invocation: format!("{p} \"{{PROMPT}}\""),
        category: Category::AgenticCoder,
        input_mode: InputMode::PromptArg,
        version_probe: vec![p.clone()],
        trust_flags: vec![],
        alt_binaries: vec![],
        confidence: Confidence::ConfirmOnProbe,
        enabled_for_council: true,
    };

    let outcome = RealProber::default().probe(&cli);
    assert!(!outcome.usable, "a 401 seat is not usable");
    assert_eq!(
        outcome.reason,
        Some(council_core::UnusableReason::Auth),
        "401/not-logged-in ⇒ auth reason"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A binary not on PATH probes as `unusable: not-found` (no false-positive seat).
#[test]
fn probe_missing_binary_is_not_found() {
    let cli = AgenticCli {
        key: "definitely-not-real".into(),
        display_name: "Ghost".into(),
        binary: "wicked-council-no-such-binary-xyz".into(),
        headless_invocation: "wicked-council-no-such-binary-xyz \"{PROMPT}\"".into(),
        category: Category::AgenticCoder,
        input_mode: InputMode::PromptArg,
        version_probe: vec![],
        trust_flags: vec![],
        alt_binaries: vec![],
        confidence: Confidence::Verified,
        enabled_for_council: true,
    };
    let outcome = RealProber::default().probe(&cli);
    assert!(!outcome.usable);
    assert_eq!(outcome.reason, Some(council_core::UnusableReason::NotFound));
}

/// The registry merges a user TOML over the built-ins (user record wins on key).
#[test]
fn registry_merges_user_toml() {
    let dir = unique_tempdir("registry");
    let toml_path = dir.join("clis.toml");
    std::fs::write(
        &toml_path,
        r#"
[[cli]]
key = "my-internal-agent"
display_name = "Acme Agent"
binary = "acme"
headless_invocation = 'acme run "{PROMPT}" --quiet'
trust_flags = ["--yes"]
"#,
    )
    .unwrap();

    let clis = wicked_council::registry::load(Some(&toml_path)).expect("load merged registry");
    let mine = clis
        .iter()
        .find(|c| c.key == "my-internal-agent")
        .expect("user record present");
    assert_eq!(mine.display_name, "Acme Agent");
    assert_eq!(mine.trust_flags, vec!["--yes".to_string()]);
    // User records default to confirm-on-probe.
    assert_eq!(mine.confidence, Confidence::ConfirmOnProbe);
    // Built-ins are still present.
    assert!(clis.iter().any(|c| c.key == "claude"));

    let _ = std::fs::remove_dir_all(&dir);
}
