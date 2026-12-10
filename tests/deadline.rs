//! A command that starts close to its member's auto-stop deadline confirms
//! the member first; one well before it keeps the warm path.
#![cfg(unix)]
mod common;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use common::e2e::{E2e, ID};
use common::{FakeBoat, Reply};
use serde_json::{Value, json};

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// Milliseconds since the epoch as RFC 3339 UTC.
fn rfc3339(ms: u64) -> String {
    let secs = ms / 1000;
    let z = i64::try_from(secs / 86_400).unwrap() + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let rem = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn state(setup: &E2e) -> Value {
    serde_json::from_str(&fs::read_to_string(setup.home().join("state/state.json")).unwrap())
        .unwrap()
}

/// Change the only member's record.
fn change_member(setup: &E2e, change: impl FnOnce(&mut Value)) {
    let mut state = state(setup);
    change(&mut state["projects"]["app"]["members"][0]);
    fs::write(
        setup.home().join("state/state.json"),
        serde_json::to_string(&state).unwrap(),
    )
    .unwrap();
}

/// Record the auto-stop deadline as boatparty would have set it.
fn deadline_at(setup: &E2e, at_ms: u64) {
    change_member(setup, |member| {
        member["auto_stop"] = json!({"sandbox": ID, "at_ms": at_ms, "ttl_seconds": 300});
    });
}

fn result(stdout: &[u8]) -> Value {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|frame| frame["type"] == "result")
        .expect("a result frame")
}

/// The event lines from `from` up to the first command run.
fn before_run(setup: &E2e, from: usize) -> Vec<String> {
    setup.event_lines()[from..]
        .iter()
        .take_while(|line| *line != "ssh-run")
        .cloned()
        .collect()
}

