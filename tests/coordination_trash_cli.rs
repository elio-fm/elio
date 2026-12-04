#![cfg(unix)]

mod support;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::FromRawFd,
        unix::{ffi::OsStrExt, fs::PermissionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use support::elio;

const TIMEOUT: Duration = Duration::from_secs(5);

struct Fixture {
    root: PathBuf,
    runtime: PathBuf,
    config_home: PathBuf,
    data_home: PathBuf,
    home: PathBuf,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = support::temp_path("coordination-trash");
        #[cfg(target_os = "macos")]
        let root = PathBuf::from("/private/tmp").join(root.file_name().unwrap());
        let runtime = root.join("runtime");
        let config_home = root.join("config");
        let data_home = root.join("data");
        let home = root.join("home");
        for path in [&root, &runtime, &config_home, &data_home, &home] {
            fs::create_dir_all(path).unwrap();
        }
        for path in [&root, &runtime, &config_home, &data_home, &home] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let config = root.join("config.toml");
        fs::write(&config, "[coordination]\npreflight_timeout_ms = 1000\n").unwrap();
        Self {
            root,
            runtime,
            config_home,
            data_home,
            home,
            config,
        }
    }

    fn configure(&self, command: &mut Command) {
        command
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_DATA_HOME", &self.data_home)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("LOCALAPPDATA", &self.data_home)
            .env("TERM", "xterm-256color")
            .env_remove("KITTY_WINDOW_ID")
            .env_remove("ELIO_IMAGE_PREVIEWS");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct IpcClient {
    child: Child,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Value>,
}

impl IpcClient {
    fn spawn(fixture: &Fixture, name: &str, capabilities: &[&str]) -> Self {
        let mut command = elio();
        fixture.configure(&mut command);
        command
            .arg("ipc")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, frames) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                let Ok(frame) = serde_json::from_str(&line) else {
                    return;
                };
                if send.send(frame).is_err() {
                    return;
                }
            }
        });
        let mut client = Self {
            child,
            input: Some(input),
            frames,
        };
        client.send(json!({
            "version": 1,
            "type": "hello",
            "client_name": name,
            "capabilities": capabilities,
        }));
        client
    }

    fn send(&mut self, frame: Value) {
        let input = self.input.as_mut().unwrap();
        serde_json::to_writer(&mut *input, &frame).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
    }

    fn wait_for(&self, message_type: &str) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for {message_type}");
            let frame = self.frames.recv_timeout(remaining).unwrap();
            if frame["type"] == message_type {
                return frame;
            }
            assert_ne!(frame["type"], "error", "broker error: {frame}");
        }
    }

    fn ready(&self) -> Value {
        self.wait_for("ready")
    }

    fn stop(&mut self) {
        self.input.take();
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.wait();
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Tui {
    child: Child,
    input: fs::File,
    transcript: Arc<(Mutex<Vec<u8>>, Condvar)>,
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
        let transcript = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let transcript_copy = Arc::clone(&transcript);
        thread::spawn(move || {
            let mut output = master_file;
            let mut buffer = [0_u8; 8192];
            while let Ok(count) = output.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                let (bytes, changed) = &*transcript_copy;
                bytes.lock().unwrap().extend_from_slice(&buffer[..count]);
                changed.notify_all();
            }
        });

        let mut command = elio();
        fixture.configure(&mut command);
        command
            .arg("--config")
            .arg(&fixture.config)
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
            input,
            transcript,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.input.write_all(bytes).unwrap();
        self.input.flush().unwrap();
    }

    fn mark(&self) -> usize {
        self.transcript.0.lock().unwrap().len()
    }

    fn wait_for_text(&self, mark: usize, text: &[u8]) -> bool {
        let deadline = Instant::now() + TIMEOUT;
        let (bytes, changed) = &*self.transcript;
        let mut bytes = bytes.lock().unwrap();
        loop {
            if bytes
                .get(mark..)
                .unwrap_or_default()
                .windows(text.len())
                .any(|window| window == text)
            {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            bytes = changed.wait_timeout(bytes, remaining).unwrap().0;
        }
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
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

fn reply(client: &mut IpcClient, proposal: &Value, decision: &str, reason: &str) {
    client.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": decision,
        "path": proposal["targets"][0]["source"],
        "reason": reason,
    }));
}

