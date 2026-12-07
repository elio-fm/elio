use super::{HelpTopic, text};

#[test]
fn styled_help_applies_semantic_terminal_styles() {
    let help = text(HelpTopic::Root, true);

    assert!(help.contains("\x1b[1mUsage:\x1b[0m \x1b[36melio\x1b[0m [OPTIONS] [PATH]"));
    assert!(help.contains("\x1b[36m--chooser-file\x1b[0m"));
    assert!(help.contains("\x1b[36m--chooser-file\x1b[0m <FILE>"));
    assert!(help.contains("--origin-id"));
    assert!(help.contains(
        "\x1b[36m--save-as\x1b[0m                 Enable Save As mode for --chooser-file"
    ));
    assert!(help.contains("\x1b[4;36mhttps://elio-fm.github.io/docs/cli/\x1b[0m"));

    let shell_help = text(HelpTopic::ShellInstall, true);
    assert!(shell_help.contains("\x1b[36melio shell install\x1b[0m [SHELL]"));
    assert!(
        shell_help.contains("\x1b[4;36mhttps://elio-fm.github.io/docs/shell-integration/\x1b[0m")
    );
}

#[test]
fn ipc_help_describes_the_protocol_stream() {
    let root = text(HelpTopic::Root, false);
    assert!(root.contains("elio ipc"));

    let help = text(HelpTopic::Ipc, false);
    assert!(help.contains("Usage: elio ipc"));
    assert!(help.contains("JSON lines are read from stdin and written to stdout."));
    assert!(help.contains("https://elio-fm.github.io/docs/coordination/"));
}

#[test]
fn portal_help_lists_the_placeholder_commands() {
    let help = text(HelpTopic::Portal, false);
    assert!(help.contains("Usage: elio portal <COMMAND>"));
    assert!(help.contains("enable   Enable portal integration"));
    assert!(help.contains("disable  Disable portal integration"));
    assert!(help.contains("status   Report portal integration status"));
}
