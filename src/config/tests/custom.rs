use super::super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn alt(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
}

fn parse(config: &str) -> Config {
    Config::from_str(config).expect("config should parse")
}

#[test]
fn config_defaults_custom_actions_to_empty() {
    let config = Config::default_config();
    assert!(config.custom.actions.is_empty());
    assert!(config.keys.custom.is_empty());
}

#[test]
fn custom_actions_parse_fields_and_bind_keys() {
    let config = parse(
        r#"
[custom]
actions = [
  { name = "Play", keys = "alt+v", run = "mpv {targets}", mode = "detached", type = ["video", "audio"] },
  { keys = ["alt+u", "F9"], run = "~/bin/dedupe.sh {targets}", clear_selection = true, ext = ".png" },
  { name = "Edit", keys = "alt+e", run = "vim {focused}", mode = "terminal" },
]
"#,
    );
    let actions = &config.custom.actions;
    assert_eq!(actions.len(), 3);

    assert_eq!(actions[0].label, "Play");
    assert_eq!(actions[0].mode, CustomActionMode::Detached);
    assert_eq!(
        actions[0].types,
        vec![OpenTargetType::Video, OpenTargetType::Audio]
    );
    assert!(!actions[0].clear_selection);

    // Without a name the program's file name is shown.
    assert_eq!(actions[1].label, "dedupe.sh");
    assert_eq!(actions[1].mode, CustomActionMode::Background);
    assert!(actions[1].clear_selection);
    assert_eq!(actions[1].exts, vec!["png"]);
    assert_eq!(actions[1].run, "~/bin/dedupe.sh {targets}");

    assert_eq!(actions[2].mode, CustomActionMode::Terminal);

    let keys = &config.keys;
    assert_eq!(keys.action_for_key(alt('v')), Some(Action::Custom(0)));
    assert_eq!(keys.action_for_key(alt('u')), Some(Action::Custom(1)));
    assert_eq!(
        keys.action_for_key(KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE)),
        Some(Action::Custom(1))
    );
    assert_eq!(keys.action_for_key(alt('e')), Some(Action::Custom(2)));
}

#[test]
fn builtin_keys_win_over_custom_actions() {
    let config = parse(
        r#"
[custom]
actions = [
  { keys = ["y", "alt+v"], run = "mpv {targets}" },
  { keys = "o", run = "only-conflicts" },
  { keys = ["alt+d", "alt+w"], run = "partly-free" },
  { keys = "alt+v", run = "taken-by-an-earlier-action" },
]
"#,
    );
    assert_eq!(config.custom.actions.len(), 2);
    assert_eq!(config.keys.action_for('y'), Some(Action::Yank));
    // alt+d stays with the duplicate finder; the action keeps alt+w only.
    assert_eq!(
        config.keys.action_for_key(alt('d')),
        Some(Action::FindDuplicates)
    );
    assert_eq!(
        config.keys.action_for_key(alt('w')),
        Some(Action::Custom(1))
    );
    assert_eq!(config.keys.action_for('o'), Some(Action::Open));
    assert_eq!(
        config.keys.action_for_key(alt('v')),
        Some(Action::Custom(0))
    );
}

#[test]
fn unbound_builtin_key_can_be_reused() {
    let config = parse(
        r#"
[keys]
yank = []

[custom]
actions = [{ keys = "y", run = "my-yank {targets}" }]
"#,
    );
    assert_eq!(config.keys.action_for('y'), Some(Action::Custom(0)));
}

#[test]
fn actions_for_another_platform_are_dropped_and_free_their_keys() {
    let other = if cfg!(windows) { "linux" } else { "windows" };
    let config = parse(&format!(
        r#"
[custom]
actions = [
  {{ keys = "alt+t", run = "elsewhere", platform = "{other}" }},
  {{ keys = "alt+t", run = "here" }},
]
"#
    ));
    assert_eq!(config.custom.actions.len(), 1);
    assert_eq!(config.custom.actions[0].run, "here");
    assert_eq!(
        config.keys.action_for_key(alt('t')),
        Some(Action::Custom(0))
    );
}

#[test]
fn invalid_actions_are_skipped_and_indices_stay_aligned() {
    let config = parse(
        r#"
[custom]
actions = [
  { keys = "alt+a", run = "x", mode = "sometimes" },
  { keys = "alt+b", run = "   " },
  { keys = "alt+c", run = "x", command = "typo" },
  { run = "no-keys" },
  { name = "", keys = "alt+d", run = "x" },
  "not a table",
  { keys = "alt+g", run = "good" },
]
"#,
    );
    assert_eq!(config.custom.actions.len(), 1);
    assert_eq!(config.custom.actions[0].run, "good");
    assert_eq!(config.keys.custom.len(), 1);
    assert_eq!(
        config.keys.action_for_key(alt('g')),
        Some(Action::Custom(0))
    );
    assert_eq!(config.keys.action_for_key(alt('a')), None);
}

