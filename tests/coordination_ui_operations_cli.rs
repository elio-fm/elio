#![cfg(any(unix, windows))]

mod support;

use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, Instant},
};
use support::{
    coordination::{Fixture, IpcClient},
    terminal::{Tui, connection_number, finish_operation, native_path, wait_for_tui_registration},
};

const TIMEOUT: Duration = Duration::from_secs(5);
const CONVERGENCE_TIMEOUT: Duration = Duration::from_secs(1);

fn approve(client: &mut IpcClient, proposal: &Value) {
    client.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": "safe",
    }));
}

fn assert_visible_within(tui: &Tui, mark: usize, text: &str, started: Instant, failure: &str) {
    let remaining = CONVERGENCE_TIMEOUT.saturating_sub(started.elapsed());
    assert!(
        !remaining.is_zero() && tui.wait_for_screen_text(mark, text, remaining),
        "{failure}"
    );
}

fn assert_committed_operation(proposal: &Value, events: &[Value], terminal: &Value) {
    for event in events {
        assert_eq!(event["origin_id"], proposal["origin_id"]);
        assert_eq!(event["operation_id"], proposal["operation_id"]);
    }
    assert_eq!(terminal["origin_id"], proposal["origin_id"]);
    assert_eq!(terminal["operation_id"], proposal["operation_id"]);
    assert_eq!(terminal["request_id"], proposal["request_id"]);
    assert_eq!(terminal["status"], "committed");
}

