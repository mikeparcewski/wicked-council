//! wicked-council CLI — Batch C.
//!
//! Subcommands: `health`, `registry list`, `probe`, `queue`, `poll`, `rank`.
//! Output is JSON on stdout. Arg parsing is std-only (`std::env::args`) to keep deps
//! light per the batch constraint; flags are simple `--key value` pairs.
//!
//! Note on `queue`/`poll` across processes: the CLI is invoked fresh each time, so
//! the ledger is file-backed (JSON). `queue` spawns the worker thread and, because a
//! detached OS thread cannot outlive its process, **waits for the fan-out to finish
//! writing the ledger before the process exits** — the *agent* (the caller) is still
//! freed: it gets the task_id and never shepherds subprocesses. The non-blocking
//! in-process contract (queue returns a task_id immediately; a background thread does
//! the work; poll retrieves) is exercised directly in `tests/batch-c.rs`.

use std::collections::HashMap;
use std::process::ExitCode;
use std::sync::Arc;

use council_core::{CouncilTask, Prober};
use wicked_council::{
    default_state_dir, dispatch::RealDispatcher, ids, probe::RealProber, rank::LocalRankStore,
    registry, store::Ledger, work_kind_for, worker::Worker, FileEventSink,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let sub = args.first().map(String::as_str);

    match sub {
        Some("health") => {
            println!(r#"{{"ok":true,"app":"wicked-council","version":"0.0.0"}}"#);
            ExitCode::SUCCESS
        }
        Some("registry") => cmd_registry(&args[1..]),
        Some("probe") => cmd_probe(&args[1..]),
        Some("queue") => cmd_queue(&args[1..]),
        Some("poll") => cmd_poll(&args[1..]),
        Some("rank") => cmd_rank(&args[1..]),
        Some(other) => {
            eprintln!(
                "wicked-council: unknown subcommand `{other}` \
                 (try health|registry|probe|queue|poll|rank)"
            );
            ExitCode::FAILURE
        }
        None => {
            eprintln!("wicked-council: no subcommand (try health|registry|probe|queue|poll|rank)");
            ExitCode::FAILURE
        }
    }
}

/// Parse `--key value` and repeatable `--key value` flags into a multimap.
/// A flag with no following value (or followed by another `--flag`) maps to "".
fn parse_flags(args: &[String]) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(key) = a.strip_prefix("--") {
            let val = match args.get(i + 1) {
                Some(v) if !v.starts_with("--") => {
                    i += 1;
                    v.clone()
                }
                _ => String::new(),
            };
            map.entry(key.to_string()).or_default().push(val);
        }
        i += 1;
    }
    map
}

fn first(flags: &HashMap<String, Vec<String>>, key: &str) -> Option<String> {
    flags.get(key).and_then(|v| v.first().cloned())
}

fn all(flags: &HashMap<String, Vec<String>>, key: &str) -> Vec<String> {
    flags.get(key).cloned().unwrap_or_default()
}

/// Resolve the user-registry path: `--clis-path` override, else the default.
fn resolve_clis_path(flags: &HashMap<String, Vec<String>>) -> Option<std::path::PathBuf> {
    first(flags, "clis-path")
        .map(std::path::PathBuf::from)
        .or_else(registry::default_user_path)
}

