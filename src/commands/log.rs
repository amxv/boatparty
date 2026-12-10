//! `boatparty log`: recent runs from `runs.jsonl`, newest last, and how
//! the runs of the last week started their sandboxes.

use serde_json::{Value, json};

use crate::Context;
use crate::cli::LogArgs;
use crate::error::AppError;
use crate::runs;
use crate::system;

/// The window of the start summary.
const SUMMARY_DAYS: u64 = 7;

pub fn run(ctx: &Context, args: &LogArgs) -> Result<u8, AppError> {
    let all = runs::read(&ctx.paths, usize::MAX)?;
    let records = &all[all.len().saturating_sub(args.limit)..];
    let summary = Starts::of(&all, system::now_ms());
    if ctx.out.is_json() {
        ctx.out
            .document(&json!({ "ok": true, "runs": records, "starts": summary.json() }));
        return Ok(0);
    }
    if records.is_empty() {
        ctx.out.text(format_args!(
            "no runs recorded yet in {}",
            ctx.paths.runs_file().display()
        ));
        return Ok(0);
    }
    for record in records {
        ctx.out.text(line(record));
    }
    if let Some(text) = summary.text() {
        ctx.out.text(text);
    }
    Ok(0)
}

/// One run as a line: when, outcome, time, member, command.
fn line(record: &Value) -> String {
    let text = |key: &str| record[key].as_str().unwrap_or("-").to_string();
    let outcome = match (&record["exit_code"], &record["error"]) {
        (Value::Number(code), _) if record["cancelled"] == json!(true) => {
            format!("cancelled ({code})")
        }
        (Value::Number(code), _) => format!("exit {code}"),
        (_, Value::String(error)) => format!("failed: {error}"),
        _ => "cancelled".to_string(),
    };
    let seconds = record["seconds"]
        .as_f64()
        .map_or("-".to_string(), |s| format!("{s:.1}s"));
    let prep = record["prep_seconds"]
        .as_f64()
        .map(|s| format!(" (prep {s:.1}s)"))
        .unwrap_or_default();
    let start = if record["reclaimed"] == json!(true) {
        " [kept machine]"
    } else if record["resumed"] == json!(true) {
        " [new machine]"
    } else {
        ""
    };
    format!(
        "{}  {:<14} {seconds}{prep}{start}  {} {}  {}",
        text("at"),
        outcome,
        text("project"),
        text("member"),
        text("command")
    )
}

/// The starts runs made in the last [`SUMMARY_DAYS`]: resumes onto the
/// machine boat kept after the stop, resumes onto a new machine, and
/// creates, each with the prep times of its runs (start to command).
#[derive(Debug, Default, PartialEq)]
struct Starts {
    kept: Vec<f64>,
    new: Vec<f64>,
    created: Vec<f64>,
}

impl Starts {
    fn of(records: &[Value], now_ms: u64) -> Self {
        let since = now_ms.saturating_sub(SUMMARY_DAYS * 86_400_000);
        let mut starts = Self::default();
        for record in records {
            let recent = record["at"]
                .as_str()
                .and_then(runs::parse_rfc3339)
                .is_some_and(|at| at >= since);
            // Records from before `resumed` was recorded are left out.
            if !recent || record["started_member"] != json!(true) || !record["resumed"].is_boolean()
            {
                continue;
            }
            let group = if record["reclaimed"] == json!(true) {
                &mut starts.kept
            } else if record["resumed"] == json!(true) {
                &mut starts.new
            } else {
                &mut starts.created
            };
            group.push(record["prep_seconds"].as_f64().unwrap_or(f64::NAN));
        }
        starts
    }

    fn json(&self) -> Value {
        let group =
            |prep: &[f64]| json!({"count": prep.len(), "median_prep_seconds": median(prep)});
        json!({
            "days": SUMMARY_DAYS,
            "kept_machine": group(&self.kept),
            "new_machine": group(&self.new),
            "created": group(&self.created),
        })
    }

