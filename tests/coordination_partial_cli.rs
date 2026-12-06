#![cfg(any(unix, windows))]

mod support;

use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use support::{
    coordination::{Fixture, IpcClient},
    terminal::{Tui, connection_number, finish_operation, native_path, wait_for_tui_registration},
};

#[cfg(target_os = "macos")]
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_os = "macos"))]
const TIMEOUT: Duration = Duration::from_secs(5);

fn approve(client: &mut IpcClient, proposal: &Value) {
    client.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": "safe",
    }));
}

fn begin_parent_move(tui: &mut Tui, observer: &IpcClient, count: usize) -> Value {
    tui.send(b"\x01x");
    assert!(tui.wait_for_screen_text(0, &format!("{count} cut"), TIMEOUT));
    let mark = tui.mark();
    tui.send(b"h");
    assert!(tui.wait_for_screen_text(mark, "inside-destination", TIMEOUT));
    std::thread::sleep(Duration::from_millis(100));
    tui.send(b"p");
    observer.wait_for("proposal")
}

#[test]
fn approved_move_keeps_an_unapproved_collision_after_an_earlier_success() {
    let fixture = Fixture::new();
    let mut observer =
        IpcClient::spawn(&fixture, "partial-move-observer", &["preflight", "events"]);
    let connection = connection_number(&observer.ready());
    let workspace = fixture.root().join("collision-workspace");
    let source_dir = workspace.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(workspace.join("inside-destination"), b"marker").unwrap();
    let first = source_dir.join("a.txt");
    let second = source_dir.join("b.txt");
    let first_destination = workspace.join("a.txt");
    let collision = workspace.join("b.txt");
    fs::write(&first, b"first").unwrap();
    fs::write(&second, b"second").unwrap();

    let mut tui = Tui::spawn(&fixture, &source_dir);
    wait_for_tui_registration(&fixture, connection);
    assert!(tui.wait_for_screen_text(0, "a.txt", TIMEOUT));
    assert!(tui.wait_for_screen_text(0, "b.txt", TIMEOUT));

    let proposal = begin_parent_move(&mut tui, &observer, 2);
    assert_eq!(proposal["operation"], "move");
    assert_eq!(proposal["targets"].as_array().unwrap().len(), 2);
    assert_eq!(proposal["targets"][0]["source"], native_path(&first));
    assert_eq!(
        proposal["targets"][0]["proposed_destination"],
        native_path(&first_destination)
    );
    assert_eq!(proposal["targets"][1]["source"], native_path(&second));
    assert_eq!(
        proposal["targets"][1]["proposed_destination"],
        native_path(&collision)
    );

    fs::write(&collision, b"unapproved").unwrap();
    let mark = tui.mark();
    approve(&mut observer, &proposal);
    let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);

    assert_eq!(terminal["status"], "partial", "{terminal}");
    assert_eq!(events.len(), 1, "only the settled first move is verified");
    assert_eq!(events[0]["item"]["kind"], "move");
    assert_eq!(events[0]["item"]["source"], native_path(&first));
    assert_eq!(
        events[0]["item"]["actual_destination"],
        native_path(&first_destination)
    );
    assert!(!first.exists());
    assert_eq!(fs::read(&first_destination).unwrap(), b"first");
    assert_eq!(fs::read(&second).unwrap(), b"second");
    assert_eq!(fs::read(&collision).unwrap(), b"unapproved");
    assert!(!workspace.join("b_1.txt").exists());
    assert!(tui.wait_for_screen_text(mark, "destination changed after approval", TIMEOUT));
}

#[cfg(unix)]
struct RestorePermissions(PathBuf);

#[cfg(unix)]
impl Drop for RestorePermissions {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;

        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
    }
}

struct RemoveDirectory(PathBuf);