fn cmd_registry(args: &[String]) -> ExitCode {
    if args.first().map(String::as_str) != Some("list") {
        eprintln!("wicked-council registry: only `list` is supported");
        return ExitCode::FAILURE;
    }
    let flags = parse_flags(&args[1..]);
    let clis_path = resolve_clis_path(&flags);
    match registry::load(clis_path.as_deref()) {
        Ok(clis) => {
            print_json(&registry::list_json(&clis));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("wicked-council registry list: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_probe(args: &[String]) -> ExitCode {
    let flags = parse_flags(args);
    let clis_path = resolve_clis_path(&flags);
    let clis = match registry::load(clis_path.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("wicked-council probe: {e}");
            return ExitCode::FAILURE;
        }
    };
    let prober = RealProber::default();
    print_json(&wicked_council::probe::probe_all_json(&prober, &clis));
    ExitCode::SUCCESS
}

fn cmd_queue(args: &[String]) -> ExitCode {
    let flags = parse_flags(args);

    let topic = match first(&flags, "topic") {
        Some(t) => t,
        None => {
            eprintln!("wicked-council queue: --topic is required");
            return ExitCode::FAILURE;
        }
    };
    let options = all(&flags, "option");
    let criteria: Vec<String> = first(&flags, "criteria")
        .map(|c| c.split(',').map(|s| s.trim().to_string()).collect())
        .unwrap_or_default();
    let session_id = first(&flags, "session-id").unwrap_or_else(|| "anonymous".to_string());

    // Probe the registry → only usable external CLIs are convened.
    let clis_path = resolve_clis_path(&flags);
    let registry_clis = match registry::load(clis_path.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("wicked-council queue: {e}");
            return ExitCode::FAILURE;
        }
    };
    let prober = RealProber::default();
    let roster: Vec<_> = registry_clis
        .into_iter()
        .filter(|c| c.enabled_for_council && prober.probe(c).usable)
        .collect();

    let state_dir = default_state_dir();
    let ledger = Ledger::at_path(state_dir.join("ledger.json"));
    let rank_store = Arc::new(LocalRankStore::at_path(state_dir.join("rankings.json")));
    let events = Arc::new(FileEventSink::at_path(state_dir.join("events.jsonl")));
    let dispatcher = Arc::new(RealDispatcher::default());

    let task = CouncilTask {
        id: ids::new_task_id(),
        topic,
        options,
        criteria: criteria.clone(),
        session_id,
    };
    let convened: Vec<String> = roster.iter().map(|c| c.key.clone()).collect();

    let worker = Worker::new(
        ledger,
        dispatcher,
        rank_store,
        events,
        roster,
        work_kind_for(&criteria),
    );

    // queue() returns the task_id immediately. We print it right away (the agent is
    // free at this point), then wait for the worker thread so the ledger is durably
    // written before this short-lived process exits.
    let (task_id, handle) = worker.queue(task);
    print_json(&serde_json::json!({
        "task_id": task_id,
        "state": "queued",
        "clis": convened,
    }));
    let _ = handle.join();
    ExitCode::SUCCESS
}

fn cmd_poll(args: &[String]) -> ExitCode {
    let flags = parse_flags(args);
    let task_id = match first(&flags, "task-id") {
        Some(t) => t,
        None => {
            eprintln!("wicked-council poll: --task-id is required");
            return ExitCode::FAILURE;
        }
    };
    let state_dir = default_state_dir();
    let ledger = Ledger::at_path(state_dir.join("ledger.json"));

    // poll only needs the ledger; build a worker with inert seams to reuse poll().
    let worker = Worker::new(
        ledger,
        Arc::new(RealDispatcher::default()),
        Arc::new(LocalRankStore::in_memory()),
        Arc::new(FileEventSink::noop()),
        Vec::new(),
        "general",
    );
    match worker.poll(&task_id) {
        Some(status) => {
            print_json(&serde_json::to_value(&status).unwrap_or(serde_json::Value::Null));
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("wicked-council poll: unknown task-id `{task_id}`");
            ExitCode::FAILURE
        }
    }
}

fn cmd_rank(args: &[String]) -> ExitCode {
    let flags = parse_flags(args);
    let work_kind = match first(&flags, "work-kind") {
        Some(w) => w,
        None => {
            eprintln!("wicked-council rank: --work-kind is required");
            return ExitCode::FAILURE;
        }
    };
    let top: usize = first(&flags, "top")
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);

    let state_dir = default_state_dir();
    let store = LocalRankStore::at_path(state_dir.join("rankings.json"));
    use council_core::RankStore;
    let rankings = store.best_for(&work_kind, top);
    print_json(&serde_json::json!({
        "work_kind": work_kind,
        "rankings": rankings,
    }));
    ExitCode::SUCCESS
}

fn print_json(value: &serde_json::Value) {
    match serde_json::to_string_pretty(value) {
        Ok(s) => println!("{s}"),
        Err(_) => println!("null"),
    }
}
