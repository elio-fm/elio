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

#[cfg(target_os = "macos")]
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_os = "macos"))]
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

fn cut_current_into_destination(tui: &mut Tui) {
    tui.send(b"x");
    assert!(tui.wait_for_screen_text(0, "1 cut", TIMEOUT));
    tui.send(b"h");
    assert!(tui.wait_for_screen_text(0, "destination", TIMEOUT));
    tui.send(b"k");
    let entered_mark = tui.mark();
    tui.send(b"l");
    assert!(tui.wait_for_screen_text(entered_mark, "stay", TIMEOUT));
    tui.send(b"p");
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

#[test]
fn rename_unable_timeout_and_disconnect_each_abort_before_a_safe_retry() {
    let fixture = Fixture::new();
    let mut safety = IpcClient::spawn(&fixture, "rename-witness", &["preflight", "events"]);
    let ready = safety.ready();
    let peer = ready["connection_id"].as_str().unwrap().to_owned();
    let directory = fixture.root().join("rename-peer-failures");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("old");
    let destination = directory.join("new");
    fs::write(&source, b"contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection_number(&ready));
    assert!(tui.wait_for_screen_text(0, "old", TIMEOUT));
    tui.send(b"r");
    assert!(tui.wait_for_screen_text(0, "Rename", TIMEOUT));
    tui.send(b"\x7f\x7f\x7fnew\r");

    let unable = safety.wait_for("proposal");
    let warning_mark = tui.mark();
    reply(
        &mut safety,
        &unable,
        "unable_to_check",
        &source,
        "editor state unavailable",
    );
    let (events, terminal) = finish_operation(&safety, &unable["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &unable, "aborted");
    let reason = terminal["reason"].as_str().unwrap();
    assert!(reason.contains(&peer));
    assert!(reason.contains(&source.display().to_string()));
    assert!(reason.contains("editor state unavailable"));
    assert!(tui.wait_for_screen_text(warning_mark, &peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "old", TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "editor state unavailable", TIMEOUT));
    assert_eq!(fs::read(&source).unwrap(), b"contents");
    assert!(!destination.exists());

    tui.send(b"\r");
    let timed_out = safety.wait_for("proposal");
    let warning_mark = tui.mark();
    let (events, terminal) = finish_operation(&safety, &timed_out["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &timed_out, "aborted");
    assert!(terminal["reason"].as_str().unwrap().contains(&peer));
    assert!(terminal["reason"].as_str().unwrap().contains("timed out"));
    assert!(tui.wait_for_screen_text(warning_mark, &peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "timed out", TIMEOUT));
    assert_eq!(fs::read(&source).unwrap(), b"contents");
    assert!(!destination.exists());

    let mut disconnecting = IpcClient::spawn(&fixture, "rename-disconnecting", &["preflight"]);
    let disconnecting_ready = disconnecting.ready();
    let disconnected_peer = disconnecting_ready["connection_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tui.send(b"\r");
    let disconnected = safety.wait_for("proposal");
    let same_proposal = disconnecting.wait_for("proposal");
    assert_eq!(same_proposal["request_id"], disconnected["request_id"]);
    let warning_mark = tui.mark();
    disconnecting.kill();
    let (events, terminal) = finish_operation(&safety, &disconnected["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &disconnected, "aborted");
    assert!(
        terminal["reason"]
            .as_str()
            .unwrap()
            .contains(&disconnected_peer)
    );
    assert!(
        terminal["reason"]
            .as_str()
            .unwrap()
            .contains("disconnected")
    );
    assert!(tui.wait_for_screen_text(warning_mark, &disconnected_peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "disconnected", TIMEOUT));
    assert_eq!(fs::read(&source).unwrap(), b"contents");
    assert!(!destination.exists());

    tui.send(b"\r");
    let approved = safety.wait_for("proposal");
    safety.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": approved["request_id"],
        "decision": "safe",
    }));
    let (events, terminal) = finish_operation(&safety, &approved["operation_id"]);
    assert_terminal(&terminal, &approved, "committed");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["item"]["kind"], "rename");
    assert_eq!(events[0]["item"]["source"], native_path(&source));
    assert_eq!(
        events[0]["item"]["actual_destination"],
        native_path(&destination)
    );
    assert!(!source.exists());
    assert_eq!(fs::read(&destination).unwrap(), b"contents");
}

#[test]
fn batch_move_unable_to_check_dirty_descendant_keeps_every_item_for_safe_retry() {
    let fixture = Fixture::new();
    let mut safety = IpcClient::spawn(&fixture, "move-editor", &["preflight", "events"]);
    let ready = safety.ready();
    let peer = ready["connection_id"].as_str().unwrap().to_owned();
    let root = fixture.root().join("move-dirty");
    let source_directory = root.join("source");
    let destination_directory = root.join("destination");
    let moved_directory = source_directory.join("folder");
    let moved_file = source_directory.join("note");
    let dirty_descendant = moved_directory.join("dirty.txt");
    fs::create_dir_all(&moved_directory).unwrap();
    fs::create_dir_all(&destination_directory).unwrap();
    let landing = destination_directory.join("landing");
    fs::write(&landing, b"stay").unwrap();
    fs::write(&dirty_descendant, b"unsaved").unwrap();
    fs::write(&moved_file, b"other contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &source_directory);
    wait_for_tui_registration(&fixture, connection_number(&ready));
    assert!(tui.wait_for_screen_text(0, "folder", TIMEOUT));
    assert!(tui.wait_for_screen_text(0, "note", TIMEOUT));
    tui.send(b"\x01x");
    assert!(tui.wait_for_screen_text(0, "2 cut", TIMEOUT));
    tui.send(b"h");
    assert!(tui.wait_for_screen_text(0, "destination", TIMEOUT));
    tui.send(b"k");
    let entered_mark = tui.mark();
    tui.send(b"l");
    assert!(tui.wait_for_screen_text(entered_mark, "stay", TIMEOUT));
    tui.send(b"p");

    let proposal = safety.wait_for("proposal");
    assert_eq!(proposal["operation"], "move");
    let targets = proposal["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 2);
    let directory_target = targets
        .iter()
        .find(|target| target["source"] == native_path(&moved_directory))
        .unwrap();
    assert_eq!(directory_target["subtree"], true);
    assert_eq!(
        directory_target["proposed_destination"],
        native_path(&destination_directory.join("folder"))
    );
    let file_target = targets
        .iter()
        .find(|target| target["source"] == native_path(&moved_file))
        .unwrap();
    assert_eq!(file_target["subtree"], false);
    assert_eq!(
        file_target["proposed_destination"],
        native_path(&destination_directory.join("note"))
    );
    assert!(dirty_descendant.is_file());
    assert_eq!(fs::read(&moved_file).unwrap(), b"other contents");
    assert!(!destination_directory.join("folder").exists());
    assert!(!destination_directory.join("note").exists());

    let warning_mark = tui.mark();
    reply(
        &mut safety,
        &proposal,
        "unable_to_check",
        &dirty_descendant,
        "dirty descendant",
    );
    let (events, terminal) = finish_operation(&safety, &proposal["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &proposal, "aborted");
    let terminal_reason = terminal["reason"].as_str().unwrap();
    assert!(terminal_reason.contains(&peer));
    assert!(terminal_reason.contains(&dirty_descendant.display().to_string()));
    assert!(terminal_reason.contains("dirty descendant"));
    assert!(tui.wait_for_screen_text(warning_mark, &peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "dirty.txt", TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "dirty descendant", TIMEOUT));
    assert!(dirty_descendant.is_file());
    assert_eq!(fs::read(&moved_file).unwrap(), b"other contents");
    assert!(!destination_directory.join("folder").exists());
    assert!(!destination_directory.join("note").exists());

    tui.send(b"p");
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
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| {
        event["operation_id"] == retry["operation_id"] && event["item"]["kind"] == "move"
    }));
    assert!(!moved_directory.exists());
    assert!(!moved_file.exists());
    assert_eq!(
        fs::read(destination_directory.join("folder/dirty.txt")).unwrap(),
        b"unsaved"
    );
    assert_eq!(
        fs::read(destination_directory.join("note")).unwrap(),
        b"other contents"
    );
}

#[test]
fn known_move_peer_disconnect_aborts_the_batch_then_retry_commits() {
    let fixture = Fixture::new();
    fs::write(
        fixture.config(),
        "[coordination]\npreflight_timeout_ms = 4000\n",
    )
    .unwrap();
    let mut witness = IpcClient::spawn(&fixture, "move-witness", &["preflight", "events"]);
    witness.ready();
    let mut disconnecting = IpcClient::spawn(&fixture, "move-disconnecting", &["preflight"]);
    let disconnecting_ready = disconnecting.ready();
    let disconnected_peer = disconnecting_ready["connection_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = fixture.root().join("move-disconnect");
    let source_directory = root.join("source");
    let destination_directory = root.join("destination");
    fs::create_dir_all(&source_directory).unwrap();
    fs::create_dir_all(&destination_directory).unwrap();
    let landing = destination_directory.join("landing");
    fs::write(&landing, b"stay").unwrap();
    let first = source_directory.join("a");
    let second = source_directory.join("b");
    fs::write(&first, b"first").unwrap();
    fs::write(&second, b"second").unwrap();

    let mut tui = Tui::spawn(&fixture, &source_directory);
    wait_for_tui_registration(&fixture, connection_number(&disconnecting_ready));
    assert!(tui.wait_for_screen_text(0, "a", TIMEOUT));
    assert!(tui.wait_for_screen_text(0, "b", TIMEOUT));
    tui.send(b"\x01x");
    assert!(tui.wait_for_screen_text(0, "2 cut", TIMEOUT));
    tui.send(b"h");
    assert!(tui.wait_for_screen_text(0, "destination", TIMEOUT));
    tui.send(b"k");
    let entered_mark = tui.mark();
    tui.send(b"l");
    assert!(tui.wait_for_screen_text(entered_mark, "stay", TIMEOUT));
    tui.send(b"p");

    let witnessed = witness.wait_for("proposal");
    let abandoned = disconnecting.wait_for("proposal");
    assert_eq!(abandoned["request_id"], witnessed["request_id"]);
    let warning_mark = tui.mark();
    disconnecting.kill();
    let (events, terminal) = finish_operation(&witness, &witnessed["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &witnessed, "aborted");
    assert!(
        terminal["reason"]
            .as_str()
            .unwrap()
            .contains(&disconnected_peer)
    );
    assert!(
        terminal["reason"]
            .as_str()
            .unwrap()
            .contains("disconnected")
    );
    assert!(tui.wait_for_screen_text(warning_mark, &disconnected_peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "disconnected", TIMEOUT));
    assert_eq!(fs::read(&first).unwrap(), b"first");
    assert_eq!(fs::read(&second).unwrap(), b"second");
    assert!(!destination_directory.join("a").exists());
    assert!(!destination_directory.join("b").exists());

    tui.send(b"p");
    let retry = witness.wait_for("proposal");
    assert_ne!(retry["request_id"], witnessed["request_id"]);
    witness.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": retry["request_id"],
        "decision": "safe",
    }));
    let (events, terminal) = finish_operation(&witness, &retry["operation_id"]);
    assert_terminal(&terminal, &retry, "committed");
    assert_eq!(events.len(), 2);
    assert!(!first.exists());
    assert!(!second.exists());
    assert_eq!(fs::read(destination_directory.join("a")).unwrap(), b"first");
    assert_eq!(
        fs::read(destination_directory.join("b")).unwrap(),
        b"second"
    );
}

#[test]
fn bulk_rename_timeout_and_live_cancel_leave_the_batch_retryable() {
    let fixture = Fixture::new();
    let mut safety = IpcClient::spawn(&fixture, "bulk-rename-editor", &["preflight", "events"]);
    let ready = safety.ready();
    let peer = ready["connection_id"].as_str().unwrap().to_owned();
    let directory = fixture.root().join("bulk-rename");
    fs::create_dir_all(&directory).unwrap();
    let first = directory.join("a.txt");
    let second = directory.join("b.txt");
    let first_destination = directory.join("xa.txt");
    let second_destination = directory.join("yb.txt");
    fs::write(&first, b"first").unwrap();
    fs::write(&second, b"second").unwrap();

    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection_number(&ready));
    assert!(tui.wait_for_screen_text(0, "a.txt", TIMEOUT));
    assert!(tui.wait_for_screen_text(0, "b.txt", TIMEOUT));
    tui.send(b"\x01r");
    assert!(tui.wait_for_screen_text(0, "Rename 2 files", TIMEOUT));
    tui.send(b"x\x1b[B\x1b[Hy\r");

    let timed_out = safety.wait_for("proposal");
    assert_eq!(timed_out["operation"], "rename");
    assert_eq!(timed_out["targets"].as_array().unwrap().len(), 2);
    assert!(
        timed_out["targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|target| {
                target["source"] == native_path(&first)
                    && target["proposed_destination"] == native_path(&first_destination)
            })
    );
    assert!(
        timed_out["targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|target| {
                target["source"] == native_path(&second)
                    && target["proposed_destination"] == native_path(&second_destination)
            })
    );
    assert!(
        timed_out["targets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|target| target["subtree"] == false)
    );
    assert_eq!(fs::read(&first).unwrap(), b"first");
    assert_eq!(fs::read(&second).unwrap(), b"second");
    assert!(!first_destination.exists());
    assert!(!second_destination.exists());

    let warning_mark = tui.mark();
    let (events, terminal) = finish_operation(&safety, &timed_out["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &timed_out, "aborted");
    assert!(terminal["reason"].as_str().unwrap().contains(&peer));
    assert!(terminal["reason"].as_str().unwrap().contains("timed out"));
    assert!(tui.wait_for_screen_text(warning_mark, &peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "timed out", TIMEOUT));
    assert_eq!(fs::read(&first).unwrap(), b"first");
    assert_eq!(fs::read(&second).unwrap(), b"second");
    assert!(!first_destination.exists());
    assert!(!second_destination.exists());
    assert!(!fs::read_dir(&directory).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".elio-rename-")
    }));

    tui.send(b"\r");
    let cancelled = safety.wait_for("proposal");
    assert_ne!(cancelled["request_id"], timed_out["request_id"]);
    assert_eq!(cancelled["targets"], timed_out["targets"]);
    let cancel_mark = tui.mark();
    tui.send(b"\x1b");
    assert!(tui.wait_for_screen_text(
        cancel_mark,
        "Operation cancelled while checking other applications",
        TIMEOUT
    ));
    safety.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": cancelled["request_id"],
        "decision": "safe",
    }));
    let (events, terminal) = finish_operation(&safety, &cancelled["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &cancelled, "aborted");
    assert_eq!(terminal["reason"], "cancelled by user");
    assert_eq!(fs::read(&first).unwrap(), b"first");
    assert_eq!(fs::read(&second).unwrap(), b"second");
    assert!(!first_destination.exists());
    assert!(!second_destination.exists());

    tui.send(b"\r");
    let approved = safety.wait_for("proposal");
    assert_ne!(approved["request_id"], cancelled["request_id"]);
    assert_eq!(approved["targets"], timed_out["targets"]);
    safety.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": approved["request_id"],
        "decision": "safe",
    }));
    let (events, terminal) = finish_operation(&safety, &approved["operation_id"]);
    assert_terminal(&terminal, &approved, "committed");
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| {
        event["operation_id"] == approved["operation_id"] && event["item"]["kind"] == "rename"
    }));
    assert!(!first.exists());
    assert!(!second.exists());
    assert_eq!(fs::read(&first_destination).unwrap(), b"first");
    assert_eq!(fs::read(&second_destination).unwrap(), b"second");
    assert!(!fs::read_dir(&directory).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".elio-rename-")
    }));
}

