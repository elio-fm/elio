use super::{RunContext, build_command};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

fn argv(command: &str, targets: &[&str], focused: Option<&str>) -> Result<Vec<String>, String> {
    let targets: Vec<PathBuf> = targets.iter().map(PathBuf::from).collect();
    let context = RunContext {
        cwd: Path::new("/data/my dir"),
        targets: &targets,
        focused: focused.map(Path::new),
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
            "mpv --fs {targets}",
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
        argv("tool --in={targets}", &["/a", "/b"], None).unwrap(),
        ["tool", "--in=/a", "--in=/b"]
    );
}

#[test]
fn quoting_the_placeholder_makes_no_difference() {
    assert_eq!(
        argv("mpv \"{targets}\"", &["/a/x y"], None).unwrap(),
        argv("mpv {targets}", &["/a/x y"], None).unwrap()
    );
}

#[test]
fn cwd_numbered_and_focused_placeholders() {
    assert_eq!(
        argv(
            "diff {target2} {target1} -C {cwd} {focused}",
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
        argv("~/bin/x.sh ~ a~/b {targets}", &["/f/~/g"], None).unwrap(),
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
        argv("awk {print} {target0} {targetx} {", &[], None).unwrap(),
        ["awk", "{print}", "{target0}", "{targetx}", "{"]
    );
}

#[test]
fn old_placeholder_names_are_not_recognized() {
    assert_eq!(
        argv("x {path} {path1} {hovered}", &["/a"], Some("/a")).unwrap(),
        ["x", "{path}", "{path1}", "{hovered}"]
    );
}

#[test]
fn missing_targets_are_errors() {
    assert!(argv("mpv {targets}", &[], None).is_err());
    assert!(argv("diff {target1} {target2}", &["/only"], None).is_err());
    assert!(argv("x {focused}", &["/sel"], None).is_err());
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

mod filters {
    use crate::app::App;
    use crate::config::{CustomAction, CustomActionMode, KeyList, OpenTargetType};
    use std::{fs, path::PathBuf};

    fn action(types: Vec<OpenTargetType>, exts: &[&str]) -> CustomAction {
        CustomAction {
            label: "Play".to_string(),
            keys: KeyList::default(),
            run: "mpv {targets}".to_string(),
            mode: CustomActionMode::Background,
            clear_selection: false,
            workdir: None,
            types,
            exts: exts.iter().map(|ext| ext.to_string()).collect(),
            chip: None,
            completion: None,
        }
    }

    fn temp_root(label: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("elio-custom-actions-{label}-{unique}"))
    }

    #[test]
    fn unfiltered_actions_always_run() {
        let root = temp_root("unfiltered");
        fs::create_dir_all(&root).unwrap();
        let app = App::new_at(root.clone()).unwrap();
        assert_eq!(app.filter_mismatch(&action(Vec::new(), &[]), &[]), None);
        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn any_mismatching_target_stops_the_action() {
        let root = temp_root("mismatch");
        fs::create_dir_all(&root).unwrap();
        for name in ["a.png", "b.PNG", "c.txt", "d.md"] {
            fs::write(root.join(name), "x").unwrap();
        }
        let app = App::new_at(root.clone()).unwrap();
        let png = action(Vec::new(), &["png"]);
        let paths = |names: &[&str]| names.iter().map(|name| root.join(name)).collect::<Vec<_>>();

        assert_eq!(app.filter_mismatch(&png, &paths(&["a.png", "b.PNG"])), None);
        assert_eq!(
            app.filter_mismatch(&png, &paths(&["c.txt"])),
            Some("Play: the item doesn't match".to_string())
        );
        assert_eq!(
            app.filter_mismatch(&png, &paths(&["a.png", "c.txt", "d.md"])),
            Some("Play: 2 of 3 items don't match".to_string())
        );
        assert_eq!(
            app.filter_mismatch(&png, &[]),
            Some("Play: no item to run on".to_string())
        );

        let folders = action(vec![OpenTargetType::Folder], &[]);
        fs::create_dir_all(root.join("sub")).unwrap();
        assert_eq!(app.filter_mismatch(&folders, &paths(&["sub"])), None);
        assert!(app.filter_mismatch(&folders, &paths(&["a.png"])).is_some());

        drop(app);
        fs::remove_dir_all(root).unwrap();
    }
}

mod chips {
    use crate::app::App;
    use crate::config::CustomChip;
    use std::process::ExitStatus;
    use std::{fs, path::PathBuf};

    fn chip(text: &str) -> CustomChip {
        CustomChip {
            text: text.to_string(),
            color: None,
            text_color: None,
        }
    }

    fn exit_status(code: i32) -> ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            ExitStatus::from_raw(code << 8)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            ExitStatus::from_raw(code as u32)
        }
    }

    fn temp_app(label: &str) -> (App, PathBuf) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("elio-custom-chips-{label}-{unique}"));
        fs::create_dir_all(&root).unwrap();
        (App::new_at(root.clone()).unwrap(), root)
    }

    #[test]
    fn runs_with_a_chip_leave_the_running_label_and_share_one_chip() {
        let (mut app, root) = temp_app("grouping");
        let _a =
            app.custom_runs
                .push_running_for_test("convert.sh", Some(chip("Converting")), None);
        let _b =
            app.custom_runs
                .push_running_for_test("convert.sh", Some(chip("Converting")), None);
        let _c = app.custom_runs.push_running_for_test("mv", None, None);

        let chips = app.custom_runs.chips();
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].1, 2);
        assert_eq!(
            super::super::chip_label(chips[0].0, chips[0].1),
            " Converting ×2 "
        );
        assert_eq!(
            super::super::chip_label(&chip("Converting"), 1),
            " Converting "
        );
        assert_eq!(app.status_with_custom_runs(), "Running mv…");

        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn success_shows_the_completion_and_failure_the_exit_status() {
        let (mut app, root) = temp_app("completion");
        let done = app.custom_runs.push_running_for_test(
            "convert.sh",
            Some(chip("Converting")),
            Some("Conversion finished"),
        );
        done.send(Ok(exit_status(0))).unwrap();
        assert!(app.process_custom_runs());
        assert_eq!(app.status_message(), "Conversion finished");
        assert!(app.custom_runs.chips().is_empty());

        let done = app.custom_runs.push_running_for_test(
            "convert.sh",
            Some(chip("Converting")),
            Some("Conversion finished"),
        );
        done.send(Ok(exit_status(3))).unwrap();
        assert!(app.process_custom_runs());
        assert!(
            app.status_message().starts_with("convert.sh "),
            "{}",
            app.status_message()
        );
        assert_ne!(app.status_message(), "Conversion finished");

        drop(app);
        fs::remove_dir_all(root).unwrap();
    }
}
