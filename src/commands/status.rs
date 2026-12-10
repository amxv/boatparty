//! `boatparty status`: this project's members, as recorded and as the
//! provider reports them.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use super::WorkspaceContext;
use crate::Context;
use crate::error::AppError;
use crate::paths::Paths;
use crate::pool::{LABEL_PROJECT, wait};
use crate::provider::{Sandbox, SandboxState};
use crate::state::Member;
use crate::transport::ssh::SshTarget;

pub fn run(ctx: &Context) -> Result<u8, AppError> {
    let wctx = WorkspaceContext::open(ctx)?;
    let pool = wctx.pool(ctx);
    let project = pool.project.clone();
    let workspace = wctx.workspace.key();
    let listed = wait::retry(Duration::from_secs(60), wait::transient, || {
        wctx.provider.list_by_label(LABEL_PROJECT, &project)
    })?;
    // Remember when each stop was first seen, so a stuck one is reported.
    crate::pool::stuck::observe(&pool.store, &project, &listed)?;
    let state = pool.store.load()?;
    let current_base = state
        .project(&project)
        .and_then(crate::base::record)
        .map(|base| base.built_at);
    let mut members = state
        .project(&project)
        .map(|pool| pool.members.clone())
        .unwrap_or_default();
    let retired: Vec<String> = state
        .project(&project)
        .map(|p| p.retired_builders.iter().map(|r| r.id.clone()).collect())
        .unwrap_or_default();
    let mut by_id: BTreeMap<String, Sandbox> = listed
        .into_iter()
        .map(|sandbox| (sandbox.id.clone(), sandbox))
        .collect();
    let expected = wctx.project.environment();
    let latest = super::env::expected_version(&wctx, ctx).unwrap_or_else(|e| {
        ctx.out.note(format_args!(
            "cannot verify latest environment version: {e}"
        ));
        None
    });
    let mut rows = Vec::new();
    for member in &mut members {
        let sandbox = match &member.id {
            Some(id) => match by_id.remove(id) {
                Some(sandbox) => Some(sandbox),
                // Not listed: ask directly, which also tells a deleted one apart.
                None => Some(wait::retry(
                    Duration::from_secs(60),
                    wait::transient,
                    || wctx.provider.get(id),
                )?),
            },
            None => None,
        };
        if member.extra.contains_key("service_spec")
            && let Some(s) = &sandbox
            && s.state == SandboxState::Running
        {
            super::services::refresh(&ctx.paths, &project, &s.id)?;
            if let Some(current) = pool
                .store
                .load()?
                .project(&project)
                .and_then(|p| p.find(&s.id))
            {
                member
                    .extra
                    .insert("services".into(), json!(super::services::observed(current)));
            }
        }
        let expected = if member.role == crate::state::Role::Builder {
            crate::base::isolation::builder_environment(member)
        } else {
            expected
        };
        let latest = if member.role == crate::state::Role::Builder {
            expected.map(|_| 1)
        } else {
            expected.and(latest)
        };
        if let Some(s) = &sandbox {
            super::env::remember(&pool.store, &project, s, expected)?;
        }
        let warning = sandbox
            .as_ref()
            .and_then(|s| s.environment.warning(expected, latest));
        rows.push((member, sandbox, warning));
    }
    let untracked: Vec<Sandbox> = by_id.into_values().collect();
    let (refreshing, last_refresh_error, refresh_detail) =
        super::base::refresh::status(ctx, &project, wctx.project.config().base.auto_refresh)?;
    let (mut base, base_note) = super::base::summary(ctx, &wctx.project, &wctx.workspace.root);

    let jobs = super::jobs::rows(ctx, &project)?;
    if ctx.out.is_json() {
        base["refreshing"] = json!(refreshing);
        base["refresh_detail"] = json!(refresh_detail);
        base["last_refresh_error"] = json!(last_refresh_error);
        ctx.out.document(&json!({
            "ok": true,
            "project": project,
            "workspace": workspace,
            "jobs":jobs,
            "members": rows
                .iter()
                .map(|(member, sandbox, warning)| {
                    let mut row = member_json(&ctx.paths, member, sandbox.as_ref(), &workspace);
                    row["base_warning"] = json!(crate::base::member_warning(member, current_base));
                    row["disk_warning"] = json!(member.extra.get("disk_warning"));
                    row["environment_warning"] = json!(warning);
                    row
                })
                .collect::<Vec<_>>(),
            "untracked": untracked.iter().map(|sandbox| json!({
                "id": sandbox.id,
                "name": sandbox.name,
                "state": sandbox.state.as_str(),
            })).collect::<Vec<_>>(),
            "base": base,
        }));
        return Ok(0);
    }

    ctx.out.text(format_args!("project {project}"));
    super::jobs::print(ctx, &jobs);
    if rows.is_empty() {
        ctx.out
            .text("no sandboxes; start one with `boatparty start`");
    }
    for (member, sandbox, warning) in &rows {
        let mine = member.affinity.as_deref() == Some(workspace.as_str());
        let state = state_word(member, sandbox.as_ref());
        let mut line = format!(
            "{} {:<20} {:<12} {:<9}",
            if mine { "*" } else { " " },
            member.name,
            member.id.as_deref().unwrap_or("-"),
            state
        );
        if let Some(sandbox) = sandbox
            && sandbox.state == SandboxState::Running
        {
            if sandbox.degraded_since.is_some() {
                line.push_str(" tunnel degraded");
            }
            line.push_str(&format!(" files {}", sandbox.hydration.as_str()));
            line.push_str(&format!(
                " auto-stop {}",
                sandbox.auto_stop_at.as_deref().unwrap_or("off")
            ));
        }
        if let Some(affinity) = &member.affinity {
            line.push_str(&format!(" for {affinity}"));
        }
        if let Some(warning) = warning {
            line.push_str(&format!("  {warning}"));
        }
        if let Some(warning) = crate::base::member_warning(member, current_base) {
            line.push_str(&format!("  {warning}"));
        }
        if let Some(warning) = member.extra.get("disk_warning").and_then(Value::as_str) {
            line.push_str(&format!("  {warning}"));
        }
        ctx.out.text(line.trim_end());
        for row in super::services::observed(member) {
            ctx.out.text(super::services::summary(&row));
        }
        for (lease, service) in crate::pool::service::services(&ctx.paths, member) {
            if service.started {
                let urls = service
                    .forwards
                    .iter()
                    .map(|f| f.url.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                ctx.out.text(format_args!(
                    "  {} (pid {}): {} {urls}",
                    if lease.kind == crate::state::LeaseKind::Serve {
                        "serve"
                    } else {
                        "forward"
                    },
                    lease.pid,
                    lease.label
                ));
            }
        }
        if let Some(broken) = &member.broken {
            ctx.out.text(format_args!(
                "  broken: {}; snapshot recovery is attempted before replacement",
                broken.reason
            ));
        }
        if let Some(sandbox) = sandbox
            && let Some(since) = member.recovery.stopping_since
            && sandbox.state != SandboxState::Stopped
        {
            ctx.out.text(format_args!(
                "  stopping since {}{}",
                crate::runs::rfc3339(since),
                sandbox
                    .stop
                    .as_ref()
                    .filter(|stop| stop.status.in_progress())
                    .map(|stop| format!(
                        " (stop {}{})",
                        stop.status.as_str(),
                        stop.error
                            .as_deref()
                            .map(|e| format!(": {e}"))
                            .unwrap_or_default()
                    ))
                    .unwrap_or_default()
            ));
        }
        if let Some(line) = stuck_line(member, sandbox.as_ref()) {
            ctx.out.text(line);
        }
    }
    for sandbox in &untracked {
        ctx.out.text(format_args!(
            "  {} {} {} {}",
            if retired.contains(&sandbox.id) {
                "replaced builder, deleted after the next base build:"
            } else {
                "untracked"
            },
            sandbox.name.as_deref().unwrap_or("-"),
            sandbox.id,
            sandbox.state
        ));
    }
    super::base::refresh::print(ctx, refreshing, refresh_detail.as_deref());
    if let Some(note) = base_note {
        ctx.out.text(note);
    }
    Ok(0)
}

fn state_word(member: &Member, sandbox: Option<&Sandbox>) -> &'static str {
    match (member.id.as_ref(), sandbox) {
        (None, _) => "pending",
        (Some(_), Some(sandbox)) => sandbox.state.as_str(),
        (Some(_), None) => "unknown",
    }
}

