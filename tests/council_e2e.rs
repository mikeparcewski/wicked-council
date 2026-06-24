//! End-to-end: queue → dispatch → vote → synthesize, plus a real probe and estate-node
//! persistence — all on the **shared wicked-estate store**.
//!
//! DETERMINISTIC + OFFLINE. No real LLM CLIs: the council is convened over **fake-CLI
//! shell scripts** the test writes into a tempdir, each echoing a canned vote in the
//! scaffold's `KEY: value` format. This exercises the real dispatch path (spawn an
//! isolated subprocess, parse stdout into a `Vote`) and the real synthesis + worker, while
//! persistence rides on a hermetic `SqliteStore::in_memory()`.
//!
//! The shell-script tests are Unix-gated (`cfg(unix)`); the in-process engine is driven
//! directly so the non-blocking `queue` / retrieving `poll` contract is asserted without
//! relying on OS process lifetime. The event sink is a no-op here: the emit seam shells to
//! the `wicked-bus` CLI, which the hermetic tests must not depend on.

use std::sync::Arc;
use std::time::{Duration, Instant};

use wicked_council::store::{verdict_from_node, EstateHandle};
use wicked_council::types::{
    AgenticCli, Category, Confidence, CouncilTask, InputMode, Prober, RankStore, TaskState,
    UnusableReason,
};
use wicked_council::{
    dispatch::RealDispatcher, ids, probe::RealProber, EstateRankStore, Ledger, NoopEventSink,
    Worker,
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

/// Write an executable fake-CLI shell script that echoes the four scaffold lines. An
/// optional `sleep_secs` lets a test prove the dispatch takes real wall-clock time (so the
/// non-blocking `queue` contract is non-vacuous).
#[cfg(unix)]
fn write_fake_cli(
    dir: &std::path::Path,
    name: &str,
    recommendation: &str,
    risk: &str,
    sleep_secs: u32,
) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    let sleep_line = if sleep_secs > 0 {
        format!("sleep {sleep_secs}\n")
    } else {
        String::new()
    };
    let script = format!(
        "#!/bin/sh\n\
         {sleep_line}\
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

/// THE HEADLINE TEST: `queue` returns a task_id IMMEDIATELY (non-blocking) — proven by a
/// fake CLI that sleeps ~2s, so if `queue` blocked on dispatch the elapsed time would be
/// seconds; instead it must be milliseconds. A background thread does the fan-out, and
/// `poll` retrieves the synthesized verdict with risk convergence. The task + verdict are
/// then asserted retrievable as estate Nodes, and a ranking as a CLI_RANKING node.
#[cfg(unix)]
#[test]
fn e2e_queue_is_non_blocking_then_poll_to_verdict_persisted() {
    let dir = unique_tempdir("e2e");

    // Two fake CLIs: both recommend "A", both cite "latency" → consensus + shared risk.
    // Each sleeps 2s so dispatch genuinely takes wall-clock time.
    let a = write_fake_cli(&dir, "fake-a.sh", "Option A (stateless)", "latency", 2);
    let b = write_fake_cli(&dir, "fake-b.sh", "Option A (stateless)", "latency", 2);
    let roster = vec![fake_cli_record("fake-a", &a), fake_cli_record("fake-b", &b)];

    // Hermetic estate store; the ledger + rank store both ride on it.
    let estate = EstateHandle::in_memory().expect("in-memory estate");
    let ledger = Ledger::new(estate.clone());
    let rank_store = Arc::new(EstateRankStore::new(estate.clone()));
    let events = Arc::new(NoopEventSink);
    let dispatcher = Arc::new(RealDispatcher {
        timeout: Duration::from_secs(15),
        local_runner_timeout: Duration::from_secs(15),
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
    let task_id_expected = task.id.clone();

    // queue() must return a task_id at once — NON-BLOCKING. Two CLIs each sleep 2s, so a
    // blocking implementation would take ≥2s. Assert the call returned in well under 1s.
    let t0 = Instant::now();
    let (task_id, handle) = worker.queue(task);
    let queue_elapsed = t0.elapsed();
    assert_eq!(task_id, task_id_expected, "queue returns the task's id");
    assert!(
        queue_elapsed < Duration::from_millis(800),
        "queue must be non-blocking: returned in {queue_elapsed:?}, but dispatch sleeps ~2s/CLI"
    );

    // Right after queue the state is non-terminal (the fan-out is still sleeping).
    let immediate = worker.poll(&task_id).expect("task exists after queue");
    assert!(
        matches!(immediate.state, TaskState::Queued | TaskState::Running),
        "immediately after queue the state is queued/running (dispatch still sleeping), got {:?}",
        immediate.state
    );

    // Poll until voted (bounded). The agent re-enters cheaply; the detached thread did the
    // shepherding.
    let deadline = Instant::now() + Duration::from_secs(20);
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
        std::thread::sleep(Duration::from_millis(25));
    };
    let _ = handle.join();

    // --- Synthesized verdict reflects RISK CONVERGENCE. ---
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
    let latency = verdict
        .risk_convergence
        .iter()
        .find(|(risk, _)| risk == "latency")
        .expect("shared risk `latency` must surface in risk_convergence");
    assert_eq!(latency.1, 2, "both CLIs cite latency ⇒ count 2");

    // --- PERSISTENCE: task + verdict are retrievable as estate Nodes from the store. ---
    let task_node = estate
        .get(wicked_apps_core::COUNCIL_TASK, &task_id)
        .unwrap()
        .expect("COUNCIL_TASK node persisted in the estate store");
    assert!(matches!(
        &task_node.kind,
        wicked_apps_core::NodeKind::Other(k) if k == wicked_apps_core::COUNCIL_TASK
    ));
    let verdict_node = estate
        .get(wicked_apps_core::COUNCIL_VERDICT, &task_id)
        .unwrap()
        .expect("COUNCIL_VERDICT node persisted in the estate store");
    let verdict_back = verdict_from_node(&verdict_node).expect("verdict decodes from its node");
    assert_eq!(
        verdict_back, verdict,
        "verdict round-trips through the estate node"
    );

    // The full record reattaches from estate alone (task node + its verdict node).
    let durable = ledger
        .get_from_estate(&task_id)
        .unwrap()
        .expect("durable record present in estate");
    assert_eq!(durable.state, TaskState::Voted);
    assert!(
        durable.verdict.is_some(),
        "verdict reattached from its own node"
    );

    // --- Ranking persisted as CLI_RANKING nodes; both seats recorded with provenance. ---
    let ranking_nodes = estate
        .nodes_of_kind(wicked_apps_core::CLI_RANKING)
        .expect("read CLI_RANKING nodes");
    assert_eq!(ranking_nodes.len(), 2, "one CLI_RANKING node per seat");
    let rankings = rank_store.best_for("architecture", 5);
    assert_eq!(rankings.len(), 2, "both seats ranked under the work-kind");
    assert!(
        rankings
            .iter()
            .all(|r| r.provenance.contains("agreement_with_consensus")),
        "rankings carry provenance, never a bare number"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Write an executable fake-CLI that exits 0 but prints NON-`KEY:` garbage. The dispatcher
/// sees a clean exit and hands stdout to `parse_vote`, which finds no `KEY:` lines and
/// yields an empty recommendation + risk — i.e. an ABSTAIN.
#[cfg(unix)]
fn write_garbage_cli(dir: &std::path::Path, name: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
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

/// ROBUSTNESS: one valid vote + one unparseable (abstain) vote must NOT manufacture a false
/// consensus; the valid recommendation must still surface; the council must reach `voted`
/// without panicking. The lone parseable vote is 1 of 2 cast, so `1*2 > 2` is false ⇒ no
/// majority.
#[cfg(unix)]
#[test]
fn e2e_unparseable_output_does_not_manufacture_consensus() {
    let dir = unique_tempdir("garbage");

    let good = write_fake_cli(&dir, "good.sh", "Option A", "latency", 0);
    let garbage = write_garbage_cli(&dir, "garbage.sh");
    let roster = vec![
        fake_cli_record("good", &good),
        fake_cli_record("garbage", &garbage),
    ];

    let estate = EstateHandle::in_memory().unwrap();
    let worker = Worker::new(
        Ledger::new(estate.clone()),
        Arc::new(RealDispatcher {
            timeout: Duration::from_secs(10),
            local_runner_timeout: Duration::from_secs(10),
        }),
        Arc::new(EstateRankStore::new(estate)),
        Arc::new(NoopEventSink),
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

    let id = worker.queue_blocking(task);
    let status = worker.poll(&id).expect("task exists");
    assert_eq!(status.state, TaskState::Voted);
    let verdict = status.verdict.expect("voted ⇒ verdict present");

    assert!(
        !verdict.consensus,
        "1 valid vote of 2 cast (the other abstains) is not a strict majority, kind={:?}",
        verdict.kind
    );
    assert_eq!(
        verdict.winning_recommendation.as_deref(),
        Some("Option A"),
        "the single parseable recommendation still wins (without consensus)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A split council (each CLI recommends a different option) is NoConsensus, but still
/// reaches `voted` — the worker never hangs on disagreement.
#[cfg(unix)]
#[test]
fn e2e_split_vote_reaches_no_consensus() {
    let dir = unique_tempdir("split");
    let a = write_fake_cli(&dir, "fa.sh", "Option A", "latency", 0);
    let b = write_fake_cli(&dir, "fb.sh", "Option B", "cost", 0);
    let roster = vec![fake_cli_record("fa", &a), fake_cli_record("fb", &b)];

    let estate = EstateHandle::in_memory().unwrap();
    let worker = Worker::new(
        Ledger::new(estate.clone()),
        Arc::new(RealDispatcher {
            timeout: Duration::from_secs(10),
            local_runner_timeout: Duration::from_secs(10),
        }),
        Arc::new(EstateRankStore::new(estate)),
        Arc::new(NoopEventSink),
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

/// No usable CLIs convened ⇒ the council fails honestly (state `Failed`), without hanging.
#[test]
fn empty_roster_fails_honestly() {
    let estate = EstateHandle::in_memory().unwrap();
    let worker = Worker::new(
        Ledger::new(estate.clone()),
        Arc::new(RealDispatcher::default()),
        Arc::new(EstateRankStore::new(estate)),
        Arc::new(NoopEventSink),
        Vec::new(),
        "general",
    );
    let task = CouncilTask {
        id: ids::new_task_id(),
        topic: "no seats".into(),
        options: vec!["A".into()],
        criteria: vec![],
        session_id: "s".into(),
    };
    let id = worker.queue_blocking(task);
    let status = worker.poll(&id).expect("exists");
    assert_eq!(status.state, TaskState::Failed, "no usable CLIs ⇒ failed");
    assert!(status.verdict.is_none());
}

/// PROBE TEST: a known real binary (`sh`) is detected usable by the two-stage probe.
#[cfg(unix)]
#[test]
fn probe_detects_sh_as_usable() {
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

    let outcome = RealProber::default().probe(&sh);
    assert!(
        outcome.usable,
        "sh must probe usable (reason: {:?})",
        outcome.reason
    );
    assert!(outcome.resolved_path.is_some(), "sh resolved on PATH");
}

/// An unusable seat is classified honestly: a fake CLI that prints an auth error and exits
/// non-zero is `unusable: auth`, not a generic failure.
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
        Some(UnusableReason::Auth),
        "401/not-logged-in ⇒ auth reason"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The registry lists the built-in real CLIs and merges a user TOML over them.
#[test]
fn registry_lists_builtins_and_merges_user_toml() {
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
    assert_eq!(mine.confidence, Confidence::ConfirmOnProbe);
    // The built-in real CLIs are present.
    assert!(clis.iter().any(|c| c.key == "claude"));
    assert!(clis.iter().any(|c| c.key == "agy"));
    assert!(clis.iter().any(|c| c.key == "pi"));

    let _ = std::fs::remove_dir_all(&dir);
}