#[test]
fn cut_paste_move_relocates_a_parked_subtree_tab_and_publishes_one_directory_event() {
    let fixture = Fixture::new();
    fs::write(
        fixture.config(),
        "[coordination]\npreflight_timeout_ms = 1000\n[keys]\nnew_tab = \"t\"\nswitch_tab_1 = \"1\"\n",
    )
    .unwrap();
    let mut observer = IpcClient::spawn(&fixture, "ui-move-observer", &["preflight", "events"]);
    let mut last_connection = connection_number(&observer.ready());
    let workspace = fixture.root().join("move-workspace");
    let source = workspace.join("a-moved-directory");
    let parked = source.join("parked-subdirectory");
    let parked_file = parked.join("parked-file.txt");
    let source_marker = source.join("source-level-marker.txt");
    let destination_directory = workspace.join("z-destination-xxxxxxxx-moved-parent");
    let actual_destination = destination_directory.join("a-moved-directory");
    let destination_marker = destination_directory.join("destination-marker.txt");
    fs::create_dir_all(&parked).unwrap();
    fs::write(&parked_file, b"parked tab contents").unwrap();
    fs::write(&source_marker, b"source").unwrap();

    let mut first = Tui::spawn(&fixture, &workspace);
    last_connection = wait_for_tui_registration(&fixture, last_connection);
    assert!(first.wait_for_screen_text(0, "a-moved-directory", TIMEOUT));
    let first_preview_mark = first.mark();
    first.send(b"V");
    assert!(
        first.wait_for_screen_text(first_preview_mark, "a-moved-directory", TIMEOUT),
        "first UI did not close its preview pane"
    );
    let cut_mark = first.mark();
    first.send(b"x");
    assert!(
        first.wait_for_screen_text(cut_mark, "1 cut", TIMEOUT),
        "keyboard cut did not retain the directory"
    );

    let destination_appearance_mark = first.mark();
    fs::create_dir_all(&destination_directory).unwrap();
    fs::write(&destination_marker, b"destination").unwrap();
    assert!(
        first.wait_for_screen_text(destination_appearance_mark, "z-destination", TIMEOUT),
        "first UI did not observe the newly created destination"
    );
    let mut second = Tui::spawn(&fixture, &parked);
    wait_for_tui_registration(&fixture, last_connection);
    assert!(second.wait_for_screen_text(0, "parked-file.txt", TIMEOUT));
    let second_preview_mark = second.mark();
    second.send(b"V");
    assert!(
        second.wait_for_screen_text(second_preview_mark, "parked-file.txt", TIMEOUT),
        "second UI did not close its preview pane"
    );

    let new_tab_mark = second.mark();
    second.send(b"t");
    assert!(
        second.wait_for_screen_text(new_tab_mark, "parked-file.txt", TIMEOUT),
        "second UI did not open a second tab at the parked directory"
    );
    let source_mark = second.mark();
    second.send(b"\x7f");
    assert!(
        second.wait_for_screen_text(source_mark, "source-level-marker.txt", TIMEOUT),
        "second UI did not navigate the new tab to the moved directory"
    );
    let root_mark = second.mark();
    second.send(b"\x7f");
    assert!(
        second.wait_for_screen_text(root_mark, "z-destination", TIMEOUT),
        "second UI did not navigate its active tab to the workspace"
    );
    let destination_mark = second.mark();
    second.send(b"j\r");
    assert!(
        second.wait_for_screen_text(destination_mark, "destination-marker.txt", TIMEOUT),
        "second UI did not park its active tab at the move destination"
    );

    let first_destination_mark = first.mark();
    first.send(b"\x1b[Hj\r");
    assert!(
        first.wait_for_screen_text(first_destination_mark, "destination-marker.txt", TIMEOUT),
        "first UI did not enter the move destination"
    );

    let active_destination_mark = second.mark();
    let preflight_mark = first.mark();
    first.send(b"p");
    assert!(
        first.wait_for_screen_text(preflight_mark, "Checking other applications", TIMEOUT),
        "keyboard paste did not reach coordinated preflight"
    );
    let proposal = observer.wait_for("proposal");
    assert_eq!(proposal["operation"], "move");
    let targets = proposal["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["source"], native_path(&source));
    assert_eq!(
        targets[0]["proposed_destination"],
        native_path(&actual_destination)
    );
    assert_eq!(targets[0]["subtree"], true);
    let started = Instant::now();
    approve(&mut observer, &proposal);

    assert_visible_within(
        &second,
        active_destination_mark,
        "a-moved-directory",
        started,
        "second UI did not render the moved directory within one second",
    );
    let parked_tab_mark = second.mark();
    second.send(b"1");
    assert_visible_within(
        &second,
        parked_tab_mark,
        "moved-parent",
        started,
        "relocated tab did not render its destination parent within one second",
    );
    assert_visible_within(
        &second,
        parked_tab_mark,
        "parked-file.txt",
        started,
        "inactive tab beneath the moved directory was not relocated within one second",
    );

    let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);
    assert_eq!(
        events.len(),
        1,
        "moving one directory must not publish child-by-child events; terminal={terminal}"
    );
    let event = &events[0];
    assert_eq!(event["item"]["kind"], "move");
    assert_eq!(event["item"]["source"], native_path(&source));
    assert_eq!(
        event["item"]["actual_destination"],
        native_path(&actual_destination)
    );
    assert_eq!(event["item"]["subtree"], true);
    assert_committed_operation(&proposal, &events, &terminal);
    assert!(!source.exists());
    assert!(
        actual_destination
            .join("parked-subdirectory/parked-file.txt")
            .is_file()
    );
}

