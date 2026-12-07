mod support;

use serde_json::json;
use support::coordination::{Fixture, IpcClient};

#[test]
fn isolated_helpers_elect_brokers_and_exit_on_stdin_eof() {
    let first_fixture = Fixture::new();
    let second_fixture = Fixture::new();
    let mut first = IpcClient::spawn(&first_fixture, "first-host", &[]);
    let mut second = IpcClient::spawn(&second_fixture, "second-host", &[]);

    assert_eq!(first.ready()["connection_id"], "connection-1");
    assert_eq!(second.ready()["connection_id"], "connection-1");

    assert!(first.stop().success());
    assert!(second.stop().success());
}

#[test]
fn broker_death_re_elects_and_requires_a_fresh_rescan() {
    let fixture = Fixture::new();
    let mut host = IpcClient::spawn(&fixture, "broker-host", &[]);
    host.ready();
    let preflight = IpcClient::spawn(&fixture, "preflight-survivor", &["preflight"]);
    let events = IpcClient::spawn(&fixture, "event-survivor", &["events"]);
    let initial_preflight = preflight.ready();
    let initial_events = events.ready();
    assert_eq!(initial_preflight["reconciliation_required"], false);
    assert_eq!(initial_events["reconciliation_required"], true);

    host.kill();

    for client in [&preflight, &events] {
        let unavailable = client.wait_for("error");
        assert_eq!(unavailable["version"], 1);
        assert_eq!(unavailable["code"], "broker_unavailable");
        assert!(unavailable["request_id"].is_null());
    }

    let reconnected_preflight = preflight.ready();
    let reconnected_events = events.ready();
    assert_eq!(reconnected_preflight["reconciliation_required"], true);
    assert_eq!(reconnected_events["reconciliation_required"], true);
    let newcomer = IpcClient::spawn(&fixture, "post-election", &[]);
    assert!(newcomer.ready()["connection_id"].is_string());
}

#[cfg(unix)]
mod unix {
    use super::*;
    use serde_json::Value;
    use std::{
        fs,
        io::{Read, Write},
        os::{
            fd::FromRawFd,
            unix::{fs::PermissionsExt, process::CommandExt},
        },
        path::Path,
        process::{Child, Stdio},
        sync::mpsc,
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };

    const TIMEOUT: Duration = Duration::from_secs(5);

    struct Tui {
        child: Child,
        input: Option<fs::File>,
        drain: Option<JoinHandle<()>>,
    }

    impl Tui {
        fn spawn(fixture: &Fixture, directory: &Path) -> Self {
            let mut master = 0;
            let mut slave = 0;
            let size = libc::winsize {
                ws_row: 30,
                ws_col: 120,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            #[cfg(not(target_os = "linux"))]
            let mut size = size;
            #[cfg(target_os = "linux")]
            let size_ptr = &size as *const _;
            #[cfg(not(target_os = "linux"))]
            let size_ptr = &mut size as *mut _;
            unsafe {
                assert_eq!(
                    libc::openpty(
                        &mut master,
                        &mut slave,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        size_ptr,
                    ),
                    0
                );
            }
            let controlling_tty = unsafe { libc::dup(slave) };
            let slave_file = unsafe { fs::File::from_raw_fd(slave) };
            let stdout = slave_file.try_clone().unwrap();
            let master_file = unsafe { fs::File::from_raw_fd(master) };
            let input = master_file.try_clone().unwrap();
            let drain = thread::spawn(move || {
                let mut output = master_file;
                let mut buffer = [0_u8; 8192];
                while output.read(&mut buffer).is_ok_and(|count| count != 0) {}
            });

            let mut command = support::elio();
            fixture.configure(&mut command);
            command
                .arg("--config")
                .arg(fixture.config())
                .arg(directory)
                .stdin(Stdio::from(slave_file))
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::null());
            unsafe {
                command.pre_exec(move || {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    #[cfg(target_os = "macos")]
                    let request = libc::TIOCSCTTY as u64;
                    #[cfg(not(target_os = "macos"))]
                    let request = libc::TIOCSCTTY;
                    if libc::ioctl(controlling_tty, request, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(controlling_tty);
                    Ok(())
                });
            }
            let child = command.spawn().unwrap();
            unsafe { libc::close(controlling_tty) };
            Self {
                child,
                input: Some(input),
                drain: Some(drain),
            }
        }

        fn send(&mut self, bytes: &[u8]) {
            let input = self.input.as_mut().unwrap();
            input.write_all(bytes).unwrap();
            input.flush().unwrap();
        }
    }

    impl Drop for Tui {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.input.take();
            if let Some(drain) = self.drain.take() {
                drain.join().unwrap();
            }
        }
    }

    fn connection_number(ready: &Value) -> u64 {
        ready["connection_id"]
            .as_str()
            .and_then(|id| id.strip_prefix("connection-"))
            .and_then(|id| id.parse().ok())
            .unwrap()
    }

    fn wait_for_tui_registration(fixture: &Fixture, mut last_connection: u64) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let mut probe = IpcClient::spawn(fixture, "registration-probe", &[]);
            let connection = connection_number(&probe.ready());
            probe.stop();
            if connection > last_connection + 1 {
                thread::sleep(Duration::from_millis(100));
                return;
            }
            last_connection = connection;
            assert!(Instant::now() < deadline, "TUI did not register");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn safe_reply(client: &mut IpcClient, proposal: &Value) {
        client.send(json!({
            "version": 1,
            "type": "preflight_reply",
            "request_id": proposal["request_id"],
            "decision": "safe",
        }));
    }

    fn assert_correlated(terminal: &Value, proposal: &Value) {
        for field in ["origin_id", "operation_id", "request_id"] {
            assert_eq!(terminal[field], proposal[field], "mismatched {field}");
        }
    }

    #[test]
    fn participant_loss_vetoes_two_member_preflight_and_event_only_does_not_delay() {
        let fixture = Fixture::new();
        assert_eq!(
            fs::metadata(fixture.runtime())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut first = IpcClient::spawn(&fixture, "first-preflight", &["preflight"]);
        first.ready();
        let mut lost = IpcClient::spawn(&fixture, "lost-preflight", &["preflight"]);
        lost.ready();
        let events = IpcClient::spawn(&fixture, "event-only", &["events"]);
        let events_ready = events.ready();
        assert_eq!(events_ready["capabilities"], json!(["events"]));

        let directory = fixture.root().join("membership-operation");
        fs::create_dir_all(&directory).unwrap();
        let source = directory.join("delete-me");
        fs::write(&source, b"keep me").unwrap();
        let mut tui = Tui::spawn(&fixture, &directory);
        wait_for_tui_registration(&fixture, connection_number(&events_ready));

        tui.send(b"D\r");
        let first_proposal = first.wait_for("proposal");
        let lost_proposal = lost.wait_for("proposal");
        assert_eq!(first_proposal["operation"], "permanent_delete");
        assert_eq!(lost_proposal["request_id"], first_proposal["request_id"]);
        assert!(matches!(
            events.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));

        safe_reply(&mut first, &first_proposal);
        assert!(matches!(
            first.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(
            source.exists(),
            "one of two replies was treated as sufficient"
        );
        lost.kill();

        let participant_terminal = first.wait_for("terminal_outcome");
        let event_terminal = events.wait_for("terminal_outcome");
        assert_eq!(participant_terminal["status"], "aborted");
        assert!(
            participant_terminal["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("disconnected"))
        );
        assert_correlated(&participant_terminal, &first_proposal);
        assert_eq!(event_terminal, participant_terminal);
        assert!(source.exists(), "peer loss silently approved the mutation");
    }
}
