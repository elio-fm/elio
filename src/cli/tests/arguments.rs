use super::{
    Action, HelpTopic, RUN_USAGE, Shell, ShellIntegrationCommand, duplicate_option, missing_path,
    parse, unexpected_argument,
};
use std::path::PathBuf;

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_string()).collect()
}

#[test]
fn no_arguments_runs_with_defaults() {
    assert!(matches!(parse([]).unwrap(), Action::Run(_)));
}

#[test]
fn standard_actions_are_recognized() {
    assert!(matches!(
        parse(["--help".to_string()]).unwrap(),
        Action::Help(HelpTopic::Root)
    ));
    assert!(matches!(
        parse(["--version".to_string()]).unwrap(),
        Action::Version
    ));
    assert!(matches!(
        parse(["--internal-user-fs-helper".to_string()]).unwrap(),
        Action::UserFsHelper
    ));
    assert!(matches!(
        parse(["--internal-ipc-relay".to_string()]).unwrap(),
        Action::IpcRelay
    ));
    assert!(matches!(parse(["ipc".to_string()]).unwrap(), Action::Ipc));
    assert!(matches!(
        parse(strings(&["ipc", "--help"])).unwrap(),
        Action::Help(HelpTopic::Ipc)
    ));
    let ipc_extra = parse(strings(&["ipc", "extra"])).unwrap_err().to_string();
    assert!(ipc_extra.contains("Usage: elio ipc"));
    assert!(matches!(
        parse(["--portal-service".to_string()]).unwrap(),
        Action::PortalService
    ));
}

#[test]
fn hidden_portal_chooser_requires_a_socket() {
    let action = parse(strings(&[
        "--portal-chooser",
        "--socket",
        "/tmp/request.sock",
    ]))
    .unwrap();
    assert!(matches!(
        action,
        Action::PortalChooser(path) if path == std::path::Path::new("/tmp/request.sock")
    ));
    assert!(parse(strings(&["--portal-chooser"])).is_err());
    assert!(parse(strings(&["--portal-chooser", "/tmp/request.sock"])).is_err());
}

#[test]
fn explicit_origin_id_is_preserved_and_validated() {
    let Action::Run(options) = parse(strings(&[
        "--origin-id",
        "editor.instance-1",
        "--chooser-file",
        "-",
    ]))
    .unwrap() else {
        panic!("explicit origin should run elio")
    };
    assert_eq!(options.origin_id.as_deref(), Some("editor.instance-1"));

    let Action::Run(inline) = parse(strings(&["--origin-id=editor.inline"])).unwrap() else {
        panic!("inline origin should run elio")
    };
    assert_eq!(inline.origin_id.as_deref(), Some("editor.inline"));

    for args in [
        vec!["--origin-id"],
        vec!["--origin-id", ""],
        vec!["--origin-id="],
        vec!["--origin-id", "bad/path"],
        vec!["--origin-id", "unicode-é"],
        vec!["--origin-id", " valid"],
        vec!["--origin-id", "valid", "--origin-id", "duplicate"],
    ] {
        assert!(parse(strings(&args)).is_err(), "accepted {args:?}");
    }
    assert!(parse(vec![format!("--origin-id={}", "a".repeat(129))]).is_err());
}

#[test]
fn save_as_requires_chooser_file_and_accepts_one_path_in_any_flag_order() {
    assert!(
        parse(strings(&["--save-as"]))
            .unwrap_err()
            .to_string()
            .contains("requires --chooser-file")
    );
    let Action::Run(options) =
        parse(strings(&["draft.txt", "--chooser-file", "-", "--save-as"])).unwrap()
    else {
        panic!("save as should run")
    };
    assert!(options.save_as);
    assert_eq!(options.save_as_path, Some(PathBuf::from("draft.txt")));
    assert!(parse(strings(&["--chooser-file", "-", "--save-as=value"])).is_err());
    assert!(parse(strings(&["--chooser-file", "-", "--save-as", "--save-as"])).is_err());
}

#[test]
fn config_and_theme_accept_separate_and_inline_paths() {
    let action = parse(strings(&[
        "--theme=/tmp/custom-theme.toml",
        "--config",
        "/tmp/custom-config.toml",
    ]))
    .expect("config and theme options should parse");

    let Action::Run(options) = action else {
        panic!("config and theme options should run elio");
    };
    assert_eq!(
        options.config_file,
        Some(PathBuf::from("/tmp/custom-config.toml"))
    );
    assert_eq!(
        options.theme_file,
        Some(PathBuf::from("/tmp/custom-theme.toml"))
    );
}

#[test]
fn shell_help_topics_are_recognized() {
    assert!(matches!(
        parse(strings(&["shell", "--help"])).unwrap(),
        Action::Help(HelpTopic::Shell)
    ));
    assert!(matches!(
        parse(strings(&["shell", "install", "--help"])).unwrap(),
        Action::Help(HelpTopic::ShellInstall)
    ));
}

#[test]
fn shell_integration_commands_are_recognized() {
    assert!(matches!(
        parse(strings(&["shell", "init", "fish"])).unwrap(),
        Action::ShellIntegration(ShellIntegrationCommand::Init(Shell::Fish))
    ));
    assert!(matches!(
        parse(strings(&["shell", "install"])).unwrap(),
        Action::ShellIntegration(ShellIntegrationCommand::Install(None))
    ));
    assert!(matches!(
        parse(strings(&["shell", "uninstall", "nu"])).unwrap(),
        Action::ShellIntegration(ShellIntegrationCommand::Uninstall(Some(Shell::Nu)))
    ));
}

#[test]
fn portal_commands_and_help_topics_are_recognized() {
    assert!(matches!(
        parse(strings(&["portal", "enable"])).unwrap(),
        Action::Portal(super::PortalCommand::Enable)
    ));
    assert!(matches!(
        parse(strings(&["portal", "disable"])).unwrap(),
        Action::Portal(super::PortalCommand::Disable)
    ));
    assert!(matches!(
        parse(strings(&["portal", "status"])).unwrap(),
        Action::Portal(super::PortalCommand::Status)
    ));
    assert!(matches!(
        parse(strings(&["portal", "--help"])).unwrap(),
        Action::Help(HelpTopic::Portal)
    ));
    assert!(matches!(
        parse(strings(&["portal", "enable", "--help"])).unwrap(),
        Action::Help(HelpTopic::Portal)
    ));
}

#[test]
fn portal_rejects_unknown_or_extra_arguments() {
    let unknown = parse(strings(&["portal", "unknown"]))
        .unwrap_err()
        .to_string();
    assert!(unknown.contains("expected subcommand 'enable', 'disable', or 'status'"));

    let extra = parse(strings(&["portal", "status", "extra"]))
        .unwrap_err()
        .to_string();
    assert!(extra.contains("error: unexpected argument 'extra' found"));
    assert!(extra.contains("Usage: elio portal <COMMAND>"));
}

#[test]
fn duplicate_options_include_run_usage() {
    let error = duplicate_option("--config").to_string();
    assert!(error.contains("error: '--config' cannot be used more than once"));
    assert!(error.contains(RUN_USAGE));
}

#[test]
fn missing_paths_include_run_usage() {
    let error = missing_path("--theme").to_string();
    assert!(error.contains("error: expected a file path after '--theme'"));
    assert!(error.contains(RUN_USAGE));
}

#[test]
fn unexpected_arguments_suggest_similar_options() {
    let error = unexpected_argument("--chooser").to_string();
    assert!(error.contains("error: unexpected argument '--chooser' found"));
    assert!(error.contains("tip: a similar argument exists: '--chooser-file'"));
}