impl Drop for RemoveDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn copied_but_unremoved_cross_device_move_reconciles_both_roots_without_an_event() {
    use std::os::unix::{fs::MetadataExt as _, fs::PermissionsExt as _};

    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root bypasses the source-directory permission failure");
        return;
    }

    let fixture = Fixture::new();
    let destination_dir = fixture.root().join("home");
    fs::write(destination_dir.join("inside-destination"), b"marker").unwrap();
    let backing = Path::new("/dev/shm").join(format!(
        "elio-partial-{}",
        fixture.root().file_name().unwrap().to_string_lossy()
    ));
    let Err(error) = fs::create_dir(&backing) else {
        let _cleanup = RemoveDirectory(backing.clone());
        if fs::metadata(&destination_dir).unwrap().dev() == fs::metadata(&backing).unwrap().dev() {
            eprintln!("skipped: /dev/shm is not a separate filesystem");
            return;
        }
        let source_dir = backing.clone();
        let source = source_dir.join("payload");
        let destination = destination_dir.join("payload");
        fs::write(&source, b"copy survives").unwrap();

        let mut observer =
            IpcClient::spawn(&fixture, "cross-device-observer", &["preflight", "events"]);
        let connection = connection_number(&observer.ready());
        let mut tui = Tui::spawn(&fixture, &source_dir);
        wait_for_tui_registration(&fixture, connection);
        assert!(tui.wait_for_screen_text(0, "payload", TIMEOUT));

        tui.send(b"\x01x");
        assert!(tui.wait_for_screen_text(0, "1 cut", TIMEOUT));
        tui.send(b"g");
        let goto_mark = tui.mark();
        assert!(tui.wait_for_screen_text(goto_mark, "Go to", TIMEOUT));
        tui.send(b"h");
        assert!(tui.wait_for_screen_text(goto_mark, "inside-destination", TIMEOUT));
        std::thread::sleep(Duration::from_millis(100));
        tui.send(b"p");
        let proposal = observer.wait_for("proposal");
        assert_eq!(proposal["targets"][0]["source"], native_path(&source));
        assert_eq!(
            proposal["targets"][0]["proposed_destination"],
            native_path(&destination)
        );

        let _restore = RestorePermissions(source_dir.clone());
        fs::set_permissions(&source_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let mark = tui.mark();
        approve(&mut observer, &proposal);
        let reconciliation = observer.wait_for("reconciliation");
        assert_eq!(reconciliation["reason"]["kind"], "uncertain_outcome");
        assert_eq!(
            reconciliation["reason"]["operation_id"],
            proposal["operation_id"]
        );
        assert_eq!(
            reconciliation["roots"],
            Value::Array(vec![
                native_path(&source_dir),
                native_path(&destination_dir)
            ])
        );
        let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);

        assert!(events.is_empty(), "copied-only is not a verified move");
        assert_eq!(terminal["status"], "uncertain", "{terminal}");
        assert_eq!(fs::read(&source).unwrap(), b"copy survives");
        assert_eq!(fs::read(&destination).unwrap(), b"copy survives");
        assert!(tui.wait_for_screen_text(mark, "copied but source could not be removed", TIMEOUT));
        return;
    };

    eprintln!("skipped: /dev/shm is unavailable: {error}");
}