#[test]
fn workdir_accepts_a_path_or_a_command_with_fallback() {
    // `~` is absolute on every platform once expanded; `/tmp` is not on Windows.
    let config = parse(
        r#"
[custom]
actions = [
  { keys = "alt+a", run = "make", workdir = { path = "~" } },
  { keys = "alt+b", run = "make", workdir = { command = "git rev-parse --show-toplevel", fallback = { path = "~" } } },
  { keys = "alt+c", run = "make", workdir = { path = "~", command = "both" } },
  { keys = "alt+e", run = "make", workdir = { path = "relative/dir" } },
]
"#,
    );
    let actions = &config.custom.actions;
    assert_eq!(actions.len(), 2, "invalid workdirs skip their action");

    let first = actions[0].workdir.as_ref().expect("path workdir");
    assert!(matches!(&first.destination, TabDestination::Path(path) if path.is_absolute()));
    assert_eq!(first.fallback, None);

    let second = actions[1].workdir.as_ref().expect("command workdir");
    assert_eq!(
        second.destination,
        TabDestination::Command("git rev-parse --show-toplevel".into())
    );
    assert!(matches!(&second.fallback, Some(TabDestination::Path(path)) if path.is_absolute()));
}

#[test]
fn keys_run_from_the_earlier_draft_is_not_recognized() {
    let config = parse(
        r#"
[keys]
run = [{ key = "alt+v", command = "mpv {path}" }]
"#,
    );
    assert!(config.custom.actions.is_empty());
    assert_eq!(config.keys.action_for_key(alt('v')), None);
}

#[test]
fn chips_and_completion_parse_with_optional_colors() {
    let config = parse(
        r##"
[custom]
actions = [
  { keys = "alt+a", run = "convert.sh {targets}", chip = { text = "Converting", color = "#cba6f7", text_color = "#1E1E2E" }, completion = "Conversion finished" },
  { keys = "alt+b", run = "x", chip = { text = "Working" } },
  { keys = "alt+c", run = "x", chip = { text = "Bad color", color = "purple" } },
  { keys = "alt+e", run = "x", completion = "Done" },
]
"##,
    );
    let actions = &config.custom.actions;
    assert_eq!(actions.len(), 4);

    let chip = actions[0].chip.as_ref().expect("chip");
    assert_eq!(chip.text, "Converting");
    assert_eq!(
        chip.color,
        Some(ChipColor {
            red: 0xcb,
            green: 0xa6,
            blue: 0xf7
        })
    );
    assert_eq!(
        chip.text_color,
        Some(ChipColor {
            red: 0x1e,
            green: 0x1e,
            blue: 0x2e
        })
    );
    assert_eq!(
        actions[0].completion.as_deref(),
        Some("Conversion finished")
    );

    let plain = actions[1].chip.as_ref().expect("chip without colors");
    assert_eq!((plain.color, plain.text_color), (None, None));

    // An invalid color falls back to the default instead of dropping the action.
    assert_eq!(actions[2].chip.as_ref().expect("chip").color, None);

    assert!(actions[3].chip.is_none());
    assert_eq!(actions[3].completion.as_deref(), Some("Done"));
}

#[test]
fn chips_only_apply_to_tracked_modes() {
    let config = parse(
        r#"
[custom]
actions = [
  { keys = "alt+a", run = "x", mode = "terminal", chip = { text = "Hidden" }, completion = "Back" },
  { keys = "alt+b", run = "x", mode = "detached", chip = { text = "Untracked" }, completion = "Never" },
]
"#,
    );
    let actions = &config.custom.actions;
    assert_eq!(
        actions.len(),
        2,
        "unsupported options are ignored, not fatal"
    );
    assert!(actions[0].chip.is_none());
    assert_eq!(actions[0].completion.as_deref(), Some("Back"));
    assert!(actions[1].chip.is_none());
    assert!(actions[1].completion.is_none());
}

#[test]
fn malformed_chips_and_completions_skip_the_action() {
    let config = parse(
        r##"
[custom]
actions = [
  { keys = "alt+a", run = "x", chip = { color = "#000000" } },
  { keys = "alt+b", run = "x", chip = "Converting" },
  { keys = "alt+c", run = "x", chip = { text = "x", colour = "#000000" } },
  { keys = "alt+e", run = "x", completion = 3 },
  { keys = "alt+g", run = "good" },
]
"##,
    );
    assert_eq!(config.custom.actions.len(), 1);
    assert_eq!(config.custom.actions[0].run, "good");
}

#[test]
fn chip_colors_pick_readable_text() {
    let light = ChipColor {
        red: 0xcb,
        green: 0xa6,
        blue: 0xf7,
    };
    let dark = ChipColor {
        red: 0x1e,
        green: 0x1e,
        blue: 0x2e,
    };
    assert!(light.prefers_dark_text());
    assert!(!dark.prefers_dark_text());
}