#[test]
fn bulk_rename_converges_with_only_settled_source_and_destination_events() {
    let fixture = Fixture::new();
    let mut observer = IpcClient::spawn(
        &fixture,
        "ui-bulk-rename-observer",
        &["preflight", "events"],
    );
    let mut last_connection = connection_number(&observer.ready());
    let directory = fixture.root().join("bulk-rename-workspace");
    fs::create_dir_all(&directory).unwrap();
    let first_source = directory.join("a-original.txt");
    let second_source = directory.join("b-original.txt");
    let first_destination = directory.join("xa-original.txt");
    let second_destination = directory.join("yb-original.txt");
    fs::write(&first_source, b"first").unwrap();
    fs::write(&second_source, b"second").unwrap();

    let mut first = Tui::spawn(&fixture, &directory);
    last_connection = wait_for_tui_registration(&fixture, last_connection);
    let second = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, last_connection);
    assert!(first.wait_for_screen_text(0, "a-original.txt", TIMEOUT));
    assert!(second.wait_for_screen_text(0, "b-original.txt", TIMEOUT));

    let prompt_mark = first.mark();
    first.send(b"\x01r");
    assert!(
        first.wait_for_screen_text(prompt_mark, "Rename 2 files", TIMEOUT),
        "keyboard selection did not open bulk rename"
    );
    first.send(b"x\x1b[B\x1b[Hy");
    let second_mark = second.mark();
    first.send(b"\r");
    let proposal = observer.wait_for("proposal");
    assert_eq!(proposal["operation"], "rename");
    let targets = proposal["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 2);
    for (source, destination) in [
        (&first_source, &first_destination),
        (&second_source, &second_destination),
    ] {
        let target = targets
            .iter()
            .find(|target| target["source"] == native_path(source))
            .unwrap_or_else(|| panic!("bulk proposal omitted {}", source.display()));
        assert_eq!(
            target["proposed_destination"],
            native_path(destination),
            "bulk proposal did not use the final destination"
        );
        assert_eq!(target["subtree"], false);
    }
    let started = Instant::now();
    approve(&mut observer, &proposal);

    assert_visible_within(
        &second,
        second_mark,
        "xa-original.txt",
        started,
        "second UI did not render the first bulk rename within one second",
    );
    assert_visible_within(
        &second,
        second_mark,
        "yb-original.txt",
        started,
        "second UI did not render the second bulk rename within one second",
    );

    let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);
    assert_eq!(
        events.len(),
        2,
        "bulk rename must publish one event per settled file"
    );
    for (source, destination) in [
        (&first_source, &first_destination),
        (&second_source, &second_destination),
    ] {
        let event = events
            .iter()
            .find(|event| event["item"]["source"] == native_path(source))
            .unwrap_or_else(|| panic!("bulk events omitted {}", source.display()));
        assert_eq!(event["item"]["kind"], "rename");
        assert_eq!(
            event["item"]["actual_destination"],
            native_path(destination),
            "bulk event exposed a staging or fabricated destination"
        );
        assert_eq!(event["item"]["subtree"], false);
    }
    assert_committed_operation(&proposal, &events, &terminal);
    assert!(!first_source.exists());
    assert!(!second_source.exists());
    assert_eq!(fs::read(first_destination).unwrap(), b"first");
    assert_eq!(fs::read(second_destination).unwrap(), b"second");
}

