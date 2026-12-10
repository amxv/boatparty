//! Stops that do not finish.
//!
//! boat saves a sandbox's disk before every stop. When those saves keep
//! failing, the stop does not finish: a gg-desktop builder stayed
//! `stopping`, and billed, for two days (docs/boat-facts.md). boatparty
//! bounds that wait. A stop still in progress past the limit is forced:
//! the sandbox keeps its last completed snapshot and loses what was written
//! after it, and the message says so. [`check`] and
//! [`builder_replacement`] are the pure decisions; [`force`] and
//! [`sweep`] apply them.

use std::time::Duration;

use super::wait;
use crate::error::AppError;
use crate::output::Output;
use crate::provider::{Provider, Sandbox, SandboxState, StopStatus};
use crate::state::{ForcedStop, Member, Role, Store};
use crate::system;

/// Overrides both limits below (seconds), for tests and tuning.
pub const STUCK_STOP_ENV: &str = "BOATPARTY_STUCK_STOP_SECONDS";
/// A pool or gate member still stopping after this long is force-stopped.
/// Longer than the builder's: forcing a member can lose its work, and idle
/// stops have taken nearly ten minutes.
pub const MEMBER_LIMIT: Duration = Duration::from_secs(15 * 60);
/// `base build` gives its builder's stop this long; forcing a builder
/// loses only its unsaved warm-up.
pub const BUILDER_LIMIT: Duration = Duration::from_secs(10 * 60);

/// The limit for this role, or the override.
pub fn limit(role: Role) -> Duration {
    std::env::var(STUCK_STOP_ENV)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .map_or(
            if role == Role::Builder {
                BUILDER_LIMIT
            } else {
                MEMBER_LIMIT
            },
            Duration::from_secs,
        )
}

/// Where a sandbox's stop stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopCheck {
    /// No stop in progress.
    Clear,
    /// A stop in progress since `since` (ms), within the limit.
    Stopping { since: u64 },
    /// A forced stop is in progress; there is nothing more to do.
    Forcing { since: u64 },
    /// Past the limit, or the provider gave up on a stop the caller asked
    /// for: force it.
    Stuck { since: u64, reason: String },
}

impl StopCheck {
    /// When the stop began, while one is in progress.
    pub fn since(&self) -> Option<u64> {
        match self {
            Self::Clear => None,
            Self::Stopping { since } | Self::Forcing { since } | Self::Stuck { since, .. } => {
                Some(*since)
            }
        }
    }
}

/// Look at one sandbox's stop at `now` (ms). `seen` is when boatparty first
/// saw this stop in progress (the member's `stopping_since`). `asked`: the
/// caller requested this stop and waits for it, so a stop the provider
/// gave up on (it keeps the sandbox running) is stuck at once. The stop
/// began at the earlier of `seen` and the provider's request time. An
/// auto-stop has no request time, so it counts from when boatparty first
/// saw it: never from a guess, since forcing can lose work.
pub fn check(
    sandbox: &Sandbox,
    seen: Option<u64>,
    now: u64,
    limit: Duration,
    asked: bool,
) -> StopCheck {
    let op = sandbox.stop.as_ref();
    let live = op.is_some_and(|op| op.status.in_progress());
    let gave_up = asked && op.is_some_and(|op| op.status == StopStatus::Failed);
    let stopping = sandbox.state == SandboxState::Stopping
        || (sandbox.state == SandboxState::Running && (live || gave_up));
    if !stopping {
        return StopCheck::Clear;
    }
    let mut since = seen.unwrap_or(now).min(now);
    if live && let Some(at) = op.and_then(|op| op.requested_at) {
        since = since.min(at);
    }
    if live && op.is_some_and(|op| op.forced) {
        return StopCheck::Forcing { since };
    }
    let error = op
        .and_then(|op| op.error.as_deref())
        .map(|error| first_line(error, 160));
    if gave_up {
        return StopCheck::Stuck {
            since,
            reason: format!(
                "the provider gave up on its stop{}",
                error.map(|e| format!(" ({e})")).unwrap_or_default()
            ),
        };
    }
    let elapsed = now.saturating_sub(since);
    if u128::from(elapsed) < limit.as_millis() {
        return StopCheck::Stopping { since };
    }
    let failing = op.is_some_and(|op| op.status == StopStatus::Failing);
    StopCheck::Stuck {
        since,
        reason: format!(
            "it has been stopping for {}{}",
            minutes(elapsed),
            match (failing, error) {
                (_, Some(error)) =>
                    format!(" and the provider's save of its disk keeps failing ({error})"),
                (true, None) => " and the provider's save of its disk keeps failing".to_string(),
                (false, None) => String::new(),
            }
        ),
    }
}

