use super::super::super::*;

#[test]
fn prompt_shortcuts_can_be_rebound_or_disabled_independently_of_browser_keys() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let keys = KeyBindings::from_toml_str(
        r#"
[keys]
text_cursor_end = ["ctrl+a", "ctrl+g"]
text_cursor_start = ["end", "alt+a"]
text_cursor_left = []
fuzzy_next_result = "ctrl+u"
fuzzy_previous_result = []
"#,
    );
    let ctrl = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
    let alt_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);
    assert_eq!(keys.action_for_key(ctrl('a')), Some(Action::SelectAll));
    assert_eq!(keys.action_for_key(ctrl('f')), Some(Action::SearchFiles));
    assert_eq!(
        keys.action_for_key(KeyCode::End.into()),
        Some(Action::JumpLast)
    );
    assert_eq!(
        keys.action_for_key(KeyCode::Left.into()),
        Some(Action::NavLeft)
    );
    assert_eq!(keys.action_for_key(KeyCode::Up.into()), Some(Action::NavUp));

    use KeyContext::{FuzzyFinder, TextInput};
    for (input, context, expected) in [
        (ctrl('a'), TextInput, Some(KeyCode::End.into())),
        (ctrl('g'), FuzzyFinder, Some(KeyCode::End.into())),
        (alt_a, TextInput, Some(KeyCode::Home.into())),
        (KeyCode::End.into(), TextInput, Some(KeyCode::Home.into())),
        (KeyCode::Home.into(), TextInput, None),
        (KeyCode::Left.into(), TextInput, None),
        (
            KeyCode::Right.into(),
            TextInput,
            Some(KeyCode::Right.into()),
        ),
        (
            KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL),
            TextInput,
            Some(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL)),
        ),
        (ctrl('u'), FuzzyFinder, Some(KeyCode::Down.into())),
        (ctrl('u'), TextInput, Some(ctrl('u'))),
        (ctrl('n'), FuzzyFinder, Some(ctrl('n'))),
        (ctrl('p'), FuzzyFinder, Some(ctrl('p'))),
        (KeyCode::Up.into(), FuzzyFinder, None),
        (KeyCode::Down.into(), FuzzyFinder, None),
        (KeyCode::Up.into(), TextInput, Some(KeyCode::Up.into())),
    ] {
        assert_eq!(
            keys.prompt_key(input, context),
            expected,
            "{input:?} in {context:?}"
        );
    }
}

#[test]
fn prompt_shortcuts_reject_text_characters_and_conflicts_in_the_fuzzy_finder() {
    let keys = KeyBindings::from_toml_str(
        r#"
[keys]
text_cursor_start = "q"
fuzzy_next_result = "ctrl+e"
"#,
    );
    assert_eq!(
        keys.text_cursor_start,
        KeyBindings::default().text_cursor_start
    );
    assert_eq!(
        keys.fuzzy_next_result,
        KeyBindings::default().fuzzy_next_result
    );
}

#[test]
fn prompt_shortcuts_keep_printable_keys_available_for_typing() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let defaults = KeyBindings::default();
    for (spelling, character) in [
        ("a", 'a'),
        ("A", 'A'),
        ("1", '1'),
        ("space", ' '),
        (" ", ' '),
        ("界", '界'),
        ("shift+É", 'É'),
    ] {
        let keys = KeyBindings::from_toml_str(&format!(
            "[keys]\ntext_cursor_start = [\"home\", \"{spelling}\"]\nfuzzy_next_result = \"{spelling}\""
        ));
        assert_eq!(keys.text_cursor_start, defaults.text_cursor_start);
        assert_eq!(keys.fuzzy_next_result, defaults.fuzzy_next_result);
        let key = KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        assert_eq!(keys.prompt_key(key, KeyContext::FuzzyFinder), Some(key));
        assert_eq!(keys.prompt_key(key, KeyContext::TextInput), Some(key));
    }
}

#[test]
fn prompt_shortcuts_can_share_function_keys_and_modified_digits_with_the_browser() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let keys = KeyBindings::from_toml_str(
        r#"
[keys]
text_cursor_start = ["f2", "ctrl+1"]
text_cursor_end = "shift+tab"
"#,
    );
    for (key, browser_action) in [
        (KeyCode::F(2).into(), Action::Rename),
        (
            KeyEvent::new(KeyCode::Char('1'), KeyModifiers::CONTROL),
            Action::SwitchTab(0),
        ),
    ] {
        assert_eq!(keys.action_for_key(key), Some(browser_action));
        assert_eq!(
            keys.prompt_key(key, KeyContext::TextInput),
            Some(KeyCode::Home.into())
        );
        assert_eq!(
            keys.prompt_key(key, KeyContext::FuzzyFinder),
            Some(KeyCode::Home.into())
        );
    }
    assert_eq!(
        keys.prompt_key(KeyCode::BackTab.into(), KeyContext::TextInput),
        Some(KeyCode::End.into())
    );
}

