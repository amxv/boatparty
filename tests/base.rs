//! The base snapshot end to end, against a fake boat API that keeps
//! sandboxes and saved snapshots, with the fake `ssh` running the runner
//! locally (every sandbox shares the mapped /home/user/, as a member made
//! from a saved snapshot shares its builder's disk).

#![cfg(unix)] // These fixtures execute the Linux runner or POSIX tool shims locally.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::sync::{Arc, Mutex};

use common::contract::assert_shape;
use common::e2e::E2e;
use common::runner::git;
use common::{FakeBoat, Reply, Request};
use serde_json::{Value, json};

#[derive(Clone)]
struct Box_ {
    /// The stop the provider reports (null when none was asked for).
    stop: Value,
    name: String,
    role: String,
    state: &'static str,
    deleted: bool,
    labels: Value,
    injected_env: bool,
    environment: Value,
}

#[derive(Default)]
struct World {
    sandboxes: BTreeMap<String, Box_>,
    /// name -> (status, polls left before the final status)
    snapshots: BTreeMap<String, (String, u32)>,
    /// The builder's files never become complete.
    hydrate_never: bool,
    inject_builder_env: bool,
    builder_environment: Option<Value>,
    unsafe_environment: bool,
    /// What the next save ends as.
    save_ends: String,
    created: u32,
    /// name -> the artifact generation its `snapshotId` names.
    generations: BTreeMap<String, u32>,
    /// After a save under an existing ready name, how many polls still show
    /// the old artifact as ready (a stale answer).
    stale_polls: u32,
    /// A plain stop of the builder never finishes: its saves keep failing.
    stop_fails: bool,
    /// name -> the sandbox its last save came from.
    sources: BTreeMap<String, String>,
    /// name -> stale polls left.
    stale: BTreeMap<String, u32>,
}

type Shared = Arc<Mutex<World>>;

fn sandbox_json(id: &str, sandbox: &Box_, hydrated: bool) -> Value {
    json!({
        "id": id, "name": sandbox.name, "state": sandbox.state, "hydrated": hydrated,
        "labels": sandbox.labels,
        "environment": if sandbox.injected_env {json!("named-secrets")} else {sandbox.environment.clone()},
        "environmentVersion": if sandbox.environment.is_string() {Some(1)} else {None},
        "type": "default", "archiveAfter": "2026-11-15T12:15:00Z",
        "stop": sandbox.stop,
    })
}

fn snapshot_json(name: &str, status: &str, generation: u32, source: &str) -> Value {
    json!({"name": name, "status": status, "sourceSandboxId": source, "sizeBytes": 4096,
           "createdAt": "2026-11-15T00:00:00Z", "type": "default",
           "snapshotId": format!("snap-{generation}")})
}

fn source_of(world: &World, name: &str) -> String {
    world
        .sources
        .get(name)
        .cloned()
        .unwrap_or_else(|| "bx_b".to_string())
}