#[cfg(target_os = "linux")]
#[test]
fn failed_os_trash_publishes_reconciliation_instead_of_a_stable_item() {
    use std::os::unix::fs::PermissionsExt as _;

    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root bypasses the trash-directory permission failure");
        return;
    }

    let fixture = Fixture::new();
    let directory = fixture.root().join("uncertain-trash");
    fs::create_dir(&directory).unwrap();
    let source = directory.join("keep");
    fs::write(&source, b"not definitely trashed").unwrap();
    let mut observer = IpcClient::spawn(
        &fixture,
        "uncertain-trash-observer",
        &["preflight", "events"],
    );
    let connection = connection_number(&observer.ready());
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);
    assert!(tui.wait_for_screen_text(0, "keep", TIMEOUT));

    tui.send(b"d\r");
    let proposal = observer.wait_for("proposal");
    assert_eq!(proposal["operation"], "trash");
    assert_eq!(proposal["targets"][0]["source"], native_path(&source));

    let data = fixture.root().join("data");
    let home = fixture.root().join("home");
    let _restore_data = RestorePermissions(data.clone());
    let _restore_home = RestorePermissions(home.clone());
    fs::set_permissions(&data, fs::Permissions::from_mode(0o500)).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o500)).unwrap();
    let mark = tui.mark();
    approve(&mut observer, &proposal);

    let reconciliation = observer.wait_for("reconciliation");
    assert_eq!(reconciliation["reason"]["kind"], "uncertain_outcome");
    assert_eq!(
        reconciliation["reason"]["operation_id"],
        proposal["operation_id"]
    );
    assert_eq!(
        reconciliation["roots"],
        Value::Array(vec![native_path(&source)])
    );
    let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);

    assert!(events.is_empty(), "failed trash is not a verified removal");
    assert_eq!(terminal["status"], "uncertain", "{terminal}");
    assert_eq!(fs::read(&source).unwrap(), b"not definitely trashed");
    assert!(tui.wait_for_screen_text(mark, "Could not trash", TIMEOUT));
}

#[cfg(unix)]
fn make_tree_writable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                make_tree_writable(&entry.path());
            }
        }
    }
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(unix)]
struct RestoreTreePermissions(PathBuf);

#[cfg(unix)]
impl Drop for RestoreTreePermissions {
    fn drop(&mut self) {
        make_tree_writable(&self.0);
    }
}

#[cfg(unix)]
fn find_staged_payload(cleanup: &Path, relative: &Path) -> Option<PathBuf> {
    for process_dir in fs::read_dir(cleanup).ok()?.flatten() {
        for staged in fs::read_dir(process_dir.path()).ok()?.flatten() {
            let payload = staged.path().join(relative);
            if payload.is_file() {
                return Some(payload);
            }
        }
    }
    None
}

#[cfg(unix)]
#[test]
fn staged_delete_cleanup_failure_keeps_the_verified_original_removal() {
    use std::os::unix::fs::PermissionsExt as _;

    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root bypasses staged-directory permissions");
        return;
    }

    let fixture = Fixture::new();
    let directory = fixture.root().join("staged-cleanup");
    let source = directory.join("staged");
    let blocked = source.join("blocked");
    let payload = blocked.join("payload");
    fs::create_dir_all(&blocked).unwrap();
    fs::write(&payload, b"left for startup cleanup").unwrap();
    #[cfg(target_os = "macos")]
    let cleanup = fixture
        .root()
        .join("home/Library/Application Support/elio/cleanup");
    #[cfg(not(target_os = "macos"))]
    let cleanup = fixture.root().join("data/elio/cleanup");
    let _restore_source = RestorePermissions(blocked.clone());
    let _restore_staging = RestoreTreePermissions(cleanup.clone());
    let mut observer =
        IpcClient::spawn(&fixture, "staged-delete-observer", &["preflight", "events"]);
    let connection = connection_number(&observer.ready());
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);
    assert!(tui.wait_for_screen_text(0, "staged", TIMEOUT));

    tui.send(b"D\r");
    let proposal = observer.wait_for("proposal");
    assert_eq!(proposal["operation"], "permanent_delete");
    assert_eq!(proposal["targets"][0]["source"], native_path(&source));
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o500)).unwrap();
    let mark = tui.mark();
    approve(&mut observer, &proposal);
    let (events, terminal) = finish_operation(&observer, &proposal["operation_id"]);

    assert_eq!(
        events.len(),
        1,
        "terminal={terminal}, source_exists={}",
        source.exists()
    );
    assert_eq!(events[0]["item"]["kind"], "permanent_delete");
    assert_eq!(events[0]["item"]["source"], native_path(&source));
    assert_eq!(events[0]["item"]["subtree"], true);
    assert_eq!(terminal["status"], "committed", "{terminal}");
    assert!(!source.exists(), "the approved original path still exists");
    let staged_payload = find_staged_payload(&cleanup, Path::new("blocked/payload"))
        .expect("failed cleanup must retain the staged contents");
    assert_eq!(
        fs::read(&staged_payload).unwrap(),
        b"left for startup cleanup"
    );
    assert!(tui.wait_for_screen_text(mark, "warning", TIMEOUT));
}