/// Why `base build` must replace this builder rather than reuse it: it was
/// marked when its stop had to be forced, its stop is stuck, or the
/// provider reports its last stop failing or failed while it has not
/// stopped. A builder whose saves fail never saves a base again.
pub fn builder_replacement(
    sandbox: &Sandbox,
    marked: Option<&str>,
    check: &StopCheck,
) -> Option<String> {
    if let Some(reason) = marked {
        return Some(reason.to_string());
    }
    if let StopCheck::Stuck { reason, .. } = check {
        return Some(reason.clone());
    }
    if matches!(sandbox.state, SandboxState::Stopped | SandboxState::Gone) {
        return None;
    }
    let op = sandbox.stop.as_ref()?;
    let error = op
        .error
        .as_deref()
        .map(|e| format!(" ({})", first_line(e, 160)))
        .unwrap_or_default();
    match op.status {
        StopStatus::Failing => Some(format!("its stop keeps failing at the provider{error}")),
        StopStatus::Failed => Some(format!("its last stop failed at the provider{error}")),
        _ => None,
    }
}

/// Force-stop a member whose stop is stuck, record it, and say what that
/// costs. A builder is also marked for replacement.
pub fn force(
    store: &Store,
    provider: &dyn Provider,
    out: Output,
    project: &str,
    member: &Member,
    sandbox: &Sandbox,
    reason: &str,
) -> Result<(), AppError> {
    let id = sandbox.id.as_str();
    let kept = sandbox
        .snapshot_seconds
        .map(|seconds| format!(" (saved {})", crate::runs::rfc3339(seconds * 1000)))
        .unwrap_or_default();
    out.note(format_args!(
        "{} ({id}) is stuck stopping: {reason}; forcing it to stop. It keeps its last \
         completed snapshot{kept}: anything written on it after that is lost",
        member.name
    ));
    wait::retry(Duration::from_secs(60), wait::transient, || {
        provider.force_stop(id)
    })?;
    let forced = ForcedStop {
        at: system::now_ms(),
        reason: reason.to_string(),
        snapshot_seconds: sandbox.snapshot_seconds,
    };
    store.update(|state| {
        if let Some(slot) = state
            .project_mut(project)
            .members
            .iter_mut()
            .find(|m| m.create_key == member.create_key && m.id.as_deref() == Some(id))
        {
            slot.recovery.forced_stop = Some(forced.clone());
            if slot.role == Role::Builder && slot.recovery.replace.is_none() {
                slot.recovery.replace = Some(format!("its stop had to be forced: {reason}"));
            }
        }
        Ok(())
    })
}

/// boatparty forced this member's stop moments ago: wait for that force
/// rather than repeat it (a listing may not say that a force is running).
pub fn recently_forced(member: &Member, now: u64) -> bool {
    member
        .recovery
        .forced_stop
        .as_ref()
        .is_some_and(|forced| now.saturating_sub(forced.at) < 5 * 60_000)
}

/// Record when each member of `project` in `listed` was first seen
/// stopping, and force-stop those stuck past their limit, unless another
/// live process is bringing one up (it decides). Returns the names forced.
/// A failed force is reported and left to the next look.
pub fn sweep(
    store: &Store,
    provider: &dyn Provider,
    out: Output,
    project: &str,
    listed: &[Sandbox],
) -> Result<Vec<String>, AppError> {
    let members = store
        .load()?
        .project(project)
        .map(|pool| pool.members.clone())
        .unwrap_or_default();
    let now = system::now_ms();
    let mut forced = Vec::new();
    for member in &members {
        let Some(sandbox) = member
            .id
            .as_deref()
            .and_then(|id| listed.iter().find(|s| s.id == id))
        else {
            continue;
        };
        let seen = member.recovery.stopping_since;
        let look = check(sandbox, seen, now, limit(member.role), false);
        if look.since() != seen {
            record_since(store, project, member, look.since())?;
        }
        if let StopCheck::Stuck { reason, .. } = &look
            && !member.bring_up_claimed_by_other()
            && !recently_forced(member, now)
        {
            match force(store, provider, out, project, member, sandbox, reason) {
                Ok(()) => forced.push(member.name.clone()),
                Err(error) => out.note(format_args!(
                    "could not force {} to stop: {error}; it is tried again the next time \
                     boatparty looks at it",
                    member.name
                )),
            }
        }
    }
    Ok(forced)
}