#[test]
fn batch_move_unsafe_then_timeout_keeps_every_item_for_safe_retry() {
    let fixture = Fixture::new();
    let mut safety = IpcClient::spawn(&fixture, "move-unsafe", &["preflight", "events"]);
    let ready = safety.ready();
    let peer = ready["connection_id"].as_str().unwrap().to_owned();
    let root = fixture.root().join("move-unsafe-timeout");
    let source_directory = root.join("source");
    let destination_directory = root.join("destination");
    fs::create_dir_all(&source_directory).unwrap();
    fs::create_dir_all(&destination_directory).unwrap();
    fs::write(destination_directory.join("landing"), b"stay").unwrap();
    let first = source_directory.join("first");
    let second = source_directory.join("second");
    fs::write(&first, b"first contents").unwrap();
    fs::write(&second, b"second contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &source_directory);
    wait_for_tui_registration(&fixture, connection_number(&ready));
    assert!(tui.wait_for_screen_text(0, "first", TIMEOUT));
    assert!(tui.wait_for_screen_text(0, "second", TIMEOUT));
    tui.send(b"\x01x");
    assert!(tui.wait_for_screen_text(0, "2 cut", TIMEOUT));
    tui.send(b"h");
    assert!(tui.wait_for_screen_text(0, "destination", TIMEOUT));
    tui.send(b"k");
    let entered_mark = tui.mark();
    tui.send(b"l");
    assert!(tui.wait_for_screen_text(entered_mark, "stay", TIMEOUT));
    tui.send(b"p");

    let unsafe_proposal = safety.wait_for("proposal");
    assert_eq!(unsafe_proposal["operation"], "move");
    assert_eq!(unsafe_proposal["targets"].as_array().unwrap().len(), 2);
    let warning_mark = tui.mark();
    reply(
        &mut safety,
        &unsafe_proposal,
        "unsafe",
        &second,
        "unsaved move target",
    );
    let (events, terminal) = finish_operation(&safety, &unsafe_proposal["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &unsafe_proposal, "aborted");
    let reason = terminal["reason"].as_str().unwrap();
    assert!(reason.contains(&peer));
    assert!(reason.contains(&second.display().to_string()));
    assert!(reason.contains("unsaved move target"));
    assert!(tui.wait_for_screen_text(warning_mark, &peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "second", TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "unsaved move target", TIMEOUT));
    assert_eq!(fs::read(&first).unwrap(), b"first contents");
    assert_eq!(fs::read(&second).unwrap(), b"second contents");
    assert!(!destination_directory.join("first").exists());
    assert!(!destination_directory.join("second").exists());

    tui.send(b"p");
    let timed_out = safety.wait_for("proposal");
    assert_ne!(timed_out["request_id"], unsafe_proposal["request_id"]);
    assert_eq!(timed_out["targets"], unsafe_proposal["targets"]);
    let warning_mark = tui.mark();
    let (events, terminal) = finish_operation(&safety, &timed_out["operation_id"]);
    assert!(events.is_empty());
    assert_terminal(&terminal, &timed_out, "aborted");
    assert!(terminal["reason"].as_str().unwrap().contains(&peer));
    assert!(terminal["reason"].as_str().unwrap().contains("timed out"));
    assert!(tui.wait_for_screen_text(warning_mark, &peer, TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "timed out", TIMEOUT));
    assert_eq!(fs::read(&first).unwrap(), b"first contents");
    assert_eq!(fs::read(&second).unwrap(), b"second contents");
    assert!(!destination_directory.join("first").exists());
    assert!(!destination_directory.join("second").exists());

    tui.send(b"p");
    let approved = safety.wait_for("proposal");
    safety.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": approved["request_id"],
        "decision": "safe",
    }));
    let (events, terminal) = finish_operation(&safety, &approved["operation_id"]);
    assert_terminal(&terminal, &approved, "committed");
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| {
        event["operation_id"] == approved["operation_id"] && event["item"]["kind"] == "move"
    }));
    assert!(!first.exists());
    assert!(!second.exists());
    assert_eq!(
        fs::read(destination_directory.join("first")).unwrap(),
        b"first contents"
    );
    assert_eq!(
        fs::read(destination_directory.join("second")).unwrap(),
        b"second contents"
    );
}