#[test]
fn broker_re_election_requires_fresh_ready_before_the_next_keyboard_operation() {
    let fixture = Fixture::new();
    let mut broker = IpcClient::spawn(&fixture, "broker-host", &[]);
    broker.ready();
    let mut observer = IpcClient::spawn(&fixture, "re-election-observer", &["preflight", "events"]);
    let connection = connection_number(&observer.ready());
    let directory = fixture.root().join("broker-re-election");
    fs::create_dir(&directory).unwrap();
    let before = directory.join("before");
    let first = directory.join("first");
    let after = directory.join("after");
    fs::write(&before, b"survives broker replacement").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);
    assert!(tui.wait_for_screen_text(0, "before", TIMEOUT));

    let mark = tui.mark();
    tui.send(b"r");
    assert!(tui.wait_for_screen_text(mark, "Rename \"before\"", TIMEOUT));
    tui.send(b"\x7f\x7f\x7f\x7f\x7f\x7ffirst\r");
    let initial = observer.wait_for("proposal");
    approve(&mut observer, &initial);
    let (events, terminal) = finish_operation(&observer, &initial["operation_id"]);
    assert_eq!(
        (events.len(), &terminal["status"]),
        (1, &json!("committed"))
    );
    assert!(tui.wait_for_screen_text(mark, "first", TIMEOUT));

    let ready_mark = tui.mark();
    broker.kill();
    let fresh = observer.ready();
    assert_eq!(fresh["reconciliation_required"], true, "{fresh}");
    assert!(tui.wait_for_screen_text(ready_mark, "first", TIMEOUT));

    let mark = tui.mark();
    tui.send(b"r");
    assert!(tui.wait_for_screen_text(mark, "Rename \"first\"", TIMEOUT));
    tui.send(b"\x7f\x7f\x7f\x7f\x7fafter\r");
    let re_elected = observer.wait_for("proposal");
    assert_ne!(re_elected["operation_id"], initial["operation_id"]);
    assert_eq!(re_elected["targets"][0]["source"], native_path(&first));
    assert_eq!(
        re_elected["targets"][0]["proposed_destination"],
        native_path(&after)
    );
    approve(&mut observer, &re_elected);
    let (events, terminal) = finish_operation(&observer, &re_elected["operation_id"]);

    assert_eq!(events.len(), 1);
    assert_eq!(terminal["status"], "committed");
    assert!(!before.exists());
    assert!(!first.exists());
    assert_eq!(fs::read(&after).unwrap(), b"survives broker replacement");
    assert!(tui.wait_for_screen_text(mark, "after", TIMEOUT));
}

#[cfg(unix)]
type RawStream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type RawStream = fs::File;

struct RawProducer {
    input: RawStream,
    output: std::io::BufReader<RawStream>,
}