/// One member as `--json` shows it.
pub fn member_json(
    paths: &Paths,
    member: &Member,
    sandbox: Option<&Sandbox>,
    workspace: &str,
) -> Value {
    let ssh = member.id.as_deref().map(|id| {
        let target = SshTarget::for_sandbox(paths, id);
        json!({
            "host_alias": target.alias,
            "config": target.config.display().to_string(),
            "known_hosts": target.known_hosts.display().to_string(),
            "configured": target.config.exists(),
        })
    });
    json!({
        "name": member.name,
        "id": member.id,
        "role": member.role.as_str(),
        "services": super::services::observed(member),
        "state": state_word(member, sandbox),
        "health": sandbox.and_then(|s| s.health.as_ref()),
        "health_reason": sandbox.and_then(|s| s.health_reason.as_ref()),
        "restarted_from": member.recovery.snapshot_seconds,
        "hydration": sandbox.map(|sandbox| sandbox.hydration.as_str()),
        "size": sandbox.and_then(|sandbox| sandbox.size).map(|size| size.as_str()),
        "affinity": member.affinity,
        "this_workspace": member.affinity.as_deref() == Some(workspace),
        "auto_stop_at": sandbox.and_then(|sandbox| sandbox.auto_stop_at.clone()),
        "leases": member.live_leases().filter(|l| l.service.is_none() || crate::pool::service::held(paths,l)).map(|lease| json!({
            "pid": lease.pid,
            "kind": lease.kind,
            "label": lease.label,
            "started_at": lease.started_at,
            "service": lease.service,
        })).collect::<Vec<_>>(),
        "bringing_up": member.bringing_up,
        "ssh": ssh,
        "created_at": member.created_at,
        "last_used_at": member.last_used_at,
        "broken": member.broken.as_ref().map(|broken| broken.reason.clone()),
        "stop": sandbox.and_then(|s| s.stop.as_ref()).map(|stop| json!({
            "status": stop.status.as_str(),
            "error": stop.error,
            "forced": stop.forced,
        })),
        "stopping_since": member.recovery.stopping_since.map(crate::runs::rfc3339),
        "stuck_stop": stuck_json(member, sandbox),
    })
}