    fn text(&self) -> Option<String> {
        if self.kept.is_empty() && self.new.is_empty() && self.created.is_empty() {
            return None;
        }
        let group = |count: usize, what: &str, prep: &[f64]| {
            let median = median(prep)
                .map(|m| format!(" (median prep {m:.1}s)"))
                .unwrap_or_default();
            format!("{count} {what}{median}")
        };
        Some(format!(
            "starts in the last {SUMMARY_DAYS} days: {}, {}, {}",
            group(self.kept.len(), "on the kept machine", &self.kept),
            group(self.new.len(), "on a new machine", &self.new),
            group(self.created.len(), "created", &self.created),
        ))
    }
}

/// The median of the known values; `None` when there are none.
fn median(values: &[f64]) -> Option<f64> {
    let mut known: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if known.is_empty() {
        return None;
    }
    known.sort_by(f64::total_cmp);
    let mid = known.len() / 2;
    let value = if known.len().is_multiple_of(2) {
        (known[mid - 1] + known[mid]) / 2.0
    } else {
        known[mid]
    };
    Some((value * 1000.0).round() / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_reads_as_one_line() {
        let record = json!({
            "at": "2026-11-15T10:00:00Z", "exit_code": 7, "seconds": 1.31,
            "prep_seconds": 0.4, "project": "app", "member": "bp-app-1",
            "command": "cargo test"
        });
        assert_eq!(
            line(&record),
            "2026-11-15T10:00:00Z  exit 7         1.3s (prep 0.4s)  app bp-app-1  cargo test"
        );
        let failed = json!({"at": "x", "exit_code": null, "error": "connection", "seconds": 2.0});
        assert!(line(&failed).contains("failed: connection"));
        let kept = json!({"at": "x", "exit_code": 0, "seconds": 2.0, "prep_seconds": 1.5,
                          "resumed": true, "reclaimed": true});
        assert!(
            line(&kept).contains("(prep 1.5s) [kept machine]"),
            "{}",
            line(&kept)
        );
    }

    #[test]
    fn starts_of_the_last_week_are_split_by_machine() {
        let now = runs::parse_rfc3339("2026-12-11T12:00:00Z").unwrap();
        let run = |at: &str, started: bool, resumed: Option<bool>, reclaimed: bool, prep: f64| {
            let mut record = json!({"at": at, "started_member": started, "reclaimed": reclaimed,
                                    "prep_seconds": prep});
            if let Some(resumed) = resumed {
                record["resumed"] = json!(resumed);
            }
            record
        };
        let records = [
            run("2026-12-10T09:00:00Z", true, Some(true), true, 11.0),
            run("2026-12-10T10:00:00Z", true, Some(true), true, 13.0),
            run("2026-12-09T10:00:00Z", true, Some(true), false, 177.0),
            run("2026-12-09T11:00:00Z", true, Some(false), false, 219.0),
            // Warm, too old, or from before the field existed: not counted.
            run("2026-12-11T11:00:00Z", false, Some(false), false, 0.4),
            run("2026-12-01T10:00:00Z", true, Some(true), true, 9.0),
            run("2026-12-10T08:00:00Z", true, None, false, 50.0),
        ];
        let starts = Starts::of(&records, now);
        assert_eq!(
            starts.json(),
            json!({"days": 7,
                   "kept_machine": {"count": 2, "median_prep_seconds": 12.0},
                   "new_machine": {"count": 1, "median_prep_seconds": 177.0},
                   "created": {"count": 1, "median_prep_seconds": 219.0}})
        );
        assert_eq!(
            starts.text().unwrap(),
            "starts in the last 7 days: 2 on the kept machine (median prep 12.0s), \
             1 on a new machine (median prep 177.0s), 1 created (median prep 219.0s)"
        );
        assert_eq!(Starts::of(&records[4..], now).text(), None);
        assert_eq!(median(&[f64::NAN]), None);
    }
}