impl RawProducer {
    fn connect(fixture: &Fixture, name: &str) -> Self {
        #[cfg(unix)]
        let input = {
            use std::os::unix::net::UnixStream;

            let input =
                UnixStream::connect(fixture.runtime().join("elio/coordination/broker.sock"))
                    .unwrap();
            input
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            input
        };
        #[cfg(windows)]
        let input = {
            use std::io::Write as _;

            let result = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value",
                ])
                .output()
                .unwrap();
            assert!(result.status.success(), "failed to obtain Windows user SID");
            let sid = String::from_utf8(result.stdout).unwrap();
            let pipe = fixture.pipe_path(sid.trim());
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let mut input = loop {
                match fs::OpenOptions::new().read(true).write(true).open(&pipe) {
                    Ok(input) => break input,
                    Err(error) => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "failed to connect to {pipe}: {error}"
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            };
            input.write_all(b"elio-ipc-v1\0").unwrap();
            input
        };
        let output = std::io::BufReader::new(input.try_clone().unwrap());
        let mut producer = Self { input, output };
        producer.send(json!({
            "version": 1,
            "type": "hello",
            "client_name": name,
            "capabilities": [],
        }));
        producer.wait_for("ready");
        producer
    }

    fn send(&mut self, frame: Value) {
        use std::io::Write as _;

        serde_json::to_writer(&mut self.input, &frame).unwrap();
        self.input.write_all(b"\n").unwrap();
        self.input.flush().unwrap();
    }

    fn wait_for(&mut self, message_type: &str) -> Value {
        use std::io::BufRead as _;

        loop {
            let mut line = String::new();
            let read = self
                .output
                .read_line(&mut line)
                .unwrap_or_else(|error| panic!("waiting for {message_type}: {error}"));
            assert_ne!(read, 0, "connection closed waiting for {message_type}");
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["type"] == message_type {
                return frame;
            }
            assert_ne!(frame["type"], "error", "broker error: {frame}");
        }
    }
}

impl Drop for RawProducer {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = self.input.shutdown(std::net::Shutdown::Both);
    }
}

fn injected_proposal(
    origin_id: &str,
    operation_id: &str,
    source: &Path,
    destination: &Path,
    subtree: bool,
) -> Value {
    json!({
        "version": 1,
        "type": "proposal",
        "origin_id": origin_id,
        "operation_id": operation_id,
        "request_id": operation_id,
        "deadline_ms": if cfg!(target_os = "macos") { 4000 } else { 1000 },
        "operation": "rename",
        "targets": [{
            "source": native_path(source),
            "proposed_destination": native_path(destination),
            "subtree": subtree,
        }],
    })
}

fn authorize_injected(producer: &mut RawProducer, observer: &mut IpcClient, proposal: Value) {
    producer.send(proposal.clone());
    let relayed = observer.wait_for("proposal");
    assert_eq!(relayed["request_id"], proposal["request_id"]);
    approve(observer, &relayed);
    let result = producer.wait_for("preflight_result");
    assert_eq!(result["request_id"], proposal["request_id"]);
    assert_eq!(result["verdict"]["kind"], "safe");
}

fn send_injected_terminal(producer: &mut RawProducer, origin_id: &str, operation_id: &str) {
    producer.send(json!({
        "version": 1,
        "type": "terminal_outcome",
        "origin_id": origin_id,
        "operation_id": operation_id,
        "request_id": operation_id,
        "status": "committed",
        "reason": null,
    }));
}