#[test]
fn move_with_no_safety_peer_commits_and_reports_one_correlated_outcome() {
    let fixture = Fixture::new();
    let observer = IpcClient::spawn(&fixture, "move-events", &["events"]);
    let ready = observer.ready();
    let root = fixture.root().join("move-no-peer");
    let source_directory = root.join("source");
    let destination_directory = root.join("destination");
    fs::create_dir_all(&source_directory).unwrap();
    fs::create_dir_all(&destination_directory).unwrap();
    fs::write(destination_directory.join("landing"), b"stay").unwrap();
    let source = source_directory.join("solo");
    let destination = destination_directory.join("solo");
    fs::write(&source, b"contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &source_directory);
    wait_for_tui_registration(&fixture, connection_number(&ready));
    assert!(tui.wait_for_screen_text(0, "solo", TIMEOUT));
    cut_current_into_destination(&mut tui);

    let event = observer.wait_for("verified_event");
    let terminal = observer.wait_for("terminal_outcome");
    assert_eq!(terminal["status"], "committed");
    assert_eq!(terminal["origin_id"], event["origin_id"]);
    assert_eq!(terminal["operation_id"], event["operation_id"]);
    assert_eq!(event["item"]["kind"], "move");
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
fn move_warns_and_remains_usable_when_discovery_is_unavailable() {
    let fixture = Fixture::new();
    fs::remove_dir_all(fixture.runtime()).unwrap();
    fs::write(fixture.runtime(), b"not a directory").unwrap();
    let root = fixture.root().join("move-unavailable");
    let source_directory = root.join("source");
    let destination_directory = root.join("destination");
    fs::create_dir_all(&source_directory).unwrap();
    fs::create_dir_all(&destination_directory).unwrap();
    fs::write(destination_directory.join("landing"), b"stay").unwrap();
    let source = source_directory.join("local");
    let destination = destination_directory.join("local");
    fs::write(&source, b"contents").unwrap();

    let mut tui = Tui::spawn(&fixture, &source_directory);
    assert!(tui.wait_for_screen_text(0, "local", TIMEOUT));
    let warning_mark = tui.mark();
    cut_current_into_destination(&mut tui);

    assert!(tui.wait_for_screen_text(warning_mark, "Coordination unavailable", TIMEOUT));
    assert!(tui.wait_for_screen_text(warning_mark, "were not checked", TIMEOUT));
    wait_for_path(&destination);
    assert!(!source.exists());
    assert_eq!(fs::read(&destination).unwrap(), b"contents");
}