#[test]
fn trash_and_delete_wait_for_preflight_and_keep_the_target_for_retry() {
    let fixture = Fixture::new();
    let mut preflight = IpcClient::spawn(&fixture, "trash-safety", &["preflight"]);
    let first_connection = connection_number(&preflight.ready());
    let directory = fixture.root.join("operation");
    let source = directory.join("selected-directory");
    let descendant = source.join("dirty.txt");
    fs::create_dir_all(&source).unwrap();
    fs::write(&descendant, b"unsaved").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, first_connection);

    tui.send(b"d\r");
    let proposal = preflight.wait_for("proposal");
    assert_eq!(proposal["operation"], "trash");
    assert_eq!(proposal["targets"][0]["subtree"], true);
    assert!(source.exists(), "worker ran before preflight approval");
    let mark = tui.mark();
    reply(&mut preflight, &proposal, "unsafe", "unsaved descendant");
    let terminal = preflight.wait_for("terminal_outcome");
    assert_eq!(terminal["status"], "aborted");
    let terminal_reason = terminal["reason"].as_str().unwrap();
    assert!(terminal_reason.contains("unsaved descendant"));
    assert!(terminal_reason.contains(&source.display().to_string()));
    assert!(
        tui.wait_for_text(mark, b"unsaved descendant"),
        "compact veto status hid the reason at 120 columns"
    );
    assert!(source.exists());

    tui.send(b"\r");
    let retry = preflight.wait_for("proposal");
    assert_eq!(retry["targets"], proposal["targets"]);
    reply(
        &mut preflight,
        &retry,
        "unable_to_check",
        "descendant cannot be checked",
    );
    assert_eq!(preflight.wait_for("terminal_outcome")["status"], "aborted");
    assert!(source.exists());

    tui.send(b"\x1b");
    thread::sleep(Duration::from_millis(50));
    tui.send(b"D\r");
    let delete = preflight.wait_for("proposal");
    assert_eq!(delete["operation"], "permanent_delete");
    assert_eq!(delete["targets"][0]["subtree"], true);
    reply(&mut preflight, &delete, "unsafe", "dirty descendant");
    assert_eq!(preflight.wait_for("terminal_outcome")["status"], "aborted");
    assert!(source.exists());

    tui.send(b"\x1b");
    thread::sleep(Duration::from_millis(50));
    preflight.stop();
    thread::sleep(Duration::from_millis(100));
    tui.send(b"D\r");
    let deadline = Instant::now() + TIMEOUT;
    while source.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !source.exists(),
        "no-participant approval did not run delete"
    );
}

#[test]
fn unavailable_coordination_keeps_local_delete_usable() {
    let fixture = Fixture::new();
    fs::remove_dir_all(&fixture.runtime).unwrap();
    fs::write(&fixture.runtime, b"not a directory").unwrap();
    let directory = fixture.root.join("unavailable");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("delete-me");
    fs::write(&source, b"delete me").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    thread::sleep(Duration::from_millis(250));

    tui.send(b"D\r");
    let deadline = Instant::now() + TIMEOUT;
    while source.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !source.exists(),
        "local delete was blocked by unavailable discovery"
    );
}

#[test]
fn permanent_delete_publishes_the_verified_source_after_removal() {
    let fixture = Fixture::new();
    let mut observer = IpcClient::spawn(
        &fixture,
        "delete-outcome-observer",
        &["preflight", "events"],
    );
    let first_connection = connection_number(&observer.ready());
    let directory = fixture.root.join("verified-delete");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("delete-me");
    fs::write(&source, b"delete me").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, first_connection);

    tui.send(b"D\r");
    let proposal = observer.wait_for("proposal");
    observer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": "safe",
    }));
    let event = observer.wait_for("verified_event");

    assert!(!source.exists());
    assert_eq!(event["item"]["kind"], "permanent_delete");
    assert_eq!(
        event["item"]["source"],
        json!({
            "encoding": "unix_bytes",
            "data": STANDARD.encode(source.as_os_str().as_bytes()),
        })
    );
    let terminal = observer.wait_for("terminal_outcome");
    assert_eq!(terminal["status"], "committed");
    assert_eq!(terminal["operation_id"], proposal["operation_id"]);
}

#[test]
fn os_trash_publishes_only_the_verified_source() {
    let fixture = Fixture::new();
    let mut observer =
        IpcClient::spawn(&fixture, "trash-outcome-observer", &["preflight", "events"]);
    let first_connection = connection_number(&observer.ready());
    let directory = fixture.root.join("verified-trash");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("trash-me");
    fs::write(&source, b"trash me").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, first_connection);

    tui.send(b"d\r");
    let proposal = observer.wait_for("proposal");
    observer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": "safe",
    }));
    let event = observer.wait_for("verified_event");

    assert!(!source.exists());
    assert_eq!(event["item"]["kind"], "trash");
    assert_eq!(
        event["item"]["source"],
        json!({
            "encoding": "unix_bytes",
            "data": STANDARD.encode(source.as_os_str().as_bytes()),
        })
    );
    #[cfg(not(target_os = "macos"))]
    assert!(
        event["item"]["actual_destination"].is_null(),
        "backend without a known destination must not invent one"
    );
    let terminal = observer.wait_for("terminal_outcome");
    assert_eq!(terminal["status"], "committed");
    assert_eq!(terminal["operation_id"], proposal["operation_id"]);
}