#[test]
fn prompt_shortcuts_preserve_plain_enter_and_tab() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let defaults = KeyBindings::default();
    for (spelling, code) in [("enter", KeyCode::Enter), ("tab", KeyCode::Tab)] {
        let keys = KeyBindings::from_toml_str(&format!(
            "[keys]\ntext_cursor_start = [\"f5\", \"{spelling}\"]\nfuzzy_next_result = \"{spelling}\""
        ));
        let key = KeyEvent::from(code);
        assert_eq!(keys.text_cursor_start, defaults.text_cursor_start);
        assert_eq!(keys.fuzzy_next_result, defaults.fuzzy_next_result);
        assert_eq!(keys.prompt_key(key, KeyContext::TextInput), Some(key));
        assert_eq!(keys.prompt_key(key, KeyContext::FuzzyFinder), Some(key));
    }

    let keys = KeyBindings::from_toml_str("[keys]\ntext_cursor_start = [\"ctrl+w\", \"alt+d\"]");
    for (ch, modifiers) in [('w', KeyModifiers::CONTROL), ('d', KeyModifiers::ALT)] {
        assert_eq!(
            keys.prompt_key(
                KeyEvent::new(KeyCode::Char(ch), modifiers),
                KeyContext::TextInput
            ),
            Some(KeyCode::Home.into())
        );
    }
}

#[test]
fn prompt_shortcuts_reject_keys_that_cancel_or_paste_would_intercept() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let defaults = KeyBindings::default();
    let keys = KeyBindings::from_toml_str(
        r#"
[keys]
cancel = "ctrl+end"
paste_item = "f6"
text_cursor_start = "ctrl+shift+end"
fuzzy_next_result = "f6"
"#,
    );
    assert_eq!(keys.text_cursor_start, defaults.text_cursor_start);
    assert_eq!(keys.fuzzy_next_result, defaults.fuzzy_next_result);
    assert!(keys.matches_cancel_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL)));
    assert_eq!(
        keys.action_for_key(KeyCode::F(6).into()),
        Some(Action::PasteItem)
    );

    let keys = KeyBindings::from_toml_str(
        r#"
[keys]
cancel = "ctrl+n"
text_cursor_start = "ctrl+v"
"#,
    );
    assert!(keys.matches_cancel_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)));
    assert_eq!(keys.text_cursor_start, defaults.text_cursor_start);
}

#[test]
fn default_rename_and_restore_share_r_in_disjoint_contexts() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let key_bindings = KeyBindings::default();
    let r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE);

    assert_eq!(key_bindings.rename.to_string(), "r/F2");
    assert_eq!(key_bindings.restore_from_trash.to_string(), "r");
    assert_eq!(
        key_bindings.action_for_key_in_context(r, KeyContext::Normal),
        Some(Action::Rename)
    );
    assert_eq!(
        key_bindings.action_for_key_in_context(r, KeyContext::Trash),
        Some(Action::RestoreFromTrash)
    );
    assert_eq!(
        key_bindings.action_for_key_in_context(
            KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
            KeyContext::Normal,
        ),
        Some(Action::Rename)
    );
    assert_eq!(
        key_bindings.action_for_key_in_context(
            KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
            KeyContext::Trash,
        ),
        None
    );
}

#[test]
fn normal_actions_cannot_reuse_contextual_r_default() {
    let config = Config::from_str(
        r#"
[keys]
open = "r"
"#,
    )
    .expect("config should parse");

    assert_eq!(config.keys.open.to_string(), "o");
    assert_eq!(config.keys.rename.to_string(), "r/F2");
    assert_eq!(config.keys.restore_from_trash.to_string(), "r");
}

#[test]
fn contextual_rename_and_restore_bindings_can_overlap() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let config = Config::from_str(
        r#"
[keys]
extract_archive = []
rename = "e"
restore_from_trash = "e"
"#,
    )
    .expect("config should parse");
    let e = KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE);

    assert_eq!(
        config.keys.action_for_key_in_context(e, KeyContext::Normal),
        Some(Action::Rename)
    );
    assert_eq!(
        config.keys.action_for_key_in_context(e, KeyContext::Trash),
        Some(Action::RestoreFromTrash)
    );
}

#[test]
fn disabled_rename_removes_f2_without_disabling_restore() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let config = Config::from_str(
        r#"
[keys]
rename = []
"#,
    )
    .expect("config should parse");

    assert_eq!(
        config.keys.action_for_key_in_context(
            KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
            KeyContext::Normal,
        ),
        None
    );
    assert_eq!(
        config.keys.action_for_key_in_context(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            KeyContext::Trash,
        ),
        Some(Action::RestoreFromTrash)
    );
}

#[test]
fn disabled_restore_from_trash_keeps_normal_rename_bindings() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let config = Config::from_str(
        r#"
[keys]
restore_from_trash = []
"#,
    )
    .expect("config should parse");

    assert_eq!(
        config.keys.action_for_key_in_context(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            KeyContext::Trash,
        ),
        None
    );
    assert_eq!(
        config.keys.action_for_key_in_context(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            KeyContext::Normal,
        ),
        Some(Action::Rename)
    );
    assert_eq!(
        config.keys.action_for_key_in_context(
            KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
            KeyContext::Normal,
        ),
        Some(Action::Rename)
    );
}

#[test]
fn restore_from_trash_cannot_reuse_global_open_binding() {
    let config = Config::from_str(
        r#"
[keys]
restore_from_trash = "o"
"#,
    )
    .expect("config should parse");

    assert_eq!(config.keys.open.to_string(), "o");
    assert_eq!(config.keys.restore_from_trash.to_string(), "r");
}
