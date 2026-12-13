//! `[keys] run = [...]` binds keys to external programs or scripts.
//!
//! ```toml
//! [keys]
//! run = [
//!   { key = "alt+v", command = "mpv {path}", detach = true },
//!   { key = "alt+d", command = "~/bin/dedupe.sh {path}", clear_selection = true },
//! ]
//! ```
//!
//! Entries are resolved after the built-in actions. A key that is already used
//! by a built-in action (or by an earlier `run` entry) is dropped with a
//! warning, so the built-in has to be unbound first to reuse its key.

use super::action_bindings::{Action, KeyBindings, KeyList};
use super::binding_parsing::{KeyConfigOverride, parse_key_override};
use crossterm::event::KeyEvent;
use serde::Deserialize;

/// One resolved `[keys] run` entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RunBinding {
    pub(crate) keys: KeyList,
    pub(crate) command: String,
    pub(crate) detach: bool,
    pub(crate) clear_selection: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunBindingOverride {
    key: KeyConfigOverride,
    command: String,
    #[serde(default)]
    detach: bool,
    #[serde(default)]
    clear_selection: bool,
}

/// Parses the raw `run` value. Invalid entries are skipped with a warning
/// instead of failing the whole config.
pub(super) fn resolve_run_bindings(
    value: Option<toml::Value>,
    builtins: &KeyBindings,
) -> Vec<RunBinding> {
    let Some(value) = value else {
        return Vec::new();
    };
    let toml::Value::Array(entries) = value else {
        eprintln!(
            "elio: keys.run: expected a list of {{ key, command, detach, clear_selection }} tables; ignoring"
        );
        return Vec::new();
    };

    let mut resolved: Vec<RunBinding> = Vec::new();
    for (index, entry) in entries.into_iter().enumerate() {
        let name = format!("run[{index}]");
        let entry: RunBindingOverride = match entry.try_into() {
            Ok(entry) => entry,
            Err(error) => {
                eprintln!("elio: keys.{name}: {}; ignoring", error.message().trim());
                continue;
            }
        };
        if crate::opening::tokenize_command(&entry.command).is_empty() {
            eprintln!("elio: keys.{name}: command is empty; ignoring");
            continue;
        }
        let Some(keys) = parse_key_override(&name, &entry.key, &KeyList(Vec::new())) else {
            continue;
        };

        let mut free = Vec::new();
        for key in keys.keys() {
            if let Some((_, action)) = builtins
                .bindings()
                .into_iter()
                .find(|(list, _)| list.contains(key))
            {
                eprintln!(
                    "elio: keys.{name}: '{key}' is already bound to {action:?}; unbind it first; ignoring this key"
                );
            } else if resolved.iter().any(|earlier| earlier.keys.contains(key)) {
                eprintln!(
                    "elio: keys.{name}: '{key}' is already used by an earlier run entry; ignoring this key"
                );
            } else {
                free.push(key);
            }
        }
        if free.is_empty() {
            continue;
        }

        resolved.push(RunBinding {
            keys: KeyList(free),
            command: entry.command,
            detach: entry.detach,
            clear_selection: entry.clear_selection,
        });
    }
    resolved
}

impl KeyBindings {
    pub(super) fn run_action_for_key(&self, key: KeyEvent, legacy_shifted: bool) -> Option<Action> {
        self.run
            .iter()
            .position(|binding| {
                if legacy_shifted {
                    binding.keys.matches_legacy_shifted_event(key)
                } else {
                    binding.keys.matches_event(key)
                }
            })
            .and_then(|index| u16::try_from(index).ok())
            .map(Action::Run)
    }
}

#[cfg(test)]
#[path = "tests/run_bindings.rs"]
mod tests;