/// The member's stop when it is stuck: when it began and why.
fn stuck(member: &Member, sandbox: Option<&Sandbox>) -> Option<(u64, String)> {
    use crate::pool::stuck;
    match stuck::check(
        sandbox?,
        member.recovery.stopping_since,
        crate::system::now_ms(),
        stuck::limit(member.role),
        false,
    ) {
        stuck::StopCheck::Stuck { since, reason } => Some((since, reason)),
        _ => None,
    }
}

/// A stuck stop as `--json` shows it (`null` when there is none). The
/// writes since `snapshot_at` are at risk; `force_command` forces the stop
/// and discards them (`null` for the builder, which the next base build
/// replaces).
pub fn stuck_json(member: &Member, sandbox: Option<&Sandbox>) -> Value {
    let Some((since, reason)) = stuck(member, sandbox) else {
        return Value::Null;
    };
    json!({
        "since": crate::runs::rfc3339(since),
        "reason": reason,
        "snapshot_at": sandbox
            .and_then(|s| s.snapshot_seconds)
            .map(|s| crate::runs::rfc3339(s * 1000)),
        "force_command": (member.role != crate::state::Role::Builder)
            .then(|| format!("boatparty stop --force {}", member.name)),
    })
}

/// A stuck stop in words, for `status` and `pool`.
pub fn stuck_line(member: &Member, sandbox: Option<&Sandbox>) -> Option<String> {
    let (_, reason) = stuck(member, sandbox)?;
    Some(format!(
        "  stop stuck: {reason}. Writes since its last completed snapshot{} are at risk; {}",
        sandbox.map(crate::pool::stuck::kept).unwrap_or_default(),
        crate::pool::stuck::advice(member)
    ))
}
