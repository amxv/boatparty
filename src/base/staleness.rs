//! How fresh a base is, judged locally: its age, how many commits the base
//! ref gained since the base commit, and whether any `[base] stale_inputs`
//! file differs between the two. Evaluation uses only local refs. Status and the optional
//! background refresh helper use the same thresholds.

use serde::Serialize;

use super::BaseRecord;
use super::reference;
use crate::sync::{WorktreeInfo, git};

/// A base this many commits behind its ref is reported stale.
pub const STALE_COMMITS: u64 = 50;
/// A base this old is reported stale.
pub const STALE_AGE_MS: u64 = 7 * 24 * 3_600_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Input {
    pub path: String,
    pub base: Option<String>,
    pub current: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Comparison {
    pub checkout_branch: Option<String>,
    pub checkout_commit: String,
    pub base_commit: String,
    pub base_ref: String,
    pub ref_commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Staleness {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison: Option<Comparison>,
    pub inputs: Option<Vec<Input>>,
    pub age_ms: u64,
    /// The base ref now (full name) and the commit it points at, when it
    /// resolves.
    #[serde(rename = "ref")]
    pub git_ref: Option<String>,
    pub ref_commit: Option<String>,
    /// Commits reachable from the ref but not from the base commit; `None`
    /// when this repository lacks the base commit or the ref.
    pub behind: Option<u64>,
    /// The `stale_inputs` files that differ between the base commit and the
    /// ref; `None` when that cannot be told.
    pub inputs_changed: Option<Vec<String>>,
    pub stale: bool,
    pub reasons: Vec<String>,
}

/// Judge `base` against the repository `info` describes now.
pub fn assess(
    info: &WorktreeInfo,
    base: &BaseRecord,
    settings: &crate::config::Base,
    now: u64,
) -> Staleness {
    let age_ms = now.saturating_sub(base.built_at);
    let wanted = settings.git_ref.as_deref().or(base.git_ref.as_deref());
    let current = reference::resolve(info, wanted).ok();
    let comparison = match &current {
        Some(r) if r.commit == info.head && (r.branch.is_none() || r.branch == info.branch) => None,
        _ => current
            .as_ref()
            .map(|r| r.name.as_str())
            .or(wanted)
            .map(|name| Comparison {
                checkout_branch: info.branch.clone(),
                checkout_commit: info.head.clone(),
                base_commit: base.commit.clone(),
                base_ref: name.to_string(),
                ref_commit: current.as_ref().map(|r| r.commit.clone()),
            }),
    };
    let have_base = reference::commit_of(info, &base.commit).is_some();
    let (behind, inputs) = match (&current, have_base) {
        (Some(current), true) => (
            count(info, &format!("{}..{}", base.commit, current.commit)),
            changed(info, &base.commit, &current.commit, &settings.stale_inputs),
        ),
        _ => (None, None),
    };
    let inputs_changed: Option<Vec<String>> = inputs.as_ref().map(|items| {
        items
            .iter()
            .filter(|item| item.base != item.current)
            .map(|item| item.path.clone())
            .collect()
    });
    let reasons = reasons(
        age_ms,
        behind,
        inputs_changed.as_deref(),
        current.as_ref().map(|current| current.name.as_str()),
        have_base,
        settings,
    );
    Staleness {
        comparison,
        inputs,
        age_ms,
        git_ref: current.as_ref().map(|current| current.name.clone()),
        ref_commit: current.map(|current| current.commit),
        behind,
        inputs_changed,
        stale: !reasons.is_empty(),
        reasons,
    }
}

/// Why a base counts as stale; empty when it does not.
pub fn reasons(
    age_ms: u64,
    behind: Option<u64>,
    inputs_changed: Option<&[String]>,
    git_ref: Option<&str>,
    have_base: bool,
    settings: &crate::config::Base,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(files) = inputs_changed
        && !files.is_empty()
    {
        reasons.push(format!("{} changed since the base", files.join(", ")));
    }
    if let Some(behind) = behind
        && behind >= settings.max_commits_behind.unwrap_or(STALE_COMMITS)
    {
        reasons.push(format!(
            "{behind} commits behind {}",
            short_ref(git_ref.unwrap_or("its ref"))
        ));
    }
    if !have_base {
        reasons.push("this repository does not have the base commit".to_string());
    }
    if age_ms
        >= settings
            .max_age_hours
            .map_or(STALE_AGE_MS, |hours| hours.saturating_mul(3_600_000))
    {
        let hours = age_ms / 3_600_000;
        reasons.push(if hours < 24 {
            format!("{hours} hours old")
        } else {
            format!("{} days old", hours / 24)
        });
    }
    reasons
}

/// `refs/remotes/origin/main` reads as `origin/main`.
pub fn short_ref(name: &str) -> &str {
    name.strip_prefix("refs/remotes/")
        .or_else(|| name.strip_prefix("refs/heads/"))
        .or_else(|| name.strip_prefix("refs/tags/"))
        .unwrap_or(name)
}

fn count(info: &WorktreeInfo, range: &str) -> Option<u64> {
    let output = git(&info.root, &["rev-list", "--count", range], &[], None, true).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn changed(info: &WorktreeInfo, from: &str, to: &str, files: &[String]) -> Option<Vec<Input>> {
    files
        .iter()
        .map(|path| {
            let object = |rev: &str| -> Option<Option<String>> {
                let clean = path
                    .split('/')
                    .filter(|s| !s.is_empty() && *s != ".")
                    .collect::<Vec<_>>()
                    .join("/");
                if clean.is_empty() {
                    return Some(Some(
                        crate::sync::git_text(
                            &info.root,
                            &["rev-parse", &format!("{rev}^{{tree}}")],
                        )
                        .ok()?,
                    ));
                }
                let out = git(
                    &info.root,
                    &["--literal-pathspecs", "ls-tree", "-z", rev, "--", &clean],
                    &[],
                    None,
                    true,
                )
                .ok()?;
                if !out.status.success() {
                    return None;
                }
                if out.stdout.is_empty() {
                    return Some(None);
                }
                let header = out.stdout.split(|b| *b == b'\t').next()?;
                Some(Some(
                    std::str::from_utf8(header)
                        .ok()?
                        .split_whitespace()
                        .nth(2)?
                        .to_string(),
                ))
            };
            Some(Input {
                path: path.clone(),
                base: object(from)?,
                current: object(to)?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_base_has_no_reasons() {
        assert!(
            reasons(
                1000,
                Some(3),
                Some(&[]),
                Some("HEAD"),
                true,
                &Default::default()
            )
            .is_empty()
        );
    }

    #[test]
    fn each_reason_is_named() {
        let files = vec!["Cargo.lock".to_string()];
        assert_eq!(
            reasons(0, Some(0), Some(&files), None, true, &Default::default()),
            ["Cargo.lock changed since the base"]
        );
        assert_eq!(
            reasons(
                0,
                Some(STALE_COMMITS),
                None,
                Some("refs/remotes/origin/main"),
                true,
                &Default::default()
            ),
            [format!("{STALE_COMMITS} commits behind origin/main")]
        );
        assert_eq!(
            reasons(
                STALE_AGE_MS + 1,
                None,
                None,
                None,
                true,
                &Default::default()
            ),
            ["7 days old"]
        );
        assert_eq!(
            reasons(0, None, None, None, false, &Default::default()),
            ["this repository does not have the base commit"]
        );
    }
}