/// Set (or clear) when the member's current stop was first seen.
pub fn record_since(
    store: &Store,
    project: &str,
    member: &Member,
    since: Option<u64>,
) -> Result<(), AppError> {
    store.update(|state| {
        if let Some(slot) = state
            .project_mut(project)
            .members
            .iter_mut()
            .find(|m| m.create_key == member.create_key && m.id == member.id)
        {
            slot.recovery.stopping_since = since;
        }
        Ok(())
    })
}

/// A whole number of minutes, in words.
pub fn minutes(ms: u64) -> String {
    match ms / 60_000 {
        0 => "less than a minute".to_string(),
        1 => "1 minute".to_string(),
        n => format!("{n} minutes"),
    }
}

fn first_line(text: &str, max: usize) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(max)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{StopOperation, StopStatus};

    const MIN: u64 = 60_000;
    const NOW: u64 = 1_000 * MIN;
    const LIMIT: Duration = Duration::from_secs(10 * 60);

    /// (sandbox, seen minutes ago, asked, expected: `None` clear, or the
    /// minutes since the stop began and its kind).
    type CheckRow = (Sandbox, Option<u64>, bool, Option<(u64, &'static str)>);
    /// (sandbox, marked, check, expected reason).
    type ReplaceRow<'a> = (Sandbox, Option<&'a str>, &'a StopCheck, Option<&'a str>);

    fn sandbox(state: SandboxState, stop: Option<(StopStatus, Option<u64>, bool)>) -> Sandbox {
        let mut sandbox = Sandbox::gone("bx_1");
        sandbox.state = state;
        sandbox.stop = stop.map(|(status, requested_at, forced)| StopOperation {
            status,
            error: matches!(status, StopStatus::Failing | StopStatus::Failed)
                .then(|| "upload failed\nretrying".to_string()),
            requested_at,
            forced,
        });
        sandbox
    }

    #[test]
    fn a_stop_is_stuck_only_past_the_limit_or_when_the_provider_gave_up_on_ours() {
        use SandboxState::*;
        use StopStatus::*;
        let table: Vec<CheckRow> = vec![
            (sandbox(Running, None), None, false, None),
            (
                sandbox(Stopped, Some((Completed, None, false))),
                Some(30),
                false,
                None,
            ),
            (sandbox(Gone, None), Some(30), true, None),
            // A stop first seen now, or seen within the limit.
            (sandbox(Stopping, None), None, false, Some((0, "stopping"))),
            (
                sandbox(Stopping, None),
                Some(9),
                false,
                Some((9, "stopping")),
            ),
            (
                sandbox(Stopping, None),
                Some(10),
                false,
                Some((10, "stuck")),
            ),
            // The provider's request time counts while its stop runs.
            (
                sandbox(Stopping, Some((Pending, Some(NOW - 3 * MIN), false))),
                None,
                false,
                Some((3, "stopping")),
            ),
            (
                sandbox(Stopping, Some((Failing, Some(NOW - 12 * MIN), false))),
                Some(1),
                false,
                Some((12, "stuck")),
            ),
            // A refused stop keeps the sandbox running while it is retried.
            (
                sandbox(Running, Some((Failing, Some(NOW - 11 * MIN), false))),
                None,
                false,
                Some((11, "stuck")),
            ),
            (
                sandbox(Running, Some((Pending, Some(NOW - 2 * MIN), false))),
                None,
                false,
                Some((2, "stopping")),
            ),
            // A stop the provider gave up on: the sandbox runs again. Stuck
            // only for the caller that asked for it.
            (
                sandbox(Running, Some((Failed, None, false))),
                Some(30),
                false,
                None,
            ),
            (
                sandbox(Running, Some((Failed, None, false))),
                Some(1),
                true,
                Some((1, "stuck")),
            ),
            // Superseded by a resume, or unknown: not a stop in progress.
            (
                sandbox(Running, Some((Superseded, None, false))),
                Some(30),
                true,
                None,
            ),
            (
                sandbox(Running, Some((Unknown, Some(NOW - 60 * MIN), false))),
                None,
                false,
                None,
            ),
            // A force in progress is waited for, not repeated.
            (
                sandbox(Stopping, Some((Pending, Some(NOW - 40 * MIN), true))),
                None,
                false,
                Some((40, "forcing")),
            ),
        ];
        for (index, (sandbox, seen, asked, expected)) in table.into_iter().enumerate() {
            let got = check(&sandbox, seen.map(|m| NOW - m * MIN), NOW, LIMIT, asked);
            let shape = match &got {
                StopCheck::Clear => None,
                StopCheck::Stopping { since } => Some(((NOW - since) / MIN, "stopping")),
                StopCheck::Forcing { since } => Some(((NOW - since) / MIN, "forcing")),
                StopCheck::Stuck { since, .. } => Some(((NOW - since) / MIN, "stuck")),
            };
            assert_eq!(shape, expected, "row {index}: {got:?}");
        }
    }

    #[test]
    fn an_auto_stop_counts_from_when_it_was_seen_and_the_reason_names_the_failure() {
        // The auto-stop deadline is never taken as the start of the stop.
        let mut idle = sandbox(SandboxState::Stopping, None);
        idle.auto_stop_at = Some(crate::runs::rfc3339(NOW - 60 * MIN));
        assert_eq!(
            check(&idle, None, NOW, LIMIT, false),
            StopCheck::Stopping { since: NOW }
        );
        let StopCheck::Stuck { since, reason } =
            check(&idle, Some(NOW - 20 * MIN), NOW, LIMIT, false)
        else {
            panic!("an auto-stop seen 20 minutes ago is stuck");
        };
        assert_eq!(since, NOW - 20 * MIN);
        assert_eq!(reason, "it has been stopping for 20 minutes");
        let failing = sandbox(
            SandboxState::Stopping,
            Some((StopStatus::Failing, Some(NOW - 15 * MIN), false)),
        );
        let StopCheck::Stuck { reason, .. } = check(&failing, None, NOW, LIMIT, false) else {
            panic!("stuck");
        };
        assert_eq!(
            reason,
            "it has been stopping for 15 minutes and the provider's save of its disk keeps \
             failing (upload failed)"
        );
        let gave_up = sandbox(
            SandboxState::Running,
            Some((StopStatus::Failed, None, false)),
        );
        let StopCheck::Stuck { reason, .. } = check(&gave_up, None, NOW, LIMIT, true) else {
            panic!("stuck");
        };
        assert_eq!(reason, "the provider gave up on its stop (upload failed)");
    }

    #[test]
    fn a_builder_is_replaced_when_marked_stuck_or_failing_to_stop() {
        use SandboxState::*;
        use StopStatus::*;
        let stuck = StopCheck::Stuck {
            since: 0,
            reason: "it has been stopping for 12 minutes".into(),
        };
        let table: Vec<ReplaceRow> = vec![
            (sandbox(Stopped, None), None, &StopCheck::Clear, None),
            (sandbox(Running, None), None, &StopCheck::Clear, None),
            (
                sandbox(Stopped, None),
                Some("forced"),
                &StopCheck::Clear,
                Some("forced"),
            ),
            (
                sandbox(Stopping, None),
                None,
                &stuck,
                Some("it has been stopping for 12 minutes"),
            ),
            (
                sandbox(Stopping, None),
                None,
                &StopCheck::Stopping { since: 0 },
                None,
            ),
            (
                sandbox(Stopping, Some((Failing, None, false))),
                None,
                &StopCheck::Stopping { since: 0 },
                Some("its stop keeps failing at the provider (upload failed)"),
            ),
            (
                sandbox(Running, Some((Failed, None, false))),
                None,
                &StopCheck::Clear,
                Some("its last stop failed at the provider (upload failed)"),
            ),
            // Stopped after all: the failure is history.
            (
                sandbox(Stopped, Some((Failed, None, false))),
                None,
                &StopCheck::Clear,
                None,
            ),
            (
                sandbox(Running, Some((Completed, None, false))),
                None,
                &StopCheck::Clear,
                None,
            ),
            (
                sandbox(Running, Some((Superseded, None, false))),
                None,
                &StopCheck::Clear,
                None,
            ),
        ];
        for (index, (sandbox, marked, look, expected)) in table.into_iter().enumerate() {
            assert_eq!(
                builder_replacement(&sandbox, marked, look).as_deref(),
                expected,
                "row {index}"
            );
        }
    }

    #[test]
    fn minutes_read_naturally() {
        assert_eq!(minutes(59_000), "less than a minute");
        assert_eq!(minutes(61_000), "1 minute");
        assert_eq!(minutes(30 * MIN + 5), "30 minutes");
    }
}