#[test]
fn a_command_well_before_the_deadline_makes_no_provider_call() {
    let setup = E2e::new("deadline-far");
    let boat = setup.boat();
    setup.start(&boat);
    let recorded = state(&setup)["projects"]["app"]["members"][0]["auto_stop"].clone();
    assert_eq!(recorded["sandbox"], ID, "{recorded}");
    assert_eq!(recorded["ttl_seconds"], 300, "{recorded}");
    assert!(recorded["at_ms"].as_u64().unwrap() > now_ms() + 240_000);

    let mark = setup.event_lines().len();
    let out = setup
        .cmd(&boat)
        .env("FAKE_SSH_CHECK", "0")
        .args(["run", "--json", "--", "true"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = result(&out.stdout);
    assert_eq!(run["warm"], true);
    assert_eq!(run["started_member"], false);
    assert_eq!(run["resumed"], false);
    assert!(run["stopped_seconds"].is_null() && run["restore_entries"].is_null());
    let before = before_run(&setup, mark);
    assert!(
        before.iter().all(|line| !line.starts_with("provider ")),
        "a provider call before the command: {before:?}"
    );

    // With every provider call failing, the warm path still works.
    let down =
        FakeBoat::start(|_| Reply::json(500, r#"{"ok":false,"code":"http_500","status":500}"#));
    let out = setup
        .cmd(&down)
        .env("FAKE_SSH_CHECK", "0")
        .args(["shell", "--", "echo", "warm"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"warm\n");
}

#[test]
fn a_command_inside_the_margin_moves_the_deadline_and_looks_again_first() {
    let setup = E2e::new("deadline-near");
    let boat = setup.boat();
    setup.start(&boat);
    deadline_at(&setup, now_ms() + 30_000);
    let mark = setup.event_lines().len();
    let out = setup
        .cmd(&boat)
        .env("FAKE_SSH_CHECK", "0")
        .args(["run", "--json", "--", "true"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = result(&out.stdout);
    assert_eq!(run["warm"], false);
    assert_eq!(run["started_member"], false);
    let before = before_run(&setup, mark);
    let path = format!("/sandboxes/{ID}");
    let patch = before
        .iter()
        .position(|line| *line == format!(r#"provider PATCH {path} {{"ttlSeconds":240}}"#))
        .unwrap_or_else(|| panic!("no deadline push before the command: {before:?}"));
    assert!(
        before[patch + 1..]
            .iter()
            .any(|line| *line == format!("provider GET {path} ")),
        "no look after the push: {before:?}"
    );
    assert!(
        !before.iter().any(|line| line.contains("/resume")),
        "{before:?}"
    );
    // The push is recorded, so the next command is warm again.
    let at = state(&setup)["projects"]["app"]["members"][0]["auto_stop"]["at_ms"]
        .as_u64()
        .unwrap();
    assert!(at > now_ms() + 120_000, "{at}");
}

#[test]
fn a_command_past_the_deadline_resumes_a_member_boat_stopped() {
    let setup = E2e::new("deadline-past");
    let boat = setup.boat();
    setup.start(&boat);
    deadline_at(&setup, now_ms() - 60_000);
    let stopped_at = rfc3339(now_ms() - 45_000);
    let resumed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&resumed);
    // Boat stopped it at the deadline; the SSH master still answers.
    let boat = setup.boat_with_state(200, move |request, sandbox| {
        if request.path.ends_with("/resume") {
            flag.store(true, Ordering::Release);
        }
        if !flag.load(Ordering::Acquire) {
            sandbox["state"] = json!("archived");
            sandbox["stoppedAt"] = json!(stopped_at);
        }
    });
    let mark = setup.event_lines().len();
    let out = setup
        .cmd(&boat)
        .env("FAKE_SSH_CHECK", "0")
        .args(["run", "--json", "--", "true"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("resuming bp-app-1"), "{stderr}");
    let before = before_run(&setup, mark);
    assert!(
        before
            .iter()
            .any(|line| line.starts_with(&format!("provider POST /sandboxes/{ID}/resume"))),
        "the command started before the resume: {before:?}"
    );
    let run = result(&out.stdout);
    assert_eq!(run["warm"], false);
    assert_eq!(run["started_member"], true);
    assert_eq!(run["resumed"], true);
    assert_eq!(run["reclaimed"], true);
    assert_eq!(run["restore_entries"], 0);
    let stopped = run["stopped_seconds"].as_u64().unwrap();
    assert!((44..120).contains(&stopped), "{stopped}");
    // The same facts in runs.jsonl, and in log's summary.
    let log = setup.cmd(&boat).args(["log", "--json"]).output().unwrap();
    let log: Value = serde_json::from_slice(&log.stdout).unwrap();
    let record = log["runs"].as_array().unwrap().last().unwrap().clone();
    for key in ["resumed", "reclaimed", "stopped_seconds", "restore_entries"] {
        assert_eq!(record[key], run[key], "{key}");
    }
    assert_eq!(log["starts"]["kept_machine"]["count"], 1, "{log}");
    assert_eq!(log["starts"]["new_machine"]["count"], 0, "{log}");
    let text = setup.cmd(&boat).arg("log").output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("[kept machine]"), "{text}");
    assert!(
        text.contains("starts in the last 7 days: 1 on the kept machine"),
        "{text}"
    );
}

#[test]
fn another_live_lease_keeps_a_command_past_the_deadline_warm() {
    let setup = E2e::new("deadline-shared");
    let boat = setup.boat();
    setup.start(&boat);
    deadline_at(&setup, now_ms() - 60_000);
    // A live process (a long command elsewhere) holds a lease; its own
    // heartbeat keeps the deadline moving.
    let mut other = common::isolated("sleep").arg("60").spawn().unwrap();
    let pid = other.id();
    change_member(&setup, |member| {
        member["leases"] = json!([{"pid": pid, "kind": "run", "label": "cargo build",
                                   "started_at": now_ms(), "workspace": member["affinity"].clone()}]);
    });
    let mark = setup.event_lines().len();
    let out = setup
        .cmd(&boat)
        .env("FAKE_SSH_CHECK", "0")
        .args(["run", "--json", "--", "true"])
        .output()
        .unwrap();
    let _ = other.kill();
    let _ = other.wait();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(result(&out.stdout)["warm"], true);
    let before = before_run(&setup, mark);
    assert!(
        before.iter().all(|line| !line.starts_with("provider ")),
        "{before:?}"
    );
}