#[test]
fn duplicate_is_ignored_after_re_election_and_sequence_gap_rescans_instead_of_navigating() {
    let fixture = Fixture::new();
    let mut broker = IpcClient::spawn(&fixture, "event-broker-host", &[]);
    broker.ready();
    let mut observer = IpcClient::spawn(&fixture, "event-observer", &["preflight", "events"]);
    let connection = connection_number(&observer.ready());
    let view = fixture.root().join("event-view");
    let other = fixture.root().join("event-other");
    fs::create_dir(&view).unwrap();
    fs::create_dir(&other).unwrap();
    let seed_source = view.join("before-seed-event");
    let seed_destination = view.join("after-seed-event");
    fs::write(&seed_source, b"seed").unwrap();
    fs::write(other.join("other-marker"), b"other").unwrap();
    let mut tui = Tui::spawn(&fixture, &view);
    wait_for_tui_registration(&fixture, connection);
    assert!(tui.wait_for_screen_text(0, "before-seed-event", TIMEOUT));

    let origin_id = "injected-origin";
    let event_id = "stable-event";
    let mut producer = RawProducer::connect(&fixture, "injected-producer");
    authorize_injected(
        &mut producer,
        &mut observer,
        injected_proposal(
            origin_id,
            "seed-operation",
            &seed_source,
            &seed_destination,
            false,
        ),
    );
    fs::rename(&seed_source, &seed_destination).unwrap();
    producer.send(json!({
        "version": 1,
        "type": "verified_event",
        "origin_id": origin_id,
        "operation_id": "seed-operation",
        "event_id": event_id,
        "sequence": 1,
        "item": {
            "kind": "rename",
            "source": native_path(&seed_source),
            "actual_destination": native_path(&seed_destination),
            "subtree": false,
        },
    }));
    assert_eq!(observer.wait_for("verified_event")["event_id"], event_id);
    send_injected_terminal(&mut producer, origin_id, "seed-operation");
    observer.wait_for("terminal_outcome");
    assert!(tui.wait_for_screen_text(0, "after-seed-event", TIMEOUT));

    broker.kill();
    drop(producer);
    let fresh = observer.ready();
    assert_eq!(fresh["reconciliation_required"], true, "{fresh}");

    let mark = tui.mark();
    tui.send(b"r");
    assert!(tui.wait_for_screen_text(mark, "Rename \"after-seed-event\"", TIMEOUT));
    tui.send(b"-renamed\r");
    let after_election = observer.wait_for("proposal");
    approve(&mut observer, &after_election);
    let (_, terminal) = finish_operation(&observer, &after_election["operation_id"]);
    assert_eq!(terminal["status"], "committed");
    fs::write(view.join("stay-marker"), b"stay").unwrap();
    assert!(tui.wait_for_screen_text(mark, "stay-marker", TIMEOUT));

    let mut producer = RawProducer::connect(&fixture, "reconnected-injected-producer");
    authorize_injected(
        &mut producer,
        &mut observer,
        injected_proposal(origin_id, "duplicate-operation", &view, &other, true),
    );
    let duplicate_mark = tui.mark();
    producer.send(json!({
        "version": 1,
        "type": "verified_event",
        "origin_id": origin_id,
        "operation_id": "duplicate-operation",
        "event_id": event_id,
        "sequence": 1,
        "item": {
            "kind": "rename",
            "source": native_path(&view),
            "actual_destination": native_path(&other),
            "subtree": true,
        },
    }));
    assert_eq!(observer.wait_for("verified_event")["event_id"], event_id);
    send_injected_terminal(&mut producer, origin_id, "duplicate-operation");
    observer.wait_for("terminal_outcome");
    assert!(
        !tui.wait_for_screen_text(duplicate_mark, "other-marker", Duration::from_millis(500)),
        "duplicate event was applied after broker history reset"
    );

    authorize_injected(
        &mut producer,
        &mut observer,
        injected_proposal(origin_id, "gap-operation", &view, &other, true),
    );
    let gap_mark = tui.mark();
    producer.send(json!({
        "version": 1,
        "type": "verified_event",
        "origin_id": origin_id,
        "operation_id": "gap-operation",
        "event_id": "gap-event",
        "sequence": 3,
        "item": {
            "kind": "rename",
            "source": native_path(&view),
            "actual_destination": native_path(&other),
            "subtree": true,
        },
    }));
    let reconciliation = observer.wait_for("reconciliation");
    assert_eq!(reconciliation["reason"]["kind"], "sequence_gap");
    assert_eq!(reconciliation["reason"]["origin_id"], origin_id);
    assert_eq!(reconciliation["reason"]["expected_sequence"], 2);
    assert_eq!(reconciliation["reason"]["received_sequence"], 3);
    assert_eq!(reconciliation["roots"], json!([]));
    assert_eq!(observer.wait_for("verified_event")["event_id"], "gap-event");
    send_injected_terminal(&mut producer, origin_id, "gap-operation");
    observer.wait_for("terminal_outcome");

    assert!(
        tui.wait_for_screen_text(gap_mark, "stay-marker", TIMEOUT),
        "sequence gap did not visibly rescan the current directory"
    );
    assert!(
        !tui.wait_for_screen_text(gap_mark, "other-marker", Duration::from_millis(300)),
        "gapped event was applied as navigation instead of reconciled"
    );
    assert!(view.join("after-seed-event-renamed").is_file());
    assert!(other.join("other-marker").is_file());
}