fn assert_directory_removal_converges(operation: &str, input: &[u8], source_name: &str) {
    let fixture = Fixture::new();
    let mut observer = IpcClient::spawn(
        &fixture,
        &format!("ui-{operation}-observer"),
        &["preflight", "events"],
    );
    let mut last_connection = connection_number(&observer.ready());
    let directory = fixture.root().join(format!("{operation}-workspace"));
    let source = directory.join(source_name);
    let descendant = source.join("nested/descendant.txt");
    let parent_marker = directory.join("remaining-parent-marker.txt");
    fs::create_dir_all(descendant.parent().unwrap()).unwrap();
    fs::write(&descendant, b"descendant").unwrap();
    fs::write(&parent_marker, b"remaining").unwrap();

    let mut first = Tui::spawn(&fixture, &directory);
    last_connection = wait_for_tui_registration(&fixture, last_connection);
    let second = Tui::spawn(&fixture, descendant.parent().unwrap());
    wait_for_tui_registration(&fixture, last_connection);
    assert!(first.wait_for_screen_text(0, source_name, TIMEOUT));
    assert!(second.wait_for_screen_text(0, "descendant.txt", TIMEOUT));

    let second_mark = second.mark();
    first.send(input);
    let proposal = observer.wait_for("proposal");
    assert_eq!(proposal["operation"], operation);
    let targets = proposal["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["source"], native_path(&source));
    assert!(targets[0]["proposed_destination"].is_null());
    assert_eq!(targets[0]["subtree"], true);
    let started = Instant::now();
    approve(&mut observer, &proposal);

    let remaining = CONVERGENCE_TIMEOUT.saturating_sub(started.elapsed());
    let converged = !remaining.is_zero()
        && second.wait_for_screen_text(second_mark, "remaining-parent-marker.txt", remaining);
    let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);
    #[cfg(windows)]
    if operation == "trash" && terminal["status"] == "uncertain" {
        assert!(!converged, "peer navigated away despite failed OS trash");
        assert!(events.is_empty(), "failed trash published a verified event");
        assert!(source.exists(), "uncertain trash removed its source");
        return;
    }
    assert!(
        converged,
        "second UI did not escape the removed subtree within one second; terminal={terminal}; source_exists={}",
        source.exists()
    );
    assert_eq!(
        events.len(),
        1,
        "{operation} of one directory must not publish child-by-child events"
    );
    let event = &events[0];
    assert_eq!(event["item"]["kind"], operation);
    assert_eq!(event["item"]["source"], native_path(&source));
    assert_eq!(event["item"]["subtree"], true);
    if operation == "trash" {
        #[cfg(target_os = "macos")]
        if !event["item"]["actual_destination"].is_null() {
            let expected = fixture
                .root()
                .join("home/.Trash")
                .join(source.file_name().unwrap());
            assert_eq!(
                event["item"]["actual_destination"],
                native_path(&expected),
                "trash event fabricated a destination instead of reporting the correlated entry"
            );
        }
        #[cfg(not(target_os = "macos"))]
        assert!(
            event["item"]["actual_destination"].is_null(),
            "a backend without destination correlation must not invent one"
        );
    } else {
        assert!(
            event["item"]["actual_destination"].is_null(),
            "permanent delete must not publish a destination"
        );
    }
    assert_committed_operation(&proposal, &events, &terminal);
    assert!(!source.exists());
}

#[cfg(not(windows))]
#[test]
fn os_trash_converges_from_one_subtree_event_without_a_fabricated_destination() {
    assert_directory_removal_converges("trash", b"d\r", "a-trashed-directory");
}

#[cfg(windows)]
#[test]
fn os_trash_with_open_peer_either_converges_or_preserves_its_source() {
    assert_directory_removal_converges("trash", b"d\r", "a-trashed-directory");
}

#[cfg(windows)]
#[test]
fn os_trash_commits_and_updates_a_peer_watching_the_parent() {
    let fixture = Fixture::new();
    let mut observer =
        IpcClient::spawn(&fixture, "trash-parent-observer", &["preflight", "events"]);
    let mut connection = connection_number(&observer.ready());
    let directory = fixture.root().join("trash-parent");
    let source = directory.join("a-trashable-directory");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("file.txt"), b"contents").unwrap();
    fs::write(directory.join("remaining.txt"), b"stay").unwrap();

    let mut first = Tui::spawn(&fixture, &directory);
    connection = wait_for_tui_registration(&fixture, connection);
    let second = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);
    assert!(first.wait_for_screen_text(0, "a-trashable-directory", TIMEOUT));
    assert!(second.wait_for_screen_text(0, "a-trashable-directory", TIMEOUT));

    first.send(b"d\r");
    let proposal = observer.wait_for("proposal");
    assert_eq!(proposal["operation"], "trash");
    let deadline = Instant::now() + CONVERGENCE_TIMEOUT;
    approve(&mut observer, &proposal);
    while second.screen_contains("a-trashable-directory") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        Instant::now() < deadline && !second.screen_contains("a-trashable-directory"),
        "peer still lists the committed trash source after one second"
    );
    let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);
    assert_committed_operation(&proposal, &events, &terminal);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["item"]["source"], native_path(&source));
    assert_eq!(events[0]["item"]["subtree"], true);
    assert!(!source.exists());
}

#[test]
fn permanent_delete_converges_from_exactly_one_subtree_event() {
    assert_directory_removal_converges(
        "permanent_delete",
        b"D\r",
        "a-permanently-deleted-directory",
    );
}
