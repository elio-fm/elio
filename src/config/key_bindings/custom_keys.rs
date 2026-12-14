//! Keys for `[custom] actions`.
//!
//! Custom actions are resolved after the built-in actions. A key that is
//! already used by a built-in action (or by an earlier custom action) is
//! dropped with a warning, so the built-in has to be unbound first to reuse
//! its key.

use super::action_bindings::{Action, KeyBindings, KeyList};
use super::binding_parsing::{KeyConfigOverride, parse_key_override};
use crossterm::event::KeyEvent;

/// Parses the `keys` value of one custom action and drops keys that are
/// already taken. Returns `None` (after a warning) when no usable key is left.
pub(in crate::config) fn resolve_custom_action_keys(
    field_name: &str,
    value: &toml::Value,
    builtins: &KeyBindings,
    earlier: &[KeyList],
) -> Option<KeyList> {
    let keys: KeyConfigOverride = match value.clone().try_into() {
        Ok(keys) => keys,
        Err(_) => {
            eprintln!("elio: {field_name}: keys must be a key or a list of keys; skipping action");
            return None;
        }
    };
    let keys = parse_key_override(field_name, &keys, &KeyList(Vec::new()))?;

    let mut free = Vec::new();
    for key in keys.keys() {
        if let Some((_, action)) = builtins
            .bindings()
            .into_iter()
            .find(|(list, _)| list.contains(key))
        {
            eprintln!(
                "elio: {field_name}: '{key}' is already bound to {action:?}; unbind it first; ignoring this key"
            );
        } else if earlier.iter().any(|list| list.contains(key)) {
            eprintln!(
                "elio: {field_name}: '{key}' is already used by an earlier custom action; ignoring this key"
            );
        } else {
            free.push(key);
        }
    }
    if free.is_empty() {
        eprintln!("elio: {field_name}: no usable key left; skipping action");
        return None;
    }
    Some(KeyList(free))
}

impl KeyBindings {
    pub(super) fn custom_action_for_key(
        &self,
        key: KeyEvent,
        legacy_shifted: bool,
    ) -> Option<Action> {
        self.custom
            .iter()
            .position(|keys| {
                if legacy_shifted {
                    keys.matches_legacy_shifted_event(key)
                } else {
                    keys.matches_event(key)
                }
            })
            .and_then(|index| u16::try_from(index).ok())
            .map(Action::Custom)
    }
}
