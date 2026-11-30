//! Configuration layering and origin tracking by dotted path.

use std::collections::BTreeMap;

use toml::{Table, Value};

use super::schema::join;
use super::{Origin, SwitchedOff};

const STEP_SECTIONS: [&str; 2] = ["setup", "ensure"];

/// The merged table, the origins of its values, and the steps switched off.
pub type Finished = (Table, BTreeMap<String, Origin>, Vec<SwitchedOff>);

#[derive(Debug, Default)]
pub struct Merger {
    merged: Table,
    origins: BTreeMap<String, Origin>,
}

impl Merger {
    /// Lay `layer` over what is merged so far. A preset's `version` is its
    /// own business and is not carried over.
    pub fn apply(&mut self, layer: &Table, origin: &Origin) {
        for (key, value) in layer {
            if key == "version" && matches!(origin, Origin::Preset { .. }) {
                continue;
            }
            if STEP_SECTIONS.contains(&key.as_str()) {
                if let Value::Array(steps) = value {
                    self.steps(key, steps, origin);
                }
                continue;
            }
            merge_value(&mut self.merged, key, value, key, origin, &mut self.origins);
        }
    }

    fn steps(&mut self, section: &str, steps: &[Value], origin: &Origin) {
        let list = self
            .merged
            .entry(section.to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !list.is_array() {
            *list = Value::Array(Vec::new());
        }
        let Value::Array(list) = list else {
            return;
        };
        for step in steps {
            let Value::Table(step) = step else { continue };
            let Some(name) = step.get("name").and_then(Value::as_str) else {
                continue;
            };
            let index = list
                .iter()
                .position(|known| known.get("name").and_then(Value::as_str) == Some(name));
            let index = index.unwrap_or_else(|| {
                list.push(Value::Table(Table::new()));
                list.len() - 1
            });
            let Value::Table(target) = &mut list[index] else {
                continue;
            };
            for (key, value) in step {
                target.insert(key.clone(), value.clone());
                if key != "name" || !self.origins.contains_key(&step_path(section, name, key)) {
                    self.origins
                        .insert(step_path(section, name, key), origin.clone());
                }
            }
        }
    }

    /// The merged table without switched-off steps, the origins of what is
    /// left, and the steps that were switched off. A step left on must have
    /// a `run`.
    pub fn finish(mut self) -> Result<Finished, String> {
        let mut switched_off = Vec::new();
        for section in STEP_SECTIONS {
            let Some(Value::Array(list)) = self.merged.get_mut(section) else {
                continue;
            };
            let mut kept = Vec::new();
            for step in list.drain(..) {
                let Value::Table(mut step) = step else {
                    continue;
                };
                let name = step
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let enabled_path = step_path(section, &name, "enabled");
                let enabled = step.remove("enabled").and_then(|value| value.as_bool());
                let by = self.origins.remove(&enabled_path);
                if enabled == Some(false) {
                    let prefix = format!("{section}.{name}.");
                    self.origins.retain(|path, _| !path.starts_with(&prefix));
                    switched_off.push(SwitchedOff {
                        section: section.to_string(),
                        name,
                        by: by.unwrap_or(Origin::File),
                    });
                    continue;
                }
                if !step.contains_key("run") {
                    let from = self
                        .origins
                        .get(&step_path(section, &name, "name"))
                        .map(ToString::to_string)
                        .unwrap_or_default();
                    return Err(format!(
                        "{section} step {name:?} (from {from}) has no run; give it one or \
                         switch it off with enabled = false"
                    ));
                }
                kept.push(Value::Table(step));
            }
            *list = ordered_steps(section, kept)?;
        }
        Ok((self.merged, self.origins, switched_off))
    }
}

/// Stable topological sort of the enabled steps after layering.
fn ordered_steps(section: &str, steps: Vec<Value>) -> Result<Vec<Value>, String> {
    let mut dependencies = vec![Vec::new(); steps.len()];
    for (index, step) in steps.iter().enumerate() {
        for relation in ["before", "after"] {
            let Some(target) = step.get(relation) else {
                continue;
            };
            let other = steps
                .iter()
                .position(|s| s.get("name") == Some(target))
                .ok_or_else(|| {
                    format!(
                        "{section} step {} references missing {relation} target {target}",
                        step["name"]
                    )
                })?;
            let (first, second) = if relation == "before" {
                (index, other)
            } else {
                (other, index)
            };
            dependencies[second].push(first);
        }
    }
    let mut pending: Vec<_> = steps.into_iter().map(Some).collect();
    let mut sorted = Vec::with_capacity(pending.len());
    while sorted.len() < pending.len() {
        let next = pending
            .iter()
            .enumerate()
            .position(|(i, step)| {
                step.is_some() && dependencies[i].iter().all(|&j| pending[j].is_none())
            })
            .ok_or_else(|| format!("cycle in {section} step ordering"))?;
        sorted.push(pending[next].take().expect("selected a pending step"));
    }
    Ok(sorted)
}

fn merge_value(
    target: &mut Table,
    key: &str,
    value: &Value,
    path: &str,
    origin: &Origin,
    origins: &mut BTreeMap<String, Origin>,
) {
    match value {
        Value::Table(layer) => {
            let entry = target
                .entry(key.to_string())
                .or_insert_with(|| Value::Table(Table::new()));
            if !entry.is_table() {
                *entry = Value::Table(Table::new());
            }
            let Value::Table(inner) = entry else { return };
            for (child, value) in layer {
                merge_value(inner, child, value, &join(path, child), origin, origins);
            }
        }
        other => {
            let combined = target.get(key).and_then(|old| {
                if path.starts_with("run.env.") {
                    return extend(other.as_str()?, key, old.as_str()?).map(Value::String);
                }
                let previous = origins.get(path)?;
                if matches!(origin, Origin::Preset { .. }) && !matches!(previous, Origin::Default) {
                    return compose_preset(path, old, other, previous);
                }
                None
            });
            if let Some(value) = combined {
                let mut layers = vec![origin.clone()];
                match origins.get(path) {
                    Some(Origin::Several(earlier)) => layers.extend(earlier.iter().cloned()),
                    Some(earlier) => layers.push(earlier.clone()),
                    None => {}
                }
                target.insert(key.to_string(), value);
                origins.insert(path.to_string(), Origin::Several(layers));
                return;
            }
            target.insert(key.to_string(), other.clone());
            origins.insert(path.to_string(), origin.clone());
        }
    }
}

/// `new` with each reference to its own variable (`$NAME` or `${NAME}`)
/// replaced by `old`, or `None` when it has no such reference.
fn extend(new: &str, name: &str, old: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = new;
    let mut found = false;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let braced = format!("{{{name}}}");
        let plain_end = after
            .strip_prefix(name)
            .filter(|tail| !tail.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
        if let Some(tail) = after.strip_prefix(braced.as_str()) {
            out.push_str(old);
            rest = tail;
            found = true;
        } else if let Some(tail) = plain_end {
            out.push_str(old);
            rest = tail;
            found = true;
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    found.then_some(out)
}

/// Additive stack settings compose between presets. The project file can
/// still replace the complete result, including with an empty list.
fn compose_preset(path: &str, old: &Value, new: &Value, previous: &Origin) -> Option<Value> {
    match path {
        "base.warm" => {
            use crate::transport::ssh::shell_quote;
            let script = |line: &str| format!("bash -c {} || exit $?", shell_quote(line));
            let mut combined = match previous {
                Origin::Several(_) => old.as_str()?.to_string(),
                _ => script(old.as_str()?),
            };
            combined.push('\n');
            combined.push_str(&script(new.as_str()?));
            Some(Value::String(combined))
        }
        "base.stale_inputs" | "build.output_dirs" | "build.cache_dirs" => {
            let mut items = old.as_array()?.clone();
            for item in new.as_array()? {
                if !items.contains(item) {
                    items.push(item.clone());
                }
            }
            Some(Value::Array(items))
        }
        _ => None,
    }
}

/// The origin path of one key of a step: `ensure.<name>.<key>`.
pub fn step_path(section: &str, name: &str, key: &str) -> String {
    format!("{section}.{name}.{key}")
}
