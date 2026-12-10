//! Recovery concurrency and tunnel repair through CLI entry points.
#![cfg(unix)]
mod common;

use std::fs;

use common::e2e::E2e;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

fn wait_until(ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for fixture");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn failed_restore_wakes_waiter_with_the_holders_reason() {
    let setup = E2e::new("wait-failure");
    let fail = Arc::new(AtomicBool::new(false));
    let changed = Arc::clone(&fail);
    let boat = setup.boat_with_state(200, move |_, s| {
        s["hydrated"] = json!(false);
        if changed.load(Ordering::Acquire) {
            s["state"] = json!("error");
        }
    });
    let start = |log: &str| {
        setup
            .spawn_cmd(&boat)
            .args(["run", "--", "true"])
            .stderr(fs::File::create(setup.root.path().join(log)).unwrap())
            .spawn()
            .unwrap()
    };
    let mut holder = start("holder");
    let read = |name| fs::read_to_string(setup.root.path().join(name)).unwrap_or_default();
    wait_until(|| read("holder").contains("restoring:"));
    let mut waiter = start("waiter");
    wait_until(|| read("waiter").contains("restoring files"));
    fail.store(true, Ordering::Release);
    assert_eq!(holder.wait().unwrap().code(), Some(125));
    assert_eq!(waiter.wait().unwrap().code(), Some(125));
    let stderr = read("waiter");
    assert!(
        stderr.contains("failed: waiting for restore") && stderr.contains("state error"),
        "{stderr}"
    );
    assert!(!setup.event_lines().iter().any(|s| s == "ssh-run"));
}

#[test]
fn only_a_tunnel_user_reboots_and_a_second_reboot_is_refused() {
    let setup = E2e::new("reboot");
    let marker = setup.root.path().join("rebooted");
    let path = marker.clone();
    let boat = setup.boat_with_state(200, move |_, s| {
        if path.exists() {
            s["health"] = json!("ok");
            s["lastReboot"] = json!("new");
        } else {
            s["health"] = json!("degraded");
        }
    });
    // Intercept the scheduled reboot at the SSH boundary.
    let ssh = setup.root.path().join("bin/ssh");
    let script = fs::read_to_string(&ssh).unwrap().replacen("#!/bin/sh\n",
        &format!("#!/bin/sh\nfor a do case \"$a\" in *systemctl\\ reboot) touch '{}'; exit 0;; esac; done\n",marker.display()),1);
    fs::write(ssh, script).unwrap();
    setup.start(&boat);
    setup
        .cmd(&boat)
        .args(["run", "--", "true"])
        .assert()
        .success();
    assert!(!marker.exists());
    let exposed = setup.cmd(&boat).args(["expose", "8080"]).output().unwrap();
    assert!(
        exposed.status.success(),
        "{}",
        String::from_utf8_lossy(&exposed.stderr)
    );
    assert!(marker.exists());
    fs::remove_file(&marker).unwrap();
    let out = setup.cmd(&boat).arg("desktop").output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&out.stderr).contains("within the last 30 minutes"));
    assert!(!marker.exists());
}

#[test]
fn selected_shell_waits_for_resumed_files_before_authorizing_ssh() {
    use std::sync::atomic::AtomicUsize;

    let setup = E2e::new("shell-resume");
    let boat = setup.boat();
    setup.start(&boat);
    let early = Arc::new(AtomicBool::new(false));
    let early_ssh = early.clone();
    let resumed = AtomicBool::new(false);
    let polls = AtomicUsize::new(0);
    let boat = setup.boat_with_state(200, move |request, s| {
        if request.path.ends_with("/resume") {
            resumed.store(true, Ordering::Release);
        }
        if !resumed.load(Ordering::Acquire) {
            s["state"] = json!("archived");
        } else if request.method == "GET" && request.path.ends_with(common::e2e::ID) {
            s["hydrated"] = json!(polls.fetch_add(1, Ordering::AcqRel) >= 2);
        } else {
            s["hydrated"] = json!(false);
        }
        s["hydration"] = json!({"entriesDone": 3, "entriesTotal": 7});
        if request.path.ends_with("/sshkey") {
            early_ssh.store(polls.load(Ordering::Acquire) < 3, Ordering::Release);
        }
    });
    let out = setup
        .cmd(&boat)
        .args(["shell", "--member", "bp-app-1", "--", "echo", "restored"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        !early.load(Ordering::Acquire),
        "SSH before hydration: {stderr}"
    );
    assert!(stderr.contains("restoring: 3 of 7 entries"), "{stderr}");
    assert_eq!(out.stdout, b"restored\n");
}

#[test]
fn a_running_member_without_restore_progress_is_waited_for_not_declared_stuck() {
    use std::sync::atomic::AtomicUsize;

    let setup = E2e::new("sync-unknown-progress");
    let boat = setup.boat();
    setup.start(&boat);
    let polls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&polls);
    let early = Arc::new(AtomicBool::new(false));
    let early_ssh = Arc::clone(&early);
    // Running but not yet restored, with no progress reported: how boat
    // shows a member forked or resumed outside this command.
    let boat = setup.boat_with_state(200, move |request, s| {
        if request.method == "GET" && request.path.ends_with(common::e2e::ID) {
            seen.fetch_add(1, Ordering::AcqRel);
        }
        let restoring = seen.load(Ordering::Acquire) < 4;
        if restoring {
            s["hydrated"] = json!(false);
            s["hydration"] = json!(null);
        }
        if request.path.ends_with("/sshkey") && restoring {
            early_ssh.store(true, Ordering::Release);
        }
    });
    let out = setup
        .cmd(&boat)
        .env("BOATPARTY_RESTORE_STALL_SECONDS", "0")
        .arg("sync")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        !early.load(Ordering::Acquire),
        "SSH before hydration: {stderr}"
    );
    assert!(
        stderr.contains("bp-app-1 restoring: progress unknown"),
        "{stderr}"
    );
    assert!(
        stderr.contains("bp-app-1 restored its files in"),
        "{stderr}"
    );
    assert!(!stderr.contains("stuck"), "{stderr}");
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(setup.home().join("state/state.json")).unwrap())
            .unwrap();
    assert!(
        state["projects"]["app"]["members"][0]["broken"].is_null(),
        "{stderr}"
    );
}
