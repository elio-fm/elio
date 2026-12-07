#![cfg(windows)]

mod support;

use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};
use support::{
    coordination::{Fixture, IpcClient},
    terminal::{Tui, connection_number, finish_operation, native_path, wait_for_tui_registration},
};

const TIMEOUT: Duration = Duration::from_secs(5);

fn reply(client: &mut IpcClient, proposal: &Value, decision: &str, path: &Path, reason: &str) {
    client.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": decision,
        "path": native_path(path),
        "reason": reason,
    }));
}

fn assert_terminal(terminal: &Value, proposal: &Value, status: &str) {
    for field in ["origin_id", "operation_id", "request_id"] {
        assert_eq!(terminal[field], proposal[field], "mismatched {field}");
    }
    assert_eq!(terminal["status"], status);
}

fn assert_scoped_proposal(proposal: &Value, operation: &str, source: &Path) {
    assert_eq!(proposal["operation"], operation);
    let targets = proposal["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["source"], native_path(source));
    assert!(targets[0]["proposed_destination"].is_null());
    assert_eq!(targets[0]["subtree"], true);
}

fn assert_rejections_preserve_target(operation: &str, input: &[u8], commit_retry: bool) {
    let fixture = Fixture::new();
    let mut safety = IpcClient::spawn(
        &fixture,
        &format!("windows-{operation}-editor"),
        &["preflight", "events"],
    );
    let ready = safety.ready();
    let peer = ready["connection_id"].as_str().unwrap().to_owned();
    let directory = fixture.root().join(format!("windows-{operation}"));
    let source = directory.join("selected-directory");
    let descendant = source.join("unsaved.txt");
    fs::create_dir_all(&source).unwrap();
    fs::write(&descendant, b"unsaved contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection_number(&ready));
    assert!(tui.wait_for_screen_text(0, "selected-directory", TIMEOUT));
    tui.send(input);

    let vetoed = safety.wait_for("proposal");
    assert_scoped_proposal(&vetoed, operation, &source);
    assert_eq!(fs::read(&descendant).unwrap(), b"unsaved contents");
    let warning_mark = tui.mark();
    reply(
        &mut safety,
        &vetoed,
        "unsafe",
        &descendant,
        "unsaved descendant",
    );
    let (events, terminal) = finish_operation(&safety, &vetoed["operation_id"]);
    assert!(events.is_empty(), "veto published a verified mutation");
    assert_terminal(&terminal, &vetoed, "aborted");
    let reason = terminal["reason"].as_str().unwrap();
    assert!(reason.contains(&peer), "{terminal}");
    assert!(
        reason.contains(&descendant.display().to_string()),
        "{terminal}"
    );
    assert!(reason.contains("unsaved descendant"), "{terminal}");
    assert!(tui.wait_for_screen_text(warning_mark, "unsaved descendant", TIMEOUT));
    assert!(
        !tui.screen_contains("Confirm"),
        "{operation} confirmation remained open after unsafe veto"
    );
    assert_eq!(fs::read(&descendant).unwrap(), b"unsaved contents");

    tui.send(input);
    let unable = safety.wait_for("proposal");
    assert_scoped_proposal(&unable, operation, &source);
    assert_ne!(unable["request_id"], vetoed["request_id"]);
    assert_ne!(unable["operation_id"], vetoed["operation_id"]);
    let warning_mark = tui.mark();
    reply(
        &mut safety,
        &unable,
        "unable_to_check",
        &descendant,
        "editor state unavailable",
    );
    let (events, terminal) = finish_operation(&safety, &unable["operation_id"]);
    assert!(
        events.is_empty(),
        "unable-to-check reply published a verified mutation"
    );
    assert_terminal(&terminal, &unable, "aborted");
    let reason = terminal["reason"].as_str().unwrap();
    assert!(reason.contains(&peer), "{terminal}");
    assert!(
        reason.contains(&descendant.display().to_string()),
        "{terminal}"
    );
    assert!(reason.contains("editor state unavailable"), "{terminal}");
    assert!(tui.wait_for_screen_text(warning_mark, "editor state unavailable", TIMEOUT));
    assert_eq!(fs::read(&descendant).unwrap(), b"unsaved contents");

    if commit_retry {
        tui.send(b"\r");
        let approved = safety.wait_for("proposal");
        assert_scoped_proposal(&approved, operation, &source);
        assert_eq!(approved["targets"], unable["targets"]);
        assert_ne!(approved["request_id"], unable["request_id"]);
        safety.send(json!({
            "version": 1,
            "type": "preflight_reply",
            "request_id": approved["request_id"],
            "decision": "safe",
        }));
        let (events, terminal) = finish_operation(&safety, &approved["operation_id"]);
        assert_terminal(&terminal, &approved, "committed");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["origin_id"], approved["origin_id"]);
        assert_eq!(events[0]["operation_id"], approved["operation_id"]);
        assert_eq!(events[0]["item"]["kind"], operation);
        assert_eq!(events[0]["item"]["source"], native_path(&source));
        assert_eq!(events[0]["item"]["subtree"], true);
        assert!(events[0]["item"]["actual_destination"].is_null());
        assert!(!source.exists());
    }
}

#[test]
fn windows_trash_veto_and_unable_to_check_preserve_the_scoped_target() {
    assert_rejections_preserve_target("trash", b"d\r", false);
}

#[test]
fn windows_permanent_delete_veto_and_unable_to_check_allow_a_safe_retry() {
    assert_rejections_preserve_target("permanent_delete", b"D\r", true);
}
