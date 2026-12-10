//! Replacing a builder that cannot stop.
//!
//! A builder whose stop did not finish (its disk saves keep failing at the
//! provider) never saves a base again. `base build` retires it before it
//! brings a builder up: it forces a stop still in progress, drops the
//! builder's record and keeps its id in `retired_builders`. The build then
//! creates a new builder through the usual isolated create, so it starts
//! blank with a fresh sync. The retired builder is deleted only once the
//! new base is saved; a delete that fails is tried again by the next
//! successful build or by `base rm`.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::Context;
use crate::error::AppError;
use crate::pool::remove::delete_sandbox;
use crate::pool::stuck::{self, StopCheck};
use crate::pool::{Pool, wait};
use crate::provider::SandboxState;
use crate::state::{RetiredBuilder, Role, Store};
use crate::system;
use crate::transport::ssh::SshTarget;

/// Retire the project's builder when it must be replaced. Leaves a builder
/// in use alone: bringing it up refuses it.
pub(super) fn retire_if_stuck(ctx: &Context, pool: &Pool<'_>) -> Result<(), AppError> {
    let state = pool.store.load()?;
    let Some(builder) = state
        .project(&pool.project)
        .and_then(|p| p.members.iter().find(|m| m.role == Role::Builder))
        .cloned()
    else {
        return Ok(());
    };
    let Some(id) = builder.id.clone() else {
        return Ok(());
    };
    if builder.busy() {
        return Ok(());
    }
    let sandbox = wait::retry(Duration::from_secs(60), wait::transient, || {
        pool.provider.get(&id)
    })?;
    if sandbox.state == SandboxState::Gone {
        return Ok(());
    }
    let seen = builder.recovery.stopping_since;
    let look = stuck::check(
        &sandbox,
        seen,
        system::now_ms(),
        stuck::limit(Role::Builder),
        false,
    );
    let Some(reason) =
        stuck::builder_replacement(&sandbox, builder.recovery.replace.as_deref(), &look)
    else {
        if look.since() != seen {
            stuck::record_since(&pool.store, &pool.project, &builder, look.since())?;
        }
        return Ok(());
    };
    ctx.out.note(format_args!(
        "replacing the builder {} ({id}): {reason}. The new builder starts blank, so this \
         build is cold; {id} is deleted once the new base is saved",
        builder.name
    ));
    if sandbox.state != SandboxState::Stopped && !matches!(look, StopCheck::Forcing { .. }) {
        // Its warm-up was never saved; nothing of value is lost.
        if let Err(error) = wait::retry(Duration::from_secs(60), wait::transient, || {
            pool.provider.force_stop(&id)
        }) {
            ctx.out.note(format_args!(
                "could not force {} ({id}) to stop: {error}; it is deleted once the new base \
                 is saved",
                builder.name
            ));
        }
    }
    let target = SshTarget::for_sandbox(&ctx.paths, &id);
    target.close_master();
    target.remove_files();
    let project = pool.project.clone();
    pool.store.update(|state| {
        let slot = state.project_mut(&project);
        slot.remove_by_key(&builder.create_key);
        if !slot.retired_builders.iter().any(|r| r.id == id) {
            slot.retired_builders.push(RetiredBuilder {
                id: id.clone(),
                name: builder.name.clone(),
                reason: reason.clone(),
                at: system::now_ms(),
            });
        }
        Ok(())
    })
}

/// The ids of the project's retired builders.
pub(super) fn retired_ids(store: &Store, project: &str) -> Result<BTreeSet<String>, AppError> {
    Ok(store
        .load()?
        .project(project)
        .map(|p| p.retired_builders.iter().map(|r| r.id.clone()).collect())
        .unwrap_or_default())
}

/// Delete every retired builder; one that fails stays recorded for the
/// next attempt. Returns the ids deleted (or found already gone).
pub(super) fn delete_retired(ctx: &Context, pool: &Pool<'_>) -> Result<Vec<String>, AppError> {
    let retired = pool
        .store
        .load()?
        .project(&pool.project)
        .map(|p| p.retired_builders.clone())
        .unwrap_or_default();
    let mut deleted = Vec::new();
    for builder in retired {
        match delete_sandbox(
            &ctx.paths,
            pool.provider,
            ctx.out,
            &builder.name,
            &builder.id,
        ) {
            Ok(_) => {
                let project = pool.project.clone();
                pool.store.update(|state| {
                    state
                        .project_mut(&project)
                        .retired_builders
                        .retain(|r| r.id != builder.id);
                    Ok(())
                })?;
                ctx.out.note(format_args!(
                    "deleted the replaced builder {} ({})",
                    builder.name, builder.id
                ));
                deleted.push(builder.id);
            }
            Err(error) => ctx.out.note(format_args!(
                "could not delete the replaced builder {} ({}) yet: {error}; the next \
                 `boatparty base build` or `boatparty base rm` tries again",
                builder.name, builder.id
            )),
        }
    }
    Ok(deleted)
}
