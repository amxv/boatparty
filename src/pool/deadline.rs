//! The auto-stop deadline boatparty last set on each member, and whether a
//! command may start on the warm path (no provider call) under it.
//!
//! Every deadline push goes through [`set_ttl`], which records the start of
//! the call plus the TTL: never later than the deadline the provider set.
//! The idle helper, the only caller that shortens a deadline, first lowers
//! the record with [`lower`], so a lost answer leaves it early, never late.
//!
//! Boat stops a member at its deadline whatever SSH is doing, and a master
//! opened before the stop can keep answering after it. So a command that
//! would start within [`MARGIN`] of the recorded deadline, after it, or with
//! no record, while no other live process holds a lease (whose heartbeat
//! keeps the deadline moving), goes through the bring-up instead: that
//! moves the deadline, confirms the member still runs, and resumes it when
//! boat has stopped it already.

use std::time::Duration;

use serde_json::json;

use crate::error::AppError;
use crate::provider::{Provider, ProviderError};
use crate::state::{Member, Store};
use crate::system;

/// Where the record lives in a member's record.
const KEY: &str = "auto_stop";

/// How long before the recorded deadline a command stops trusting the warm
/// path, at most. A shorter TTL gets half its length: a warm command's
/// heartbeat is due by then.
pub const MARGIN: Duration = Duration::from_secs(90);

/// The deadline boatparty last set on a member's sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoStop {
    /// The deadline, in milliseconds since the epoch.
    pub at_ms: u64,
    /// The TTL that set it.
    pub ttl_seconds: u64,
}

impl AutoStop {
    /// A member's record, when it is for its current sandbox.
    pub fn of(member: &Member) -> Option<Self> {
        let record = member.extra.get(KEY)?;
        if record.get("sandbox")?.as_str()? != member.id.as_deref()? {
            return None;
        }
        Some(Self {
            at_ms: record.get("at_ms")?.as_u64()?,
            ttl_seconds: record.get("ttl_seconds")?.as_u64()?,
        })
    }

    /// How close to the deadline a command confirms the member first.
    pub fn margin_ms(self) -> u64 {
        self.ttl_seconds
            .saturating_mul(500)
            .min(u64::try_from(MARGIN.as_millis()).unwrap_or(u64::MAX))
    }
}

/// Whether a command starting at `now_ms` may use the warm path. Pure.
pub fn warm_allowed(now_ms: u64, last: Option<AutoStop>, others_live: bool) -> bool {
    others_live || last.is_some_and(|stop| now_ms.saturating_add(stop.margin_ms()) < stop.at_ms)
}

/// Whether a live process other than `pid` holds a lease on the member.
pub fn others_live(member: &Member, pid: u32) -> bool {
    member.live_leases().any(|lease| lease.pid != pid)
}

/// Whether this process must confirm the member before a command starts
/// on it now.
pub fn must_confirm(member: &Member) -> bool {
    !warm_allowed(
        system::now_ms(),
        AutoStop::of(member),
        others_live(member, std::process::id()),
    )
}

/// Set the sandbox's auto-stop to now plus `ttl_seconds` and record it.
/// Failing to record never fails the push; the record then stays early.
pub fn set_ttl(
    provider: &dyn Provider,
    store: &Store,
    id: &str,
    ttl_seconds: u64,
) -> Result<(), ProviderError> {
    let started = system::now_ms();
    provider.set_ttl(id, ttl_seconds)?;
    let _ = record(store, id, deadline(started, ttl_seconds), false);
    Ok(())
}

/// Before a push that may shorten the deadline to `ttl_seconds` from now:
/// lower the record to that, so a push whose answer is lost leaves it early.
pub fn lower(store: &Store, id: &str, ttl_seconds: u64) -> Result<(), AppError> {
    record(store, id, deadline(system::now_ms(), ttl_seconds), true)
}

fn deadline(from_ms: u64, ttl_seconds: u64) -> AutoStop {
    AutoStop {
        at_ms: from_ms.saturating_add(ttl_seconds.saturating_mul(1000)),
        ttl_seconds,
    }
}

