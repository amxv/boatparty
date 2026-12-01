//! Project helpers have remote lifetimes. Discovery keeps the last observed
//! health per member, and the idle helper rechecks before extending its TTL.
use std::process::Stdio;

use serde_json::{Value, json};

use crate::Context;
use crate::error::AppError;
use crate::paths::Paths;
use crate::runner::{EXIT_MISSING, RunnerHost, RunnerSpec, SshRunner, remote_invocation_in};
use crate::state::{Member, Store};
use crate::transport::ssh::SshTarget;

pub fn run(
    ctx: &Context,
    member: Option<&str>,
    action: &str,
    name: Option<&str>,
) -> Result<u8, AppError> {
    let ended = super::session::with_session(ctx, member, "service", |held| {
        let spec = RunnerSpec::new(held.config.config());
        let host = SshRunner {
            target: held.target.clone(),
            upload: None,
            spec: Some(spec.clone()),
            dedicated: None,
        };
        let args = [
            "service",
            held.project,
            spec.hash(),
            action,
            name.unwrap_or(""),
        ]
        .map(String::from);
        let invoke = || {
            host.command(&args)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| AppError::io("running service command", e))
        };
        let mut output = invoke()?;
        if output.status.code() == Some(EXIT_MISSING) {
            host.install()?;
            output = invoke()?;
        }
        if !output.status.success() {
            return Err(AppError::new(
                "service_failed",
                String::from_utf8_lossy(&output.stderr).trim(),
            ));
        }
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout)
            .map_err(|_| AppError::new("service_failed", "invalid service status from runner"))?;
        Store::new(&ctx.paths).update(|state| {
            if let Some(m) = state
                .project_mut(held.project)
                .find_mut_by_key(&held.member.create_key)
            {
                configure(m, &spec, !held.config.config().service.is_empty());
                let mut all = if name.is_some() {
                    observed(m)
                } else {
                    Vec::new()
                };
                all.retain(|old| !rows.iter().any(|row| row["name"] == old["name"]));
                all.extend(rows.clone());
                m.extra.insert("services".into(), json!(all));
            }
            Ok(())
        })?;
        if ctx.out.is_json() {
            ctx.out
                .document(&json!({"ok":true,"member":held.member.name,"services":rows}));
        } else {
            for row in rows {
                ctx.out.text(summary(&row));
            }
        }
        Ok(0)
    })?;
    let code = ended.value?;
    Ok(ended.interrupted.unwrap_or(code))
}

pub fn configure(member: &mut Member, spec: &RunnerSpec, enabled: bool) {
    if enabled {
        member.extra.insert(
            "service_spec".into(),
            json!({"hash":spec.hash(),"checkout":spec.checkout()}),
        );
    } else {
        member.extra.remove("services");
        member.extra.remove("service_spec");
    }
}

pub fn observed(member: &Member) -> Vec<Value> {
    member
        .extra
        .get("services")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub fn summary(row: &Value) -> String {
    format!(
        "  {}: {}",
        row["name"].as_str().unwrap_or("?"),
        if row["ready"] == true {
            "ready"
        } else {
            "down"
        }
    )
}

pub fn refresh(paths: &Paths, project: &str, id: &str) -> Result<bool, AppError> {
    let store = Store::new(paths);
    let state = store.load()?;
    let Some(member) = state.project(project).and_then(|p| p.find(id)) else {
        return Ok(false);
    };
    let Some(spec) = member.extra.get("service_spec") else {
        return Ok(false);
    };
    let Some(hash) = spec["hash"].as_str() else {
        return Ok(false);
    };
    let args = ["service", project, hash, "status", ""].map(String::from);
    let target = SshTarget::for_sandbox(paths, id);
    let output = target
        .ssh()
        .arg("-T")
        .arg(&target.alias)
        .arg(remote_invocation_in(spec["checkout"].as_str(), &args))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| AppError::io("checking services", e))?;
    if !output.status.success() {
        return Ok(false);
    }
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout)
        .map_err(|_| AppError::new("service_failed", "invalid health response"))?;
    let awake = rows
        .iter()
        .any(|r| r["keep_awake"] == true && r["running"] == true);
    store.update(|state| {
        if let Some(m) = state
            .project_mut(project)
            .find_mut_by_key(&member.create_key)
            && m.extra.get("service_spec") == Some(spec)
        {
            m.extra.insert("services".into(), json!(rows));
            return Ok(awake);
        }
        Ok(false)
    })
}
