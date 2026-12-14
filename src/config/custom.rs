//! `[custom] actions`: named external commands bound to keys.
//!
//! ```toml
//! [custom]
//! actions = [
//!   { name = "Open terminal here", keys = "alt+t", run = "foot -D {cwd}", mode = "detached" },
//!   { name = "Play", keys = "alt+v", run = "mpv {targets}", mode = "detached", type = ["video", "audio"] },
//!   { keys = "alt+d", run = "~/bin/dedupe.sh {targets}", clear_selection = true },
//! ]
//! ```
//!
//! Invalid entries are skipped with a warning instead of failing the whole
//! config. Actions for another `platform` are dropped silently, so their keys
//! stay free.

use super::key_bindings::{KeyBindings, KeyList, resolve_custom_action_keys};
use super::open::{
    OpenPlatform, OpenTargetType, parse_bool, parse_ext_list, parse_platform_list, parse_type_list,
};
use super::tabs::NewTabDestination;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CustomConfig {
    pub(crate) actions: Vec<CustomAction>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CustomAction {
    /// The configured name, or the program's file name when none is given.
    pub(crate) label: String,
    pub(crate) keys: KeyList,
    pub(crate) run: String,
    pub(crate) mode: CustomActionMode,
    pub(crate) clear_selection: bool,
    /// Where the command runs; `None` means the folder being browsed.
    pub(crate) workdir: Option<NewTabDestination>,
    pub(crate) types: Vec<OpenTargetType>,
    pub(crate) exts: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum CustomActionMode {
    /// elio suspends and the command runs interactively in the terminal.
    Terminal,
    /// The command runs without terminal I/O while elio stays usable; it is
    /// tracked in the status bar and the folder is reloaded when it exits.
    #[default]
    Background,
    /// Fire-and-forget, for GUI programs and new terminal windows.
    Detached,
}

#[derive(Deserialize, Default)]
pub(super) struct CustomConfigOverride {
    actions: Option<Vec<toml::Value>>,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

impl CustomConfig {
    /// Resolves `[custom]` after `[keys]`, so keys taken by built-in actions
    /// can be skipped.
    pub(super) fn from_override(overrides: CustomConfigOverride, keys: &KeyBindings) -> Self {
        for key in overrides.unknown.keys() {
            eprintln!("elio: custom.{key}: unknown custom config key; ignoring");
        }

        let platform = OpenPlatform::current();
        let mut actions: Vec<CustomAction> = Vec::new();
        for (index, value) in overrides.actions.unwrap_or_default().iter().enumerate() {
            let field_name = format!("custom.actions[{index}]");
            let earlier: Vec<KeyList> = actions.iter().map(|action| action.keys.clone()).collect();
            if let Some(action) =
                CustomAction::from_toml_value(value, &field_name, platform, keys, &earlier)
            {
                actions.push(action);
            }
        }
        Self { actions }
    }
}

impl CustomAction {
    fn from_toml_value(
        value: &toml::Value,
        field_name: &str,
        platform: OpenPlatform,
        builtins: &KeyBindings,
        earlier: &[KeyList],
    ) -> Option<Self> {
        const FIELDS: &[&str] = &[
            "name",
            "keys",
            "run",
            "mode",
            "clear_selection",
            "workdir",
            "type",
            "ext",
            "platform",
        ];

        let toml::Value::Table(table) = value else {
            eprintln!("elio: {field_name}: expected a custom action object; skipping action");
            return None;
        };
        for key in table.keys() {
            if !FIELDS.contains(&key.as_str()) {
                eprintln!(
                    "elio: {field_name}: unknown field {key:?}; expected name, keys, run, mode, clear_selection, workdir, type, ext, platform; skipping action"
                );
                return None;
            }
        }

        let platforms = parse_platform_list(table.get("platform"), field_name)?;
        if !platforms.is_empty() && !platforms.contains(&platform) {
            return None;
        }

        let run = table
            .get("run")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|run| !crate::opening::tokenize_command(run).is_empty());
        let Some(run) = run else {
            eprintln!(
                "elio: {field_name}: custom actions require a non-empty string run command; skipping action"
            );
            return None;
        };

        let name = match table.get("name") {
            None => None,
            Some(toml::Value::String(name)) if !name.trim().is_empty() => {
                Some(name.trim().to_string())
            }
            Some(_) => {
                eprintln!("elio: {field_name}: name must be a non-empty string; skipping action");
                return None;
            }
        };

        let mode = match table.get("mode") {
            None => CustomActionMode::default(),
            Some(value) => match value.as_str().and_then(CustomActionMode::parse) {
                Some(mode) => mode,
                None => {
                    eprintln!(
                        "elio: {field_name}: mode must be \"terminal\", \"background\" or \"detached\"; skipping action"
                    );
                    return None;
                }
            },
        };

        let workdir = match table.get("workdir") {
            None => None,
            Some(value) => Some(NewTabDestination::from_toml_value(
                value,
                &format!("{field_name}.workdir"),
            )?),
        };

        let clear_selection =
            parse_bool(table.get("clear_selection"), field_name, "clear_selection")?;
        let types = parse_type_list(table.get("type"), field_name)?;
        let exts = parse_ext_list(table.get("ext"), field_name)?;

        let Some(keys_value) = table.get("keys") else {
            eprintln!("elio: {field_name}: custom actions require keys; skipping action");
            return None;
        };
        let keys = resolve_custom_action_keys(
            &format!("{field_name}.keys"),
            keys_value,
            builtins,
            earlier,
        )?;

        Some(Self {
            label: name.unwrap_or_else(|| program_label(run)),
            keys,
            run: run.to_string(),
            mode,
            clear_selection,
            workdir,
            types,
            exts,
        })
    }
}

impl CustomActionMode {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "terminal" => Some(Self::Terminal),
            "background" => Some(Self::Background),
            "detached" => Some(Self::Detached),
            _ => None,
        }
    }
}

/// The file name of the command's program, used when an action has no name.
fn program_label(run: &str) -> String {
    let program = crate::opening::tokenize_command(run)
        .into_iter()
        .next()
        .unwrap_or_default();
    Path::new(&program)
        .file_name()
        .map_or(program.clone(), |name| name.to_string_lossy().into_owned())
}
