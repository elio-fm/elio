use super::{RunContext, build_command};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

fn argv(command: &str, targets: &[&str], hovered: Option<&str>) -> Result<Vec<String>, String> {
    let targets: Vec<PathBuf> = targets.iter().map(PathBuf::from).collect();
    let context = RunContext {
        cwd: Path::new("/data/my dir"),
        targets: &targets,
        hovered: hovered.map(Path::new),
        home: Some(Path::new("/home/me")),
    };
    build_command(command, &context).map(|argv| {
        argv.into_iter()
            .map(|arg: OsString| arg.into_string().unwrap())
            .collect()
    })
}

#[test]
fn path_expands_to_one_argument_per_target() {
    assert_eq!(
        argv(
            "mpv --fs {path}",
            &["/a/x y.mkv", "/a/it's;$(rm).mkv"],
            None
        )
        .unwrap(),
        ["mpv", "--fs", "/a/x y.mkv", "/a/it's;$(rm).mkv"]
    );
}

#[test]
fn embedded_path_repeats_the_argument() {
    assert_eq!(
        argv("tool --in={path}", &["/a", "/b"], None).unwrap(),
        ["tool", "--in=/a", "--in=/b"]
    );
}

#[test]
fn quoting_the_placeholder_makes_no_difference() {
    assert_eq!(
        argv("mpv \"{path}\"", &["/a/x y"], None).unwrap(),
        argv("mpv {path}", &["/a/x y"], None).unwrap()
    );
}

#[test]
fn cwd_numbered_and_hovered_placeholders() {
    assert_eq!(
        argv(
            "diff {path2} {path1} -C {cwd} {hovered}",
            &["/one", "/two"],
            Some("/cur")
        )
        .unwrap(),
        ["diff", "/two", "/one", "-C", "/data/my dir", "/cur"]
    );
}

#[test]
fn tilde_expands_only_at_the_start_of_an_argument() {
    assert_eq!(
        argv("~/bin/x.sh ~ a~/b {path}", &["/f/~/g"], None).unwrap(),
        ["/home/me/bin/x.sh", "/home/me", "a~/b", "/f/~/g"]
    );
    assert_eq!(argv("~user/x", &[], None).unwrap(), ["~user/x"]);
}

#[cfg(windows)]
#[test]
fn tilde_backslash_expands_on_windows() {
    assert_eq!(
        argv(r"~\bin\x.cmd", &[], None).unwrap(),
        [r"/home/me\bin\x.cmd"]
    );
}

#[test]
fn windows_terminal_example_from_the_docs_keeps_its_arguments() {
    assert_eq!(
        argv(
            r#"wt.exe -w 0 new-tab -d "{cwd}" cmd.exe /K cls"#,
            &[],
            None
        )
        .unwrap(),
        [
            "wt.exe",
            "-w",
            "0",
            "new-tab",
            "-d",
            "/data/my dir",
            "cmd.exe",
            "/K",
            "cls"
        ]
    );
}

#[test]
fn unknown_braces_stay_literal() {
    assert_eq!(
        argv("awk {print} {path0} {pathx} {", &[], None).unwrap(),
        ["awk", "{print}", "{path0}", "{pathx}", "{"]
    );
}

#[test]
fn missing_targets_are_errors() {
    assert!(argv("mpv {path}", &[], None).is_err());
    assert!(argv("diff {path1} {path2}", &["/only"], None).is_err());
    assert!(argv("x {hovered}", &["/sel"], None).is_err());
    assert!(argv("   ", &[], None).is_err());
}

#[test]
fn command_without_placeholders_gets_no_extra_arguments() {
    assert_eq!(argv("htop", &["/a"], Some("/a")).unwrap(), ["htop"]);
}

#[test]
fn running_label_names_each_program_once() {
    let label = |programs: &[&str]| {
        super::running_label(programs.iter().map(|program| program.to_string()))
    };
    assert_eq!(label(&[]), "");
    assert_eq!(label(&["rm"]), "Running rm…");
    assert_eq!(label(&["rm", "dup.sh", "rm"]), "Running rm, dup.sh…");
}