/// Now, as boat writes times.
fn now_rfc3339() -> String {
    let output = std::process::Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn not_found() -> Reply {
    Reply::json(404, r#"{"ok":false,"code":"not_found","status":404}"#)
}

/// The fake boat, logging every call to the e2e events file in order.
fn boat(setup: &E2e, world: Shared) -> FakeBoat {
    let events = setup.events();
    FakeBoat::start(move |request: &Request| {
        let path = request
            .path
            .split('?')
            .next()
            .unwrap_or_default()
            .to_string();
        {
            let mut log = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&events)
                .unwrap();
            let body = request.body.split_whitespace().collect::<String>();
            let line = format!("provider {} {} {}\n", request.method, path, body);
            let _ = log.write_all(line.as_bytes());
        }
        let mut world = world.lock().unwrap();
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let operation = |id: &str| {
            json!({"ok": true, "type": "deletion.operation", "operation": {
                "id": format!("bdop_{id}"), "kind": "sandbox", "targetId": id,
                "reason": "explicit", "status": "completed", "attemptCount": 1,
                "requestedAt": "2026-11-15T00:00:00Z", "completedAt": null}})
            .to_string()
        };
        match (request.method.as_str(), parts.as_slice()) {
            ("POST", ["environments"]) => {
                let req: Value = serde_json::from_str(&request.body).unwrap();
                assert_eq!(req["safeForThirdParties"], true);
                let env = json!({"name":req["name"],"id":"e-builder","latestVersionNumber":1,
                    "safeForThirdParties":true,"proxyAiCredentials":world.unsafe_environment,"passSecrets":true,
                    "effective":{"passGithub":false,"passSecrets":false,"passAgentsCredentials":false,"passSandboxCredentials":false}});
                world.builder_environment = Some(env.clone());
                Reply::json(200, &json!({"environments":[env]}).to_string())
            }
            ("DELETE", ["environments", "e-builder"]) => {
                world.builder_environment = None;
                Reply::json(200, "{}")
            }
            ("GET", ["environments"]) => Reply::json(
                200,
                &json!({"environments":world.builder_environment.iter().collect::<Vec<_>>()})
                    .to_string(),
            ),
            ("GET", ["sandboxes"]) => {
                let hydrate_never = world.hydrate_never;
                let listed: Vec<Value> = world
                    .sandboxes
                    .iter()
                    .filter(|(_, sandbox)| !sandbox.deleted)
                    .map(|(id, sandbox)| {
                        sandbox_json(id, sandbox, !(hydrate_never && sandbox.role == "builder"))
                    })
                    .collect();
                Reply::json(
                    200,
                    &json!({"ok": true, "sandboxes": listed,
                            "pageInfo": {"nextCursor": null, "hasMore": false}})
                    .to_string(),
                )
            }
            ("POST", ["sandboxes"]) => {
                let body: Value = serde_json::from_str(&request.body).unwrap();
                world.created += 1;
                let role = body["labels"]["boatparty.role"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let id = if role == "builder" && !world.sandboxes.contains_key("bx_b") {
                    "bx_b".to_string()
                } else if role == "builder" {
                    format!("bx_b{}", world.created)
                } else {
                    format!("bx_p{}", world.created)
                };
                let sandbox = Box_ {
                    stop: Value::Null,
                    name: body["name"].as_str().unwrap().to_string(),
                    role,
                    state: "idle",
                    deleted: false,
                    labels: body["labels"].clone(),
                    injected_env: world.inject_builder_env,
                    environment: body["environment"].clone(),
                };
                let json = sandbox_json(&id, &sandbox, true);
                world.sandboxes.insert(id, sandbox);
                Reply::json(
                    202,
                    &json!({"ok": true, "status": "provisioning", "sandbox": json}).to_string(),
                )
            }
            ("GET", ["deletion-operations", op]) => {
                Reply::json(200, &operation(op.trim_start_matches("bdop_")))
            }
            ("POST", ["saved-snapshots"]) => {
                let body: Value = serde_json::from_str(&request.body).unwrap();
                let name = body["name"].as_str().unwrap().to_string();
                let source = body["sandboxId"].as_str().unwrap().to_string();
                world.sources.insert(name.clone(), source.clone());
                let ends = world.save_ends.clone();
                let replacing = world
                    .snapshots
                    .get(&name)
                    .is_some_and(|(status, _)| status == "ready");
                if replacing {
                    let stale = world.stale_polls;
                    world.stale.insert(name.clone(), stale);
                }
                let generation = world.generations.get(&name).copied().unwrap_or(0) + 1;
                world.generations.insert(name.clone(), generation);
                world.snapshots.insert(name.clone(), (ends, 1));
                Reply::json(
                    202,
                    &json!({"ok": true, "status": "saving",
                            "snapshot": snapshot_json(&name, "saving", generation - 1, &source)})
                    .to_string(),
                )
            }
            ("GET", ["saved-snapshots"]) => {
                let listed: Vec<Value> = world
                    .snapshots
                    .iter()
                    .map(|(name, (status, _))| {
                        snapshot_json(
                            name,
                            status,
                            world.generations[name],
                            &source_of(&world, name),
                        )
                    })
                    .collect();
                Reply::json(
                    200,
                    &json!({"ok": true, "snapshots": listed, "allowance": {
                        "included": 10, "used": listed.len(), "extra": 0,
                        "extraMonthlyDollars": 0.0, "pricePerExtraDailyDollars": 0.056}})
                    .to_string(),
                )
            }
            ("GET", ["saved-snapshots", name]) => {
                let generation = world.generations.get(*name).copied().unwrap_or(1);
                let source = source_of(&world, name);
                if let Some(left) = world.stale.get_mut(*name).filter(|left| **left > 0) {
                    *left -= 1;
                    return Reply::json(
                        200,
                        &json!({"ok": true,
                                "snapshot": snapshot_json(name, "ready", generation - 1, &source)})
                        .to_string(),
                    );
                }
                match world.snapshots.get_mut(*name) {
                    Some((status, polls)) => {
                        let shown = if *polls > 0 {
                            *polls -= 1;
                            "saving".to_string()
                        } else {
                            status.clone()
                        };
                        Reply::json(
                            200,
                            &json!({"ok": true,
                                    "snapshot": snapshot_json(name, &shown, generation, &source)})
                            .to_string(),
                        )
                    }
                    None => not_found(),
                }
            }
            ("DELETE", ["saved-snapshots", name]) => match world.snapshots.remove(*name) {
                Some(_) => Reply::json(200, r#"{"ok":true,"status":"removed"}"#),
                None => not_found(),
            },
            (method, ["sandboxes", id, rest @ ..]) => {
                let hydrate_never = world.hydrate_never;
                let stop_fails = world.stop_fails;
                let Some(sandbox) = world.sandboxes.get_mut(*id).filter(|s| !s.deleted) else {
                    return not_found();
                };
                let hydrated = !(hydrate_never && sandbox.role == "builder");
                match (method, rest) {
                    ("GET" | "PATCH", []) => Reply::json(
                        200,
                        &json!({"ok": true, "sandbox": sandbox_json(id, sandbox, hydrated)})
                            .to_string(),
                    ),
                    ("DELETE", []) => {
                        sandbox.deleted = true;
                        Reply::json(202, &operation(id))
                    }
                    ("POST", ["stop"]) => {
                        let forced = serde_json::from_str::<Value>(&request.body)
                            .is_ok_and(|body| body["force"] == true);
                        if stop_fails && !forced {
                            sandbox.state = "archiving";
                            sandbox.stop = json!({"id": "stop_1", "status": "failing",
                                "error": "snapshot upload failed", "requestedAt": now_rfc3339(),
                                "forced": false});
                        } else {
                            sandbox.state = "archived";
                            sandbox.stop = json!({"id": "stop_1", "status": "completed",
                                "error": null, "requestedAt": null, "forced": forced});
                        }
                        Reply::json(202, r#"{"ok":true,"status":"archiving"}"#)
                    }
                    ("POST", ["resume"]) => {
                        sandbox.state = "idle";
                        Reply::json(
                            200,
                            &json!({"ok": true, "status": "running",
                                    "sandbox": sandbox_json(id, sandbox, hydrated)})
                            .to_string(),
                        )
                    }
                    ("POST", ["sshkey"]) => Reply::json(
                        200,
                        &json!({"ok": true, "success": true, "machineIp": "198.51.100.7",
                                "sshUser": "user", "sshEndpoint": "203.0.113.10:22001",
                                "hostKey": "ssh-ed25519 AAAAhostkey"})
                        .to_string(),
                    ),
                    _ => not_found(),
                }
            }
            _ => not_found(),
        }
    })
}

fn world() -> Shared {
    Arc::new(Mutex::new(World {
        save_ends: "ready".to_string(),
        ..World::default()
    }))
}

/// A project whose base ref (origin/main) holds a large incompressible file,
/// and whose base build writes into an ignored directory.
fn project(label: &str) -> E2e {
    let setup = E2e::with_history(label, None);
    let mut text = fs::read_to_string(setup.repo().join("boatparty.toml")).unwrap();
    text.push_str(
        "\n[build]\noutput_dirs=[\"ignored\"]\ncache_dirs=[\"objects\"]\nmin_free_gb=0\n[base]\nwarm = \"mkdir -p ignored && echo warmed > ignored/warm.out\"\n\
         stale_inputs = [\"deps.lock\"]\n",
    );
    fs::write(setup.repo().join("boatparty.toml"), text).unwrap();
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let noise: Vec<u8> = (0..300_000)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect();
    fs::write(setup.repo().join("noise.bin"), noise).unwrap();
    fs::write(setup.repo().join("deps.lock"), "v1\n").unwrap();
    git(&setup.repo(), &["add", "-A"]);
    git(&setup.repo(), &["commit", "-qm", "dependencies"]);
    git(
        &setup.repo(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    setup
}

fn json_of(output: &[u8]) -> Value {
    serde_json::from_slice(output).expect("stdout is one JSON document")
}

fn state(setup: &E2e) -> Value {
    serde_json::from_str(&fs::read_to_string(setup.home().join("state/state.json")).unwrap())
        .unwrap()
}

fn position(lines: &[String], from: usize, wanted: &str) -> usize {
    from + lines[from..]
        .iter()
        .position(|line| line.starts_with(wanted))
        .unwrap_or_else(|| panic!("no {wanted:?} after line {from}: {lines:#?}"))
}

#[test]
fn a_build_runs_its_steps_in_order_and_records_the_base() {
    let setup = project("base-order");
    let config = setup.repo().join("boatparty.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        config,
        format!("{text}\n[sandbox]\nenvironment='project-secrets'\n"),
    )
    .unwrap();
    let world = world();
    let boat = boat(&setup, Arc::clone(&world));
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let report = json_of(&output.stdout);
    assert_shape("base build", &report);
    let head = git(&setup.repo(), &["rev-parse", "HEAD"]);
    assert_eq!(report["base"]["snapshot"], "bp-app");
    assert_eq!(report["base"]["commit"], head);
    assert_eq!(report["base"]["builder_id"], "bx_b");
    assert_eq!(report["base"]["ref"], "refs/remotes/origin/main");
    assert_eq!(report["base"]["branch"], "main");
    assert_eq!(report["base"]["mode"], "head");
    assert!(
        stderr.contains("[base] warm completed without output"),
        "{stderr}"
    );
    assert_eq!(report["builder"]["created"], true);

    // The sequence: create the builder (blank, no secrets), run the steps
    // and the warm command, settle, look at hydration, stop, wait for the
    // stop, save, wait until the save is ready.
    let lines = setup.event_lines();
    let create = position(&lines, 0, "provider POST /sandboxes ");
    assert!(
        lines[create].contains("\"noEnv\":false"),
        "{}",
        lines[create]
    );
    assert!(lines[create].contains("\"boatparty.role\":\"builder\""));
    assert!(lines[create].contains("\"name\":\"bp-app-builder\""));
    assert!(!lines[create].contains("\"from\""));
    assert!(lines[create].contains("\"environment\":\"bp-builder-"));
    assert!(!lines[create].contains("project-secrets"));
    position(&lines, create, "provider DELETE /environments/e-builder");
    assert_eq!(report["base"]["environment_capable"], true);
    let run = position(&lines, create, "ssh-run");
    let settle = position(&lines, run, "ssh-settle");
    let hydration = position(&lines, settle, "provider GET /sandboxes/bx_b");
    let stop = position(&lines, hydration, "provider POST /sandboxes/bx_b/stop");
    let stopped = position(&lines, stop, "provider GET /sandboxes/bx_b");
    let save = position(&lines, stopped, "provider POST /saved-snapshots");
    assert!(lines[save].contains("\"sandboxId\":\"bx_b\""));
    assert!(lines[save].contains("\"name\":\"bp-app\""));
    position(&lines, save, "provider GET /saved-snapshots/bp-app");
    assert!(
        !lines[..stop]
            .iter()
            .any(|line| line.contains("/saved-snapshots")),
        "saved before the stop: {lines:#?}"
    );

    // The record, and the builder kept (stopped) for the next build.
    let state = state(&setup);
    let base = &state["projects"]["app"]["base"];
    assert_eq!(base["snapshot"], "bp-app");
    assert_eq!(base["commit"], head);
    assert!(base["known"].as_array().unwrap().contains(&json!(head)));
    assert!(base["refs_digest"].is_string());
    assert!(base["built_at"].as_u64().unwrap() > 0);
    let members = state["projects"]["app"]["members"].as_array().unwrap();
    let builder = members.iter().find(|m| m["role"] == "builder").unwrap();
    assert_eq!(builder["name"], "bp-app-builder");
    assert!(builder["leases"].as_array().unwrap().is_empty());
    assert_eq!(world.lock().unwrap().sandboxes["bx_b"].state, "archived");
    // The warm command ran in the builder's checkout; settling left no
    // per-invocation scratch behind.
    let checkout = setup.remote().join("app");
    assert_eq!(
        fs::read_to_string(checkout.join("ignored/warm.out")).unwrap(),
        "warmed\n"
    );
    let out = setup.remote().join(".boatparty/out");
    assert_eq!(fs::read_dir(&out).map(|dir| dir.count()).unwrap_or(0), 0);

    // This cache is young enough for the ordinary age policy but the
    // new warm-up never uses it. A no-op rebuild must preserve it.
    let unused = checkout.join("ignored/objects/stale");
    fs::create_dir_all(unused.parent().unwrap()).unwrap();
    fs::write(&unused, "old build cache").unwrap();

    // A rebuild resumes the same builder, which is never counted as a pool
    // member.
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_of(&output.stdout);
    assert_eq!(report["builder"]["created"], false);
    assert_eq!(report["builder"]["resumed"], true);
    #[cfg(target_os = "linux")]
    assert!(unused.exists());
    assert_eq!(world.lock().unwrap().created, 1);
    let mark = setup.event_lines().len();
    setup.start(&boat);
    let lines = setup.event_lines();
    let member = &lines[position(&lines, mark, "provider POST /sandboxes ")];
    assert!(
        member.contains("\"from\":\"bp-app\"")
            && member.contains("\"environment\":\"project-secrets\"")
    );

    // A 0.6.x isolated base lacks the new capability marker.
    setup.cmd(&boat).args(["rm"]).assert().success();
    let path = setup.home().join("state/state.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    old["projects"]["app"]["base"]
        .as_object_mut()
        .unwrap()
        .remove("environment_capable");
    fs::write(&path, old.to_string()).unwrap();
    let mark = setup.event_lines().len();
    setup.start(&boat);
    let lines = setup.event_lines();
    assert!(!lines[position(&lines, mark, "provider POST /sandboxes ")].contains("\"from\""));
}

#[test]
fn unsafe_temporary_environment_prevents_builder_creation() {
    let setup = project("base-isolation-settings");
    let config = setup.repo().join("boatparty.toml");
    fs::OpenOptions::new()
        .append(true)
        .open(config)
        .unwrap()
        .write_all(b"\n[sandbox]\nenvironment='app'\n")
        .unwrap();
    let world = world();
    world.lock().unwrap().unsafe_environment = true;
    let boat = boat(&setup, Arc::clone(&world));
    setup.cmd(&boat).args(["base", "build"]).assert().code(125);
    let world = world.lock().unwrap();
    assert!(world.builder_environment.is_none());
    assert!(world.sandboxes.is_empty());
}

#[test]
fn a_named_builder_pin_blocks_warm_and_save_even_after_a_no_env_request() {
    let setup = project("base-isolation");
    let world = world();
    world.lock().unwrap().inject_builder_env = true;
    let boat = boat(&setup, world);
    let result = setup
        .cmd(&boat)
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(125));
    assert_eq!(
        json_of(&result.stdout)["error"]["code"],
        "base_build_failed"
    );
    assert!(
        !setup
            .event_lines()
            .iter()
            .any(|s| s == "ssh-run" || s.starts_with("provider POST /saved-snapshots"))
    );
}

#[test]
fn a_build_whose_hydration_never_completes_does_not_stop_the_builder() {
    let setup = project("base-hydration");
    let world = world();
    world.lock().unwrap().hydrate_never = true;
    let boat = boat(&setup, Arc::clone(&world));
    let output = setup
        .cmd(&boat)
        .env("BOATPARTY_HYDRATION_TIMEOUT_SECONDS", "1")
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    let report = json_of(&output.stdout);
    assert_eq!(report["error"]["code"], "hydration_timeout");
    let lines = setup.event_lines();
    assert!(lines.iter().any(|line| line == "ssh-settle"));
    assert!(
        !lines.iter().any(|line| line.contains("/stop")),
        "stopped while hydrating: {lines:#?}"
    );
    assert!(!lines.iter().any(|line| line.contains("/saved-snapshots")));
    assert!(state(&setup)["projects"]["app"]["base"].is_null());
    // Let the idle helper this left behind see a complete builder and end.
    world.lock().unwrap().hydrate_never = false;
}

#[test]
fn a_failed_build_leaves_the_previous_base_record_and_snapshot_intact() {
    let setup = project("base-failed");
    let world = world();
    let boat = boat(&setup, Arc::clone(&world));
    setup.cmd(&boat).args(["base", "build"]).assert().success();
    let before = state(&setup)["projects"]["app"]["base"].clone();
    assert!(before.is_object());

    // A save that fails.
    world.lock().unwrap().save_ends = "failed".to_string();
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert_eq!(json_of(&output.stdout)["error"]["code"], "base_save_failed");
    assert_eq!(state(&setup)["projects"]["app"]["base"], before);

    // A warm command that fails.
    let file = setup.repo().join("boatparty.toml");
    let text = fs::read_to_string(&file).unwrap();
    fs::write(
        &file,
        text.replace("echo warmed > ignored/warm.out", "exit 3"),
    )
    .unwrap();
    world.lock().unwrap().save_ends = "ready".to_string();
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert_eq!(
        json_of(&output.stdout)["error"]["code"],
        "base_build_failed"
    );
    assert_eq!(state(&setup)["projects"]["app"]["base"], before);
    let lines = setup.event_lines();
    assert!(
        !lines
            .iter()
            .any(|line| line.starts_with("provider DELETE /saved-snapshots")),
        "{lines:#?}"
    );
    assert!(world.lock().unwrap().snapshots.contains_key("bp-app"));
}

#[test]
fn members_start_from_the_base_with_its_sync_knowledge_and_sync_incrementally() {
    let setup = project("base-member");
    let world = world();
    let boat = boat(&setup, Arc::clone(&world));

    // Without a base: a blank create, and no question about a base.
    let output = setup.cmd(&boat).args(["--json", "sync"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let blank_pack = json_of(&output.stdout)["pack_bytes"].as_u64().unwrap();
    assert!(
        blank_pack > 250_000,
        "a first sync sends everything: {blank_pack}"
    );
    let lines = setup.event_lines();
    let create = position(&lines, 0, "provider POST /sandboxes ");
    assert!(!lines[create].contains("\"from\""), "{}", lines[create]);
    assert!(lines[create].contains("\"boatparty.role\":\"pool\""));
    assert!(!lines.iter().any(|line| line.contains("saved-snapshots")));
    let first = state(&setup)["projects"]["app"]["members"][0].clone();

    // A new base leaves the existing member as it was.
    setup.cmd(&boat).args(["base", "build"]).assert().success();
    let after = state(&setup);
    let member = after["projects"]["app"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "pool")
        .unwrap()
        .clone();
    assert_eq!(member["sync"], first["sync"]);
    assert_eq!(member["id"], first["id"]);

    let status = setup
        .cmd(&boat)
        .args(["--json", "status"])
        .output()
        .unwrap();
    let rows = json_of(&status.stdout)["members"]
        .as_array()
        .unwrap()
        .clone();
    assert!(rows.iter().any(|row| {
        row["base_warning"]
            .as_str()
            .is_some_and(|note| note.contains("without a base"))
    }));

    // A new member starts from the base, knowing what the base holds.
    setup.cmd(&boat).args(["rm"]).assert().success();
    let mark = setup.event_lines().len();
    setup.start(&boat);
    let lines = setup.event_lines();
    let create = position(&lines, mark, "provider POST /sandboxes ");
    assert!(
        lines[create].contains("\"from\":\"bp-app\""),
        "{}",
        lines[create]
    );
    assert!(lines[create].contains("\"noEnv\":true"));
    let state = state(&setup);
    let base = state["projects"]["app"]["base"].clone();
    let member = state["projects"]["app"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "pool")
        .unwrap()
        .clone();
    assert_eq!(member["sync"]["known"], base["known"]);
    assert_eq!(member["sync"]["refs_digest"], base["refs_digest"]);
    assert_eq!(member["sync"]["mode"], "head");

    // Its first sync sends only what changed since the base commit.
    fs::write(setup.repo().join("a.txt"), "changed\n").unwrap();
    let output = setup.cmd(&boat).args(["--json", "sync"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_of(&output.stdout);
    assert_eq!(report["full_retry"], false, "{report}");
    let pack = report["pack_bytes"].as_u64().unwrap();
    assert!(
        pack < 10_000,
        "the first sync after the base sent {pack} bytes"
    );
    assert_eq!(report["seed_route"], "none");

    let row = |command: &str| {
        let output = setup.cmd(&boat).args(["--json", command]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let report = json_of(&output.stdout);
        let project = if command == "pool" {
            &report["projects"][0]
        } else {
            &report
        };
        project["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|member| member["role"] == "pool")
            .unwrap()
            .clone()
    };
    assert_eq!(row("status")["base_warning"], Value::Null);
    setup.cmd(&boat).args(["base", "build"]).assert().success();
    for command in ["status", "pool"] {
        assert!(
            row(command)["base_warning"]
                .as_str()
                .unwrap()
                .contains("older base")
        );
    }
    let run = setup
        .cmd(&boat)
        .args(["--json", "run", "--", "true"])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stderr).contains("older base"));
    assert!(String::from_utf8_lossy(&run.stdout).contains("older base"));
}

#[test]
fn base_status_identifies_the_checkout_and_the_compared_commits() {
    let setup = project("base-comparison");
    let boat = boat(&setup, world());
    let repo = setup.repo();
    let output = |args: &[&str]| {
        let result = setup.cmd(&boat).args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let original = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-qb", "gg/feature"]);
    fs::write(repo.join("feature.lock"), "v1").unwrap();
    let config = repo.join("boatparty.toml");
    let text = fs::read_to_string(&config).unwrap().replace(
        "stale_inputs = [\"deps.lock\"]",
        "ref = \"origin/gg/feature\"\nstale_inputs = [\"feature.lock\"]",
    );
    fs::write(&config, &text).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "feature dependency"]);
    let feature = git(&repo, &["rev-parse", "HEAD"]);
    let remote = "refs/remotes/origin/gg/feature";
    git(&repo, &["update-ref", remote, "HEAD"]);
    output(&["base", "build"]);
    let report = || json_of(output(&["--json", "base", "status"]).as_bytes());
    assert!(report()["staleness"].get("comparison").is_none());
    assert!(!output(&["base", "status"]).contains("your checkout"));

    git(
        &repo,
        &["commit", "--allow-empty", "-qm", "local feature commit"],
    );
    assert_eq!(report()["staleness"]["comparison"]["ref_commit"], feature);
    git(&repo, &["checkout", "-q", "main"]);
    fs::write(&config, text).unwrap();
    let status = report();
    let comparison = &status["staleness"]["comparison"];
    assert_eq!(
        comparison,
        &json!({
            "checkout_branch": "main", "checkout_commit": original,
            "base_commit": feature, "base_ref": remote, "ref_commit": feature
        })
    );
    assert_shape("base status", &status);
    let input = &status["staleness"]["inputs"][0];
    assert!(input["base"].is_string());
    assert_eq!(input["base"], input["current"]);
    for args in [&["base", "status"][..], &["base", "status", "--why"]] {
        let text = output(args);
        assert!(
            text.contains("your checkout is main at")
                && text.contains("with base ref origin/gg/feature at")
        );
    }

    git(&repo, &["update-ref", remote, "HEAD"]);
    for command in ["status", "init"] {
        assert!(output(&[command]).contains("your checkout is main at"));
        let summary = json_of(output(&["--json", command]).as_bytes());
        assert_shape(command, &summary);
        assert_eq!(summary["base"]["comparison"]["ref_commit"], original);
    }
    git(&repo, &["checkout", "-q", "--detach", "HEAD"]);
    assert!(output(&["base", "status"]).contains("your checkout is detached HEAD at"));
    git(&repo, &["update-ref", "-d", remote]);
    let status = report();
    assert_eq!(
        status["staleness"]["comparison"]["base_ref"],
        "origin/gg/feature"
    );
    assert!(status["staleness"]["comparison"]["ref_commit"].is_null());
}

#[test]
fn base_status_reports_freshness_and_rm_removes_snapshot_record_and_builder() {
    let setup = project("base-status");
    let world = world();
    let boat = boat(&setup, Arc::clone(&world));

    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "status"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report = json_of(&output.stdout);
    assert!(report["base"].is_null());
    assert_eq!(report["allowance"]["included"], 10);

    setup.cmd(&boat).args(["base", "build"]).assert().success();
    // A chmod produces a Git diff but the blob object is unchanged. Also
    // move the default remote HEAD while leaving the recorded ref in place.
    git(&setup.repo(), &["update-index", "--chmod=+x", "deps.lock"]);
    git(&setup.repo(), &["commit", "-qm", "mode only"]);
    git(
        &setup.repo(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    git(
        &setup.repo(),
        &["update-ref", "refs/remotes/origin/other", "HEAD~2"],
    );
    git(
        &setup.repo(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/other",
        ],
    );
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "status", "--why"])
        .output()
        .unwrap();
    let status = json_of(&output.stdout);
    assert_eq!(status["staleness"]["inputs_changed"], json!([]));
    let input = &status["staleness"]["inputs"][0];
    assert!(input["base"].is_string());
    assert_eq!(input["base"], input["current"]);
    // Two commits on the base ref, one of them changing a stale input.
    fs::write(setup.repo().join("deps.lock"), "v2\n").unwrap();
    git(&setup.repo(), &["commit", "-qam", "bump"]);
    fs::write(setup.repo().join("a.txt"), "next\n").unwrap();
    git(&setup.repo(), &["commit", "-qam", "next"]);
    git(
        &setup.repo(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "status"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_of(&output.stdout);
    assert_shape("base status", &report);
    assert_eq!(report["saved"]["status"], "ready");
    assert_eq!(report["staleness"]["behind"], 3);
    assert_eq!(report["staleness"]["inputs_changed"], json!(["deps.lock"]));
    assert_eq!(report["stale"], true);
    assert_eq!(report["builder"]["name"], "bp-app-builder");
    // status says so too.
    let output = setup
        .cmd(&boat)
        .args(["--json", "status"])
        .output()
        .unwrap();
    let status = json_of(&output.stdout);
    assert_shape("status", &status);
    assert_eq!(status["base"]["present"], true);
    assert_eq!(status["base"]["stale"], true);

    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "rm"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = json_of(&output.stdout);
    assert_shape("base rm", &report);
    assert_eq!(report["snapshot_deleted"], true);
    assert_eq!(report["record_removed"], true);
    assert_eq!(report["builder_deleted"]["id"], "bx_b");
    assert!(world.lock().unwrap().snapshots.is_empty());
    assert!(world.lock().unwrap().sandboxes["bx_b"].deleted);
    let state = state(&setup);
    assert!(state["projects"]["app"]["base"].is_null());
    assert!(
        !state["projects"]["app"]["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "builder")
    );
}

#[test]
fn a_builder_whose_stop_never_finishes_is_forced_and_replaced_by_the_next_build() {
    let setup = project("base-stuck-stop");
    let world = world();
    world.lock().unwrap().stop_fails = true;
    let boat = boat(&setup, Arc::clone(&world));
    let output = setup
        .cmd(&boat)
        .env("BOATPARTY_STUCK_STOP_SECONDS", "1")
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(125), "{stderr}");
    let error = &json_of(&output.stdout)["error"];
    assert_eq!(error["code"], "stop_timeout", "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("did not finish stopping")
            && message.contains("keeps failing (snapshot upload failed)")
            && message.contains("boatparty forced it to stop;")
            && message.contains("the base was not changed"),
        "{message}"
    );
    assert!(
        stderr.contains("is stuck stopping") && stderr.contains("after that is lost"),
        "{stderr}"
    );
    let lines = setup.event_lines();
    let stop = position(&lines, 0, "provider POST /sandboxes/bx_b/stop {}");
    position(
        &lines,
        stop,
        "provider POST /sandboxes/bx_b/stop {\"force\":true}",
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("POST /saved-snapshots"))
    );
    assert_eq!(world.lock().unwrap().sandboxes["bx_b"].state, "archived");
    let recorded = state(&setup);
    assert!(recorded["projects"]["app"]["base"].is_null());
    let builder = &recorded["projects"]["app"]["members"][0];
    assert!(
        builder["recovery"]["replace"]
            .as_str()
            .unwrap()
            .contains("its stop did not finish"),
        "{builder}"
    );
    let status = setup
        .cmd(&boat)
        .args(["--json", "base", "status"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let status = json_of(&status.stdout);
    assert_shape("base status", &status);
    assert!(status["builder"]["replace"].is_string(), "{status}");

    // The next build, whose stops work again, makes a new builder through
    // the isolated create and deletes the old one once the base is saved.
    world.lock().unwrap().stop_fails = false;
    let before = setup.event_lines().len();
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("replacing the builder bp-app-builder (bx_b)")
            && stderr.contains("deleted the replaced builder bp-app-builder (bx_b)"),
        "{stderr}"
    );
    let report = json_of(&output.stdout);
    let new_id = report["base"]["builder_id"].as_str().unwrap().to_string();
    assert!(new_id != "bx_b" && new_id.starts_with("bx_b"), "{report}");
    assert_eq!(report["builder"]["created"], true);
    let lines = setup.event_lines();
    let create = position(&lines, before, "provider POST /sandboxes ");
    assert!(
        lines[create].contains("\"noEnv\":true"),
        "{}",
        lines[create]
    );
    assert!(lines[create].contains("\"boatparty.no-env\":\"true\""));
    assert!(!lines[create].contains("\"from\""));
    let save = position(&lines, create, "provider POST /saved-snapshots");
    assert!(lines[save].contains(&format!("\"sandboxId\":\"{new_id}\"")));
    position(&lines, save, "provider DELETE /sandboxes/bx_b ");
    assert!(world.lock().unwrap().sandboxes["bx_b"].deleted);
    let recorded = state(&setup);
    assert!(
        recorded["projects"]["app"]
            .get("retired_builders")
            .is_none()
    );
    let builders: Vec<&Value> = recorded["projects"]["app"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "builder")
        .collect();
    assert_eq!(builders.len(), 1);
    assert_eq!(builders[0]["id"], new_id.as_str());
    assert!(builders[0]["recovery"].get("replace").is_none());
}

#[test]
fn a_builder_whose_idle_stop_keeps_failing_is_replaced_without_waiting() {
    let setup = project("base-failing-stop");
    let world = world();
    let boat = boat(&setup, Arc::clone(&world));
    let first = setup.cmd(&boat).args(["base", "build"]).output().unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    // Its auto-stop began and the provider cannot save its disk.
    {
        let mut world = world.lock().unwrap();
        let builder = world.sandboxes.get_mut("bx_b").unwrap();
        builder.state = "archiving";
        builder.stop = json!({"id": "stop_2", "status": "failing",
            "error": "snapshot upload failed", "requestedAt": now_rfc3339(), "forced": false});
    }
    let before = setup.event_lines().len();
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "build"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("its stop keeps failing at the provider (snapshot upload failed)"),
        "{stderr}"
    );
    let lines = setup.event_lines();
    let force = position(
        &lines,
        before,
        "provider POST /sandboxes/bx_b/stop {\"force\":true}",
    );
    let create = position(&lines, force, "provider POST /sandboxes ");
    assert!(
        !lines[before..create]
            .iter()
            .any(|l| l.contains("/sandboxes/bx_b/resume"))
    );
    let save = position(&lines, create, "provider POST /saved-snapshots");
    position(&lines, save, "provider DELETE /sandboxes/bx_b ");
    assert_ne!(json_of(&output.stdout)["base"]["builder_id"], "bx_b");
}

#[test]
fn a_rebuild_waits_for_the_new_artifact_not_a_stale_ready() {
    let setup = project("base-rebuild");
    let world = world();
    let boat = boat(&setup, Arc::clone(&world));
    let build = || {
        let output = setup
            .cmd(&boat)
            .args(["--json", "base", "build"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        json_of(&output.stdout)
    };
    build();
    // The base ref moves; the rebuild's save is answered with the old
    // artifact as ready a few times before the new save shows.
    fs::write(setup.repo().join("deps.lock"), "v2\n").unwrap();
    git(&setup.repo(), &["commit", "-qam", "bump"]);
    git(
        &setup.repo(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    world.lock().unwrap().stale_polls = 3;
    let report = build();
    assert_eq!(
        report["base"]["commit"],
        git(&setup.repo(), &["rev-parse", "HEAD"])
    );
    let lines = setup.event_lines();
    let second_save = lines
        .iter()
        .rposition(|line| line.starts_with("provider POST /saved-snapshots"))
        .unwrap();
    let polls = lines[second_save..]
        .iter()
        .filter(|line| line.starts_with("provider GET /saved-snapshots/bp-app"))
        .count();
    // Three stale answers, one `saving`, then the new artifact's `ready`.
    assert_eq!(polls, 5, "{lines:#?}");
    assert!(world.lock().unwrap().stale["bp-app"] == 0);
}

fn result_frame(bytes: &[u8]) -> Value {
    let line = bytes
        .split(|b| *b == b'\n')
        .rfind(|line| !line.is_empty())
        .unwrap();
    serde_json::from_slice(line).unwrap()
}

#[test]
fn gate_checks_commits_in_isolation_and_keeps_its_own_cache() {
    let setup = project("gate-commit");
    let boat = boat(&setup, world());
    setup.cmd(&boat).arg("start").assert().success();
    let repo = setup.repo();
    let config = repo.join("boatparty.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("\n[gate]\ncommand = \"test $(cat deps.lock) = v1 && test ! -e dirty && mkdir -p ignored && echo cache > ignored/cache && echo formatted > deps.lock && touch new && exit 9\"\n");
    fs::write(&config, &text).unwrap();
    git(&repo, &["add", "boatparty.toml"]);
    git(&repo, &["commit", "-qm", "configure gate"]);
    let selected = git(&repo, &["rev-parse", "HEAD"]);
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", &selected],
    );
    fs::write(repo.join("deps.lock"), "v2\n").unwrap();
    git(&repo, &["commit", "-qam", "advance"]);
    fs::write(&config, "broken work in progress").unwrap();
    fs::write(repo.join("dirty"), "local only").unwrap();
    let output = setup
        .cmd(&boat)
        .args(["--json", "gate", "--default-branch"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(9),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let gate = result_frame(&output.stdout);
    assert_shape("gate", &gate);
    assert_eq!(gate["commit"], selected);
    assert_eq!(gate["member"]["name"], "bp-app-gate");
    assert_ne!(
        gate["member"]["id"],
        state(&setup)["projects"]["app"]["members"][0]["id"]
    );
    let patch = fs::read_to_string(gate["patch"].as_str().unwrap()).unwrap();
    assert!(patch.contains("+formatted") && patch.contains("b/new"));
    assert_eq!(fs::read_to_string(repo.join("deps.lock")).unwrap(), "v2\n");
    let remote = setup.remote().join("app");
    assert_eq!(
        fs::read_to_string(remote.join("deps.lock")).unwrap(),
        "v1\n"
    );
    assert!(!remote.join("new").exists());
    let second = setup
        .cmd(&boat)
        .env("FAKE_SSH_CHECK", "0")
        .args([
            "--json",
            "gate",
            "--commit",
            "HEAD",
            "--",
            "sh",
            "-c",
            "test -f ignored/cache && test $(cat deps.lock) = v2",
        ])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second = result_frame(&second.stdout);
    assert_eq!(second["member"], gate["member"]);
    assert_eq!(second["warm"], true);
    assert!(second["patch"].is_null());

    // A live SSH master also answers during restore. The dedicated path
    // must let recovery finish before another gate can use the checkout.
    let paths = boatparty::paths::Paths::resolve(|key| {
        (key == "BOATPARTY_HOME").then(|| setup.home().into_os_string())
    })
    .unwrap();
    boatparty::state::Store::new(&paths)
        .update(|state| {
            let slot = state
                .project_mut("app")
                .members
                .iter_mut()
                .find(|member| member.role == boatparty::state::Role::Gate)
                .unwrap();
            slot.recovery.restoring = true;
            Ok(())
        })
        .unwrap();
    let after_restore = setup
        .cmd(&boat)
        .env("FAKE_SSH_CHECK", "0")
        .args(["--json", "gate", "--", "true"])
        .output()
        .unwrap();
    assert!(
        after_restore.status.success(),
        "{}",
        String::from_utf8_lossy(&after_restore.stderr)
    );
    let after_restore = result_frame(&after_restore.stdout);
    assert_eq!(after_restore["warm"], false);
    assert_eq!(after_restore["member"], gate["member"]);
}

fn wait_for(predicate: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !predicate() {
        assert!(std::time::Instant::now() < deadline, "timed out");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn gate_refuses_concurrent_checks_and_obeys_the_project_cap() {
    let setup = project("gate-busy");
    let boat = boat(&setup, world());
    let waiting = setup.root.path().join("waiting");
    let done = setup.root.path().join("done");
    let line = format!(
        "touch '{}' && for i in $(seq 1 200); do test -e '{}' && exit 0; sleep 0.1; done; exit 1",
        waiting.display(),
        done.display()
    );
    let mut child = setup
        .spawn_cmd(&boat)
        .args(["gate", "--", "bash", "-c", &line])
        .spawn()
        .unwrap();
    wait_for(|| waiting.exists());
    let output = setup
        .cmd(&boat)
        .args(["--json", "gate", "--", "true"])
        .output()
        .unwrap();
    fs::write(done, "").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(output.status.code(), Some(125));
    assert_eq!(result_frame(&output.stdout)["error"]["code"], "gate_busy");
    // A gate takes a slot away from ordinary acquisition too.
    let account = setup.home().join("config/account.toml");
    let cfg = fs::read_to_string(&account).unwrap();
    fs::write(
        &account,
        cfg.replace("max_sandboxes = 8", "max_sandboxes = 1")
            .replace("acquire_wait_seconds = 900", "acquire_wait_seconds = 0"),
    )
    .unwrap();
    let output = setup.cmd(&boat).args(["--json", "start"]).output().unwrap();
    assert_eq!(json_of(&output.stdout)["error"]["code"], "pool_exhausted");
}

#[test]
fn stale_base_refresh_runs_detached_once_and_reports_failures() {
    let setup = project("base-auto");
    let world = world();
    let boat = boat(&setup, Arc::clone(&world));
    setup.cmd(&boat).args(["base", "build"]).assert().success();
    let built = state(&setup)["projects"]["app"]["base"]["built_at"].to_string();
    let ready = setup.root.path().join("refresh-began");
    let done = setup.root.path().join("refresh-finish");
    let cfg = setup.repo().join("boatparty.toml");
    let text = fs::read_to_string(&cfg).unwrap().replace("[base]","[base]\nauto_refresh = true\nmax_commits_behind = 1").replace("echo warmed > ignored/warm.out",&format!("touch '{}' && for i in $(seq 1 200); do test -e '{}' && exit 6; sleep 0.1; done; exit 7",ready.display(),done.display()));
    fs::write(&cfg, text).unwrap();
    git(&setup.repo(), &["commit", "-qam", "advance base ref"]);
    git(
        &setup.repo(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    setup.cmd(&boat).arg("start").assert().success();
    wait_for(|| ready.exists());
    for args in [vec!["--json", "base", "status"], vec!["--json", "status"]] {
        let output = setup.cmd(&boat).args(&args).output().unwrap();
        let doc = json_of(&output.stdout);
        let view = if args.len() == 3 { &doc } else { &doc["base"] };
        assert_eq!(view["refreshing"], true);
    }
    setup
        .cmd(&boat)
        .args(["refresh-base", "app", &built])
        .assert()
        .success();
    fs::write(done, "").unwrap();
    wait_for(|| state(&setup)["projects"]["app"]["last_refresh_error"] == "base_build_failed");
    assert!(state(&setup)["projects"]["app"]["refresh_pid"].is_null());
    assert_eq!(world.lock().unwrap().generations["bp-app"], 1);
    let log = fs::read_to_string(setup.home().join("state/base-refresh-app.log")).unwrap();
    assert_eq!(log.lines().count(), 2, "{log}");
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "status"])
        .output()
        .unwrap();
    let detail = json_of(&output.stdout)["refresh_detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        detail.contains("after a new member") && detail.contains("exit 6"),
        "{detail}"
    );
    let cfg = setup.repo().join("boatparty.toml");
    let text = fs::read_to_string(&cfg)
        .unwrap()
        .replace("auto_refresh = true", "auto_refresh = false");
    fs::write(&cfg, text).unwrap();
    let output = setup
        .cmd(&boat)
        .args(["--json", "base", "status"])
        .output()
        .unwrap();
    assert!(json_of(&output.stdout)["last_refresh_error"].is_null());
}

#[test]
fn stale_base_refresh_obeys_the_project_start_ledger() {
    let setup = project("base-auto-limits");
    let world = world();
    let boat = boat(&setup, Arc::clone(&world));
    setup.cmd(&boat).args(["base", "build"]).assert().success();
    setup
        .cmd(&boat)
        .args(["limits", "set", "project", "app", "starts_per_day=2"])
        .assert()
        .success();
    let cfg = setup.repo().join("boatparty.toml");
    let text = fs::read_to_string(&cfg)
        .unwrap()
        .replace("[base]", "[base]\nauto_refresh = true\nmax_age_hours = 0");
    fs::write(cfg, text).unwrap();
    setup.cmd(&boat).arg("start").assert().success();
    wait_for(|| state(&setup)["projects"]["app"]["last_refresh_error"] == "daily_start_limit");
    assert_eq!(world.lock().unwrap().sandboxes["bx_b"].state, "archived");
    assert_eq!(world.lock().unwrap().generations["bp-app"], 1);
    assert_eq!(state(&setup)["starts"].as_array().unwrap().len(), 2);
}