/// Write `stop` for the member with sandbox `id` (in any project).
/// `at_most`: only when it is earlier than the record.
fn record(store: &Store, id: &str, stop: AutoStop, at_most: bool) -> Result<(), AppError> {
    store.update(|state| {
        for pool in state.projects.values_mut() {
            for member in &mut pool.members {
                if member.id.as_deref() != Some(id)
                    || (at_most && AutoStop::of(member).is_some_and(|old| old.at_ms <= stop.at_ms))
                {
                    continue;
                }
                member.extra.insert(
                    KEY.into(),
                    json!({"sandbox": id, "at_ms": stop.at_ms, "ttl_seconds": stop.ttl_seconds}),
                );
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = 60_000;

    #[test]
    fn the_warm_path_is_taken_only_well_before_a_recorded_deadline() {
        let idle = |at_ms| {
            Some(AutoStop {
                at_ms,
                ttl_seconds: 300,
            })
        };
        let short = |at_ms| {
            Some(AutoStop {
                at_ms,
                ttl_seconds: 60,
            })
        };
        let now = 100 * MINUTE;
        for (case, last, others, warm) in [
            ("no record", None, false, false),
            ("far ahead", idle(now + 4 * MINUTE), false, true),
            ("just outside the margin", idle(now + 90_001), false, true),
            ("at the margin", idle(now + 90_000), false, false),
            ("inside the margin", idle(now + 30_000), false, false),
            ("at the deadline", idle(now), false, false),
            ("past the deadline", idle(now - MINUTE), false, false),
            ("long past", idle(1), false, false),
            // A one-minute TTL: half of it, 30 s, is the margin.
            ("short TTL, outside half", short(now + 30_001), false, true),
            ("short TTL, inside half", short(now + 29_000), false, false),
            // Another live lease's heartbeat keeps the deadline moving.
            ("past, another lease", idle(now - MINUTE), true, true),
            ("no record, another lease", None, true, true),
        ] {
            assert_eq!(warm_allowed(now, last, others), warm, "{case}");
        }
    }

    #[test]
    fn the_margin_is_ninety_seconds_or_half_a_shorter_ttl() {
        for (ttl, margin) in [
            (900, 90_000),
            (300, 90_000),
            (180, 90_000),
            (120, 60_000),
            (60, 30_000),
            (0, 0),
        ] {
            assert_eq!(
                AutoStop {
                    at_ms: 0,
                    ttl_seconds: ttl
                }
                .margin_ms(),
                margin,
                "{ttl}"
            );
        }
    }

    #[test]
    fn a_record_counts_only_for_the_sandbox_it_was_set_on() {
        let mut member = crate::pool::new_member("bp-app-1".into(), "k".into(), None, 0);
        member.id = Some("bx_2".into());
        member.extra.insert(
            KEY.into(),
            json!({"sandbox": "bx_1", "at_ms": 5, "ttl_seconds": 300}),
        );
        assert_eq!(AutoStop::of(&member), None);
        member.extra.insert(
            KEY.into(),
            json!({"sandbox": "bx_2", "at_ms": 5, "ttl_seconds": 300}),
        );
        assert_eq!(
            AutoStop::of(&member),
            Some(AutoStop {
                at_ms: 5,
                ttl_seconds: 300
            })
        );
    }

    #[test]
    fn lowering_never_moves_a_record_later() {
        let dir = std::env::temp_dir().join(format!("boatparty-deadline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.clone().into_os_string();
        let paths = crate::paths::Paths::resolve(|var| {
            (var == crate::paths::HOME_ENV).then(|| home.clone())
        })
        .unwrap();
        let store = Store::new(&paths);
        let mut member = crate::pool::new_member("bp-app-1".into(), "k".into(), None, 0);
        member.id = Some("bx_1".into());
        store
            .update(|state| {
                state.project_mut("app").members.push(member);
                Ok(())
            })
            .unwrap();
        let read = || AutoStop::of(&store.load().unwrap().projects["app"].members[0]);
        record(
            &store,
            "bx_1",
            AutoStop {
                at_ms: 1_000,
                ttl_seconds: 300,
            },
            true,
        )
        .unwrap();
        assert_eq!(read().unwrap().at_ms, 1_000, "a missing record is written");
        record(
            &store,
            "bx_1",
            AutoStop {
                at_ms: 5_000,
                ttl_seconds: 60,
            },
            true,
        )
        .unwrap();
        assert_eq!(read().unwrap().at_ms, 1_000, "lowered later");
        record(
            &store,
            "bx_1",
            AutoStop {
                at_ms: 500,
                ttl_seconds: 60,
            },
            true,
        )
        .unwrap();
        assert_eq!(
            read(),
            Some(AutoStop {
                at_ms: 500,
                ttl_seconds: 60
            })
        );
        record(
            &store,
            "bx_1",
            AutoStop {
                at_ms: 9_000,
                ttl_seconds: 240,
            },
            false,
        )
        .unwrap();
        assert_eq!(
            read().unwrap().at_ms,
            9_000,
            "a confirmed push always counts"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
