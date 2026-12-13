use super::super::{Action, KeyBindings};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn alt(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
}

#[test]
fn run_entries_bind_keys_to_run_actions() {
    let bindings = KeyBindings::from_toml_str(
        r#"
[keys]
run = [
  { key = "alt+v", command = "mpv {path}", detach = true },
  { key = ["alt+i", "F9"], command = "~/bin/x.sh {path1}" },
]
"#,
    );
    assert_eq!(bindings.run.len(), 2);
    assert!(bindings.run[0].detach);
    assert!(!bindings.run[1].detach);
    assert_eq!(bindings.run[1].command, "~/bin/x.sh {path1}");
    assert_eq!(bindings.action_for_key(alt('v')), Some(Action::Run(0)));
    assert_eq!(bindings.action_for_key(alt('i')), Some(Action::Run(1)));
    assert_eq!(
        bindings.action_for_key(KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE)),
        Some(Action::Run(1))
    );
}

#[test]
fn builtin_keys_win_over_run_entries() {
    let bindings = KeyBindings::from_toml_str(
        r#"
[keys]
run = [
  { key = ["y", "alt+v"], command = "mpv {path}" },
  { key = "o", command = "only-conflicts" },
]
"#,
    );
    assert_eq!(bindings.run.len(), 1);
    assert_eq!(bindings.action_for('y'), Some(Action::Yank));
    assert_eq!(bindings.action_for('o'), Some(Action::Open));
    assert_eq!(bindings.action_for_key(alt('v')), Some(Action::Run(0)));
}

#[test]
fn unbound_builtin_key_can_be_reused() {
    let bindings = KeyBindings::from_toml_str(
        r#"
[keys]
yank = []
run = [{ key = "y", command = "my-yank {path}" }]
"#,
    );
    assert_eq!(bindings.action_for('y'), Some(Action::Run(0)));
}

#[test]
fn invalid_run_entries_are_skipped_without_breaking_the_config() {
    let bindings = KeyBindings::from_toml_str(
        r#"
[keys]
quit = "X"
run = [
  { key = "alt+a", command = "" },
  { key = "alt+b" },
  { key = "alt+c", command = "x", typo = true },
  { key = "alt+w", command = "first" },
  { key = "alt+w", command = "duplicate" },
  { key = "alt+e", command = "ok" },
]
"#,
    );
    assert_eq!(bindings.action_for('X'), Some(Action::Quit));
    let commands: Vec<_> = bindings.run.iter().map(|b| b.command.as_str()).collect();
    assert_eq!(commands, ["first", "ok"]);
    assert_eq!(bindings.action_for_key(alt('e')), Some(Action::Run(1)));
}

#[test]
fn default_alt_d_stays_find_duplicates() {
    let bindings =
        KeyBindings::from_toml_str("[keys]\nrun = [{ key = \"alt+d\", command = \"x\" }]\n");
    assert!(bindings.run.is_empty());
    assert_eq!(
        bindings.action_for_key(alt('d')),
        Some(Action::FindDuplicates)
    );
}

#[test]
fn non_list_run_value_is_ignored() {
    let bindings = KeyBindings::from_toml_str("[keys]\nrun = \"mpv\"\n");
    assert!(bindings.run.is_empty());
}

#[test]
fn clear_selection_defaults_to_false() {
    let bindings = KeyBindings::from_toml_str(
        r#"
[keys]
run = [
  { key = "alt+v", command = "mpv {path}" },
  { key = "ctrl+d", command = "dup.sh {path}", detach = true, clear_selection = true },
]
"#,
    );
    assert!(!bindings.run[0].clear_selection);
    assert!(bindings.run[1].clear_selection);
    assert!(bindings.run[1].detach);
}
