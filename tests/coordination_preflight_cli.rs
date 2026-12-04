#![cfg(any(unix, windows))]

mod support;

use serde_json::{Value, json};
use std::{
    fs, thread,
    time::{Duration, Instant},
};
use support::{
    coordination::{Fixture, IpcClient},
    terminal::{Tui, connection_number, finish_operation, native_path, wait_for_tui_registration},
};

const TIMEOUT: Duration = Duration::from_secs(5);

fn reply(
    client: &mut IpcClient,
    proposal: &Value,
    decision: &str,
    path: &std::path::Path,
    reason: &str,
) {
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
    assert_eq!(terminal["origin_id"], proposal["origin_id"]);
    assert_eq!(terminal["operation_id"], proposal["operation_id"]);
    assert_eq!(terminal["request_id"], proposal["request_id"]);
    assert_eq!(terminal["status"], status);
}

fn wait_for_path(path: &std::path::Path) {
    let deadline = Instant::now() + TIMEOUT;
    while !path.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(path.exists(), "{} was not created", path.display());
}

#[test]
fn rename_veto_names_the_peer_path_and_reason_then_safe_retry_commits() {
    let fixture = Fixture::new();
    let mut safety = IpcClient::spawn(&fixture, "rename-editor", &["preflight", "events"]);
    let ready = safety.ready();
    let peer = ready["connection_id"].as_str().unwrap().to_owned();
    let directory = fixture.root().join("rename-veto");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("before");
    let destination = directory.join("after");
    fs::write(&source, b"original contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection_number(&ready));
    assert!(tui.wait_for_screen_text(0, "before", TIMEOUT));
    tui.send(b"r");
    assert!(tui.wait_for_screen_text(0, "Rename", TIMEOUT));
    tui.send(b"\x7f\x7f\x7f\x7f\x7f\x7fafter\r");

    let proposal = safety.wait_for("proposal");
    assert_eq!(proposal["operation"], "rename");
    assert_eq!(proposal["targets"].as_array().unwrap().len(), 1);
    assert_eq!(proposal["targets"][0]["source"], native_path(&source));
    assert_eq!(
        proposal["targets"][0]["proposed_destination"],
        native_path(&destination)
    );
    assert_eq!(proposal["targets"][0]["subtree"], false);
    assert!(source.is_file(), "rename ran before the safety reply");
    assert!(!destination.exists());

    let warning_mark = tui.mark();
    reply(&mut safety, &proposal, "unsafe", &source, "unsaved buffer");
    let (events, terminal) = finish_operation(&safety, &proposal["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &proposal, "aborted");
    let terminal_reason = terminal["reason"].as_str().unwrap();
    assert!(terminal_reason.contains(&peer));
    assert!(terminal_reason.contains(&source.display().to_string()));
    assert!(terminal_reason.contains("unsaved buffer"));
    assert!(tui.wait_for_screen_text(warning_mark, &peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "before", TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "unsaved buffer", TIMEOUT));
    assert_eq!(fs::read(&source).unwrap(), b"original contents");
    assert!(!destination.exists());

    tui.send(b"\r");
    let retry = safety.wait_for("proposal");
    assert_ne!(retry["request_id"], proposal["request_id"]);
    assert_eq!(retry["targets"], proposal["targets"]);
    safety.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": retry["request_id"],
        "decision": "safe",
    }));
    let (events, terminal) = finish_operation(&safety, &retry["operation_id"]);
    assert_terminal(&terminal, &retry, "committed");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["operation_id"], retry["operation_id"]);
    assert_eq!(events[0]["item"]["kind"], "rename");
    assert_eq!(events[0]["item"]["source"], native_path(&source));
    assert_eq!(
        events[0]["item"]["actual_destination"],
        native_path(&destination)
    );
    assert!(!source.exists());
    assert_eq!(fs::read(&destination).unwrap(), b"original contents");
}

#[test]
fn rename_with_no_safety_peer_commits_and_reports_one_correlated_outcome() {
    let fixture = Fixture::new();
    let observer = IpcClient::spawn(&fixture, "rename-events", &["events"]);
    let ready = observer.ready();
    let directory = fixture.root().join("rename-no-peer");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("solo");
    let destination = directory.join("done");
    fs::write(&source, b"contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection_number(&ready));
    assert!(tui.wait_for_screen_text(0, "solo", TIMEOUT));
    tui.send(b"r");
    assert!(tui.wait_for_screen_text(0, "Rename", TIMEOUT));
    tui.send(b"\x7f\x7f\x7f\x7fdone\r");

    let event = observer.wait_for("verified_event");
    let terminal = observer.wait_for("terminal_outcome");
    assert_eq!(terminal["status"], "committed");
    assert_eq!(terminal["origin_id"], event["origin_id"]);
    assert_eq!(terminal["operation_id"], event["operation_id"]);
    assert_eq!(event["item"]["kind"], "rename");
    assert_eq!(event["item"]["source"], native_path(&source));
    assert_eq!(
        event["item"]["actual_destination"],
        native_path(&destination)
    );
    assert!(!source.exists());
    assert_eq!(fs::read(&destination).unwrap(), b"contents");
}

#[cfg(unix)]
#[test]
fn rename_warns_and_remains_usable_when_discovery_is_unavailable() {
    let fixture = Fixture::new();
    fs::remove_dir_all(fixture.runtime()).unwrap();
    fs::write(fixture.runtime(), b"not a directory").unwrap();
    let directory = fixture.root().join("rename-unavailable");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("local");
    let destination = directory.join("renamed");
    fs::write(&source, b"contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &directory);
    assert!(tui.wait_for_screen_text(0, "local", TIMEOUT));
    tui.send(b"r");
    assert!(tui.wait_for_screen_text(0, "Rename", TIMEOUT));
    let mark = tui.mark();
    tui.send(b"\x7f\x7f\x7f\x7f\x7frenamed\r");

    assert!(tui.wait_for_screen_text(mark, "Coordination unavailable", TIMEOUT));
    assert!(tui.wait_for_screen_text(mark, "were not checked", TIMEOUT));
    wait_for_path(&destination);
    assert!(!source.exists());
    assert_eq!(fs::read(&destination).unwrap(), b"contents");
}
