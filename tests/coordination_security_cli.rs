mod support;

#[cfg(unix)]
mod unix {
    use super::support::{
        coordination::{Fixture, IpcClient},
        elio,
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        os::unix::{ffi::OsStrExt, net::UnixStream},
        process::Stdio,
        time::Duration,
    };

    fn connect(fixture: &Fixture) -> UnixStream {
        let socket = fixture.runtime().join("elio/coordination/broker.sock");
        let stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
    }

    fn rejected(fixture: &Fixture, frame: &[u8], expected: &str) {
        let mut stream = connect(fixture);
        stream.write_all(frame).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["type"], "error", "{reply}");
        assert_eq!(reply["code"], expected, "{reply}");
    }

    #[test]
    fn malformed_oversized_and_unauthorized_frames_leave_a_healthy_helper_usable() {
        let fixture = Fixture::new();
        let observer = IpcClient::spawn(&fixture, "healthy-security-observer", &["events"]);
        observer.ready();
        let sentinel = fixture.root().join("not-to-be-deleted");
        fs::write(&sentinel, b"untouched").unwrap();

        rejected(&fixture, b"not json\n", "malformed_frame");
        let mut oversized = vec![b' '; 1024 * 1024 + 1];
        oversized.push(b'\n');
        rejected(&fixture, &oversized, "frame_too_large");
        rejected(
            &fixture,
            b"{\"version\":999,\"type\":\"hello\",\"client_name\":\"old\",\"capabilities\":[]}\n",
            "unsupported_version",
        );
        rejected(
            &fixture,
            b"{\"version\":1,\"type\":\"hello\",\"client_name\":\"new\",\"capabilities\":[\"mutate\"]}\n",
            "malformed_frame",
        );
        rejected(
            &fixture,
            b"{\"version\":1,\"type\":\"delete\",\"source\":\"not-to-be-deleted\"}\n",
            "malformed_frame",
        );
        let mut stream = connect(&fixture);
        stream.write_all(b"{\"version\":1,\"type\":\"hello\",\"client_name\":\"invalid-command\",\"capabilities\":[]}\n").unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap()["type"],
            "ready"
        );
        stream.write_all(b"{\"version\":1,\"type\":\"ready\",\"connection_id\":\"fake\",\"capabilities\":[],\"reconciliation_required\":false}\n").unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap()["code"],
            "unsupported_message"
        );
        assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
        IpcClient::spawn(&fixture, "healthy-after-errors", &[]).ready();
    }

    #[test]
    fn cli_diagnostics_are_stderr_only_and_never_json_stdout() {
        let fixture = Fixture::new();
        let mut command = elio();
        fixture.configure(&mut command);
        let mut child = command
            .arg("ipc")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"not json\n")
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(!result.status.success());
        assert!(
            result.stdout.is_empty(),
            "malformed hello leaked onto protocol stdout"
        );
        assert!(!result.stderr.is_empty(), "missing stderr diagnostics");
    }

    #[test]
    fn stalled_event_reader_cannot_block_an_unrelated_healthy_client() {
        let fixture = Fixture::new();
        let anchor = IpcClient::spawn(&fixture, "broker-anchor", &[]);
        anchor.ready();
        let mut slow = connect(&fixture);
        slow.write_all(b"{\"version\":1,\"type\":\"hello\",\"client_name\":\"stalled-reader\",\"capabilities\":[\"events\"]}\n").unwrap();
        // Do not read its Ready or any subsequent frames. The broker must not hold the router hostage.
        let mut producer = connect(&fixture);
        producer
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        producer.write_all(b"{\"version\":1,\"type\":\"hello\",\"client_name\":\"flooder\",\"capabilities\":[]}\n").unwrap();
        let mut reader = BufReader::new(producer.try_clone().unwrap());
        let mut ready = String::new();
        reader.read_line(&mut ready).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&ready).unwrap()["type"],
            "ready"
        );
        let root = fixture.root().join("outside-workspace");
        let mut bytes = root.as_os_str().as_bytes().to_vec();
        bytes.extend(std::iter::repeat_n(b'a', 64 * 1024));
        let noisy_root = json!({"encoding":"unix_bytes","data":STANDARD.encode(bytes)});
        let frame = serde_json::to_vec(&json!({
            "version":1,
            "type":"reconciliation",
            "reason":{"kind":"reconnected"},
            "roots":[noisy_root],
        }))
        .unwrap();
        for _ in 0..140 {
            producer.write_all(&frame).unwrap();
            producer.write_all(b"\n").unwrap();
        }
        IpcClient::spawn(&fixture, "healthy-after-slow-reader", &[]).ready();
    }

    #[test]
    fn cross_user_credentials_cannot_join_the_real_broker() {
        if let Some(path) = std::env::var_os("ELIO_TEST_ROOT_SOCKET") {
            assert_eq!(unsafe { libc::geteuid() }, 0);
            let mut stream = UnixStream::connect(path).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream.write_all(b"{\"version\":1,\"type\":\"hello\",\"client_name\":\"root-intruder\",\"capabilities\":[\"events\"]}\n").unwrap();
            let mut line = String::new();
            match BufReader::new(stream).read_line(&mut line) {
                Ok(0) => {}
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
                result => panic!("cross-user connection was not rejected: {result:?} {line}"),
            }
            return;
        }
        if std::env::var_os("ELIO_REQUIRE_PRIVILEGE_TEST").is_none() {
            eprintln!(
                "cross-user broker test requires ELIO_REQUIRE_PRIVILEGE_TEST=1 and passwordless sudo"
            );
            return;
        }
        assert_ne!(
            unsafe { libc::geteuid() },
            0,
            "test must start as a non-root user"
        );
        let fixture = Fixture::new();
        let anchor = IpcClient::spawn(&fixture, "broker-owner", &[]);
        anchor.ready();
        let result = std::process::Command::new("sudo")
            .arg("-n")
            .arg("env")
            .arg(format!(
                "ELIO_TEST_ROOT_SOCKET={}",
                fixture
                    .runtime()
                    .join("elio/coordination/broker.sock")
                    .display()
            ))
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "unix::cross_user_credentials_cannot_join_the_real_broker",
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "root client was accepted or sudo is unavailable: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        IpcClient::spawn(&fixture, "healthy-after-root-intruder", &[]).ready();
    }
}

#[cfg(windows)]
#[test]
fn remote_style_windows_pipe_cannot_join_an_isolated_broker() {
    use std::{fs::OpenOptions, process::Command};
    use support::coordination::{Fixture, IpcClient};

    let fixture = Fixture::new();
    let anchor = IpcClient::spawn(&fixture, "local-pipe-owner", &[]);
    anchor.ready();
    let result = Command::new("powershell.exe")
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
    let local = fixture.pipe_path(sid.trim());
    let remote = format!(
        r"\\localhost\pipe\{}",
        local.strip_prefix(r"\\.\pipe\").unwrap()
    );
    let attempt = OpenOptions::new().read(true).write(true).open(&remote);
    assert!(
        attempt.is_err(),
        "remote-style UNC pipe unexpectedly connected to the local-only broker"
    );
    IpcClient::spawn(&fixture, "healthy-after-remote-attempt", &[]).ready();
}
