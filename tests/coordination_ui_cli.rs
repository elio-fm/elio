#![cfg(any(unix, windows))]

mod support;

use serde_json::json;
use std::{
    fs,
    sync::mpsc,
    time::{Duration, Instant},
};
use support::{
    coordination::{Fixture, IpcClient},
    terminal::{Tui, connection_number, finish_operation, native_path, wait_for_tui_registration},
};

const TIMEOUT: Duration = Duration::from_secs(5);
const CONVERGENCE_TIMEOUT: Duration = Duration::from_secs(1);

fn assert_no_verified_event(client: &IpcClient, duration: Duration) {
    let deadline = Instant::now() + duration;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        match client.recv_timeout(remaining) {
            Ok(frame) => assert_ne!(
                frame["type"], "verified_event",
                "external filesystem write emitted a semantic event: {frame}"
            ),
            Err(mpsc::RecvTimeoutError::Timeout) => return,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("coordination helper exited while checking for events")
            }
        }
    }
}

#[test]
fn two_uis_converge_after_keyboard_rename_and_notify_only_write() {
    let fixture = Fixture::new();
    let mut observer = IpcClient::spawn(&fixture, "ui-rename-observer", &["preflight", "events"]);
    let mut last_connection = connection_number(&observer.ready());
    let directory = fixture.root().join("shared");
    fs::create_dir_all(&directory).unwrap();
    let old_name = "before";
    let new_name = "after-rename";
    let source = directory.join(old_name);
    let destination = directory.join(new_name);
    fs::write(&source, b"contents").unwrap();

    let mut first = Tui::spawn(&fixture, &directory);
    last_connection = wait_for_tui_registration(&fixture, last_connection);
    let second = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, last_connection);
    assert!(first.wait_for_screen_text(0, old_name, TIMEOUT));
    assert!(second.wait_for_screen_text(0, old_name, TIMEOUT));

    let prompt_mark = first.mark();
    first.send(b"r");
    assert!(
        first.wait_for_screen_text(prompt_mark, "Rename \"before\"", TIMEOUT),
        "keyboard rename did not open the rename UI"
    );

    let second_mark = second.mark();
    first.send(b"\x7f\x7f\x7f\x7f\x7f\x7fafter-rename\r");
    let proposal = observer.wait_for("proposal");
    assert_eq!(proposal["operation"], "rename");
    assert_eq!(proposal["targets"].as_array().unwrap().len(), 1);
    assert_eq!(proposal["targets"][0]["source"], native_path(&source));
    assert_eq!(
        proposal["targets"][0]["proposed_destination"],
        native_path(&destination)
    );
    observer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": "safe",
    }));
    let started = Instant::now();

    let remaining = CONVERGENCE_TIMEOUT.saturating_sub(started.elapsed());
    assert!(
        !remaining.is_zero() && second.wait_for_screen_text(second_mark, new_name, remaining),
        "second UI did not visibly render the coordinated rename within one second"
    );

    let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);
    assert_eq!(events.len(), 1, "rename must publish exactly one event");
    let event = &events[0];
    assert_eq!(event["origin_id"], proposal["origin_id"]);
    assert_eq!(event["operation_id"], proposal["operation_id"]);
    assert_eq!(event["item"]["kind"], "rename");
    assert_eq!(event["item"]["source"], native_path(&source));
    assert_eq!(
        event["item"]["actual_destination"],
        native_path(&destination)
    );
    assert_eq!(event["item"]["subtree"], false);
    assert_eq!(terminal["request_id"], proposal["request_id"]);
    assert_eq!(terminal["status"], "committed");
    assert!(!source.exists());
    assert!(destination.is_file());

    let notify_name = "notify-only-entry";
    let notify_mark = second.mark();
    let notify_started = Instant::now();
    fs::write(directory.join(notify_name), b"external").unwrap();
    assert!(
        second.wait_for_screen_text(notify_mark, notify_name, CONVERGENCE_TIMEOUT),
        "second UI did not refresh an unrelated external write via notify within one second"
    );
    assert!(notify_started.elapsed() <= CONVERGENCE_TIMEOUT);
    assert_no_verified_event(&observer, Duration::from_millis(200));
}
