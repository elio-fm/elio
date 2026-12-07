#![cfg(unix)]

mod support;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::os::unix::process::CommandExt;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::FromRawFd,
        unix::{ffi::OsStrExt, fs::PermissionsExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use support::elio;

#[cfg(target_os = "freebsd")]
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_os = "freebsd"))]
const TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(target_os = "freebsd")]
static OPENPTY_LOCK: Mutex<()> = Mutex::new(());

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
        let root = support::temp_path("trash");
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
            .stderr(Stdio::inherit());
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, frames) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                let frame = serde_json::from_str(&line)
                    .unwrap_or_else(|error| panic!("non-JSON helper stdout ({error}): {line:?}"));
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
            let frame = self.frames.recv_timeout(remaining).unwrap_or_else(|error| {
                panic!("timed out or closed while waiting for {message_type}: {error}")
            });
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
        Self::spawn_with_command(fixture, directory, elio())
    }

    fn spawn_elevated(fixture: &Fixture, directory: &Path) -> Self {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("sudo -n env XDG_RUNTIME_DIR=\"$XDG_RUNTIME_DIR\" XDG_CONFIG_HOME=\"$XDG_CONFIG_HOME\" XDG_DATA_HOME=\"$XDG_DATA_HOME\" HOME=\"$HOME\" \"$@\"")
            .arg("elio-elevated-test")
            .arg(env!("CARGO_BIN_EXE_elio"));
        Self::spawn_with_command(fixture, directory, command)
    }

    fn spawn_with_command(fixture: &Fixture, directory: &Path, mut command: Command) -> Self {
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
        {
            // FreeBSD openpty uses ptsname's process-global buffer while opening the slave.
            #[cfg(target_os = "freebsd")]
            let _openpty = OPENPTY_LOCK.lock().unwrap();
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

        fixture.configure(&mut command);
        command
            .arg("--config")
            .arg(&fixture.config)
            .arg(directory)
            .stdin(Stdio::from(slave_file))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::null());
        // Use FreeBSD's native controlling-PTY setup for the child session.
        #[cfg(target_os = "freebsd")]
        unsafe {
            command.pre_exec(move || {
                if libc::login_tty(controlling_tty) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        #[cfg(not(target_os = "freebsd"))]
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
fn unsafe_veto_dismisses_trash_and_delete_but_unable_reply_keeps_confirmation() {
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

    tui.send(b"D\r");
    let retry = preflight.wait_for("proposal");
    assert_eq!(retry["operation"], "permanent_delete");
    assert_eq!(retry["targets"], proposal["targets"]);
    reply(
        &mut preflight,
        &retry,
        "unable_to_check",
        "descendant cannot be checked",
    );
    assert_eq!(preflight.wait_for("terminal_outcome")["status"], "aborted");
    assert!(source.exists());

    tui.send(b"\r");
    let delete = preflight.wait_for("proposal");
    assert_eq!(delete["operation"], "permanent_delete");
    assert_eq!(delete["targets"], proposal["targets"]);
    assert_eq!(delete["targets"][0]["subtree"], true);
    let delete_mark = tui.mark();
    reply(&mut preflight, &delete, "unsafe", "dirty descendant");
    assert_eq!(preflight.wait_for("terminal_outcome")["status"], "aborted");
    assert!(tui.wait_for_text(delete_mark, b"dirty descendant"));
    assert!(source.exists());

    tui.send(b"d\r");
    let new_trash = preflight.wait_for("proposal");
    assert_eq!(new_trash["operation"], "trash");
    assert_eq!(new_trash["targets"], proposal["targets"]);
    reply(&mut preflight, &new_trash, "unsafe", "dirty descendant");
    assert_eq!(preflight.wait_for("terminal_outcome")["status"], "aborted");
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

    let mark = tui.mark();
    tui.send(b"D\r");
    assert!(
        tui.wait_for_text(mark, b"Coordination unavailable"),
        "unprotected local delete did not warn about missing discovery"
    );
    let deadline = Instant::now() + TIMEOUT;
    while source.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !source.exists(),
        "local delete was blocked by unavailable discovery"
    );

    let trash_directory = fixture.root.join("unavailable-trash");
    fs::create_dir_all(&trash_directory).unwrap();
    let trash_source = trash_directory.join("trash-me");
    fs::write(&trash_source, b"trash me").unwrap();
    let mut trash_tui = Tui::spawn(&fixture, &trash_directory);
    assert!(trash_tui.wait_for_text(0, b"trash-me"));
    let mark = trash_tui.mark();
    trash_tui.send(b"d\r");
    assert!(
        trash_tui.wait_for_text(mark, b"Coordination unavailable"),
        "unprotected local trash did not warn about missing discovery"
    );
    let deadline = Instant::now() + TIMEOUT;
    while trash_source.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !trash_source.exists(),
        "local trash was blocked by unavailable discovery"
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

#[test]
fn operation_waits_for_initial_broker_ready_before_mutation() {
    let fixture = Fixture::new();
    let mut observer = IpcClient::spawn(&fixture, "paused-broker", &["preflight", "events"]);
    observer.ready();
    fs::write(
        &fixture.config,
        "[coordination]\npreflight_timeout_ms = 4000\n",
    )
    .unwrap();
    let directory = fixture.root.join("initial-ready");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("delete-me");
    fs::write(&source, b"unsaved buffer").unwrap();
    let broker_pid = observer.child.id() as i32;
    assert_eq!(unsafe { libc::kill(broker_pid, libc::SIGSTOP) }, 0);

    let mut tui = Tui::spawn(&fixture, &directory);
    assert!(tui.wait_for_text(0, b"delete-me"));
    let mark = tui.mark();
    tui.send(b"D\r");
    assert!(tui.wait_for_text(mark, b"Connecting to other applications"));
    assert!(source.exists(), "mutation ran before broker readiness");
    assert_eq!(unsafe { libc::kill(broker_pid, libc::SIGCONT) }, 0);
    assert!(
        observer.child.try_wait().unwrap().is_none(),
        "broker helper exited while paused"
    );

    let proposal = observer.wait_for("proposal");
    assert!(source.exists(), "mutation ran before peer safety reply");
    observer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": "safe",
    }));
    assert_eq!(observer.wait_for("terminal_outcome")["status"], "committed");
    assert!(!source.exists());
}

#[test]
fn cancelling_initial_broker_wait_does_not_run_after_ready() {
    let fixture = Fixture::new();
    let observer = IpcClient::spawn(&fixture, "paused-broker-cancel", &["preflight"]);
    observer.ready();
    fs::write(
        &fixture.config,
        "[coordination]\npreflight_timeout_ms = 4000\n",
    )
    .unwrap();
    let directory = fixture.root.join("initial-cancel");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("keep-me");
    fs::write(&source, b"unsaved buffer").unwrap();
    let broker_pid = observer.child.id() as i32;
    assert_eq!(unsafe { libc::kill(broker_pid, libc::SIGSTOP) }, 0);

    let mut tui = Tui::spawn(&fixture, &directory);
    assert!(tui.wait_for_text(0, b"keep-me"));
    let mark = tui.mark();
    tui.send(b"D\r");
    assert!(tui.wait_for_text(mark, b"Connecting to other applications"));
    let mark = tui.mark();
    tui.send(b"\x1b");
    assert!(
        tui.wait_for_text(mark, b"Delete permanently 1 selected file?"),
        "Esc did not restore the confirmation overlay"
    );
    assert_eq!(unsafe { libc::kill(broker_pid, libc::SIGCONT) }, 0);

    assert!(matches!(
        observer.frames.recv_timeout(Duration::from_millis(250)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(
        source.exists(),
        "cancelled operation ran after broker became ready"
    );
}

struct RootOwned(PathBuf);

impl Drop for RootOwned {
    fn drop(&mut self) {
        let _ = Command::new("sudo")
            .args(["-n", "rm", "-rf", "--"])
            .arg(&self.0)
            .status();
    }
}

#[test]
fn elevated_private_directory_never_reaches_the_invoking_users_broker() {
    if std::env::var_os("ELIO_REQUIRE_PRIVILEGE_TEST").is_none() {
        eprintln!(
            "real elevated relay test requires ELIO_REQUIRE_PRIVILEGE_TEST=1 and passwordless sudo"
        );
        return;
    }
    assert_ne!(unsafe { libc::geteuid() }, 0, "test must start as non-root");
    let fixture = Fixture::new();
    let observer = IpcClient::spawn(&fixture, "unprivileged-editor", &["preflight", "events"]);
    let first_connection = connection_number(&observer.ready());
    let directory = fixture.root.join("privileged-operation");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("root-only");
    let created = Command::new("sudo")
        .args(["-n", "mkdir", "-m", "700", "--"])
        .arg(&source)
        .status()
        .unwrap();
    assert!(
        created.success(),
        "passwordless sudo must be available in Unix CI"
    );
    let _cleanup = RootOwned(source.clone());
    let private_path = STANDARD.encode(source.as_os_str().as_bytes());

    let mut tui = Tui::spawn_elevated(&fixture, &directory);
    assert!(tui.wait_for_text(0, b"root-only"));
    wait_for_tui_registration(&fixture, first_connection);
    let mark = tui.mark();
    tui.send(b"D");
    assert!(
        tui.wait_for_text(mark, b"Delete permanently 1 selected folder?"),
        "root-only folder did not open the permanent-delete confirmation"
    );
    let mark = tui.mark();
    tui.send(b"\r");
    assert!(
        tui.wait_for_text(mark, b"Coordination unavailable"),
        "elevated operation did not display the degraded protection warning; source_exists={}; output={}",
        source.exists(),
        String::from_utf8_lossy(&tui.transcript.0.lock().unwrap()[mark..])
            .chars()
            .take(1200)
            .collect::<String>()
    );
    let deadline = Instant::now() + TIMEOUT;
    while source.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!source.exists(), "elevated delete did not complete");

    let deadline = Instant::now() + Duration::from_millis(350);
    while let Ok(frame) = observer
        .frames
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        assert!(
            !frame.to_string().contains(&private_path),
            "root-only path reached the invoking user's broker: {frame}"
        );
        assert_ne!(frame["type"], "proposal", "private proposal escaped relay");
        assert_ne!(
            frame["type"], "verified_event",
            "private event escaped relay"
        );
    }
    tui.send(b"q");
}

#[test]
fn missing_preflight_reply_aborts_delete_and_preserves_confirmation_for_safe_retry() {
    let fixture = Fixture::new();
    fs::write(
        &fixture.config,
        "[coordination]\npreflight_timeout_ms = 500\n",
    )
    .unwrap();
    let mut peer = IpcClient::spawn(&fixture, "unresponsive-editor", &["preflight", "events"]);
    let connection = connection_number(&peer.ready());
    let directory = fixture.root.join("missing-reply");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("unsaved");
    fs::write(&source, b"unsaved work").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);

    let mark = tui.mark();
    tui.send(b"D\r");
    let proposal = peer.wait_for("proposal");
    assert_eq!(proposal["operation"], "permanent_delete");
    assert!(source.exists(), "delete started without the editor's reply");
    let aborted = peer.wait_for("terminal_outcome");
    assert_eq!(aborted["operation_id"], proposal["operation_id"]);
    assert_eq!(aborted["status"], "aborted");
    assert!(
        aborted["reason"].as_str().unwrap().contains("timed out"),
        "{aborted}"
    );
    assert!(tui.wait_for_text(mark, b"timed out"));
    assert!(source.exists(), "timeout deleted an unsaved file");

    tui.send(b"\r");
    let retry = peer.wait_for("proposal");
    assert_eq!(retry["targets"], proposal["targets"]);
    peer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": retry["request_id"],
        "decision": "safe",
    }));
    assert_eq!(
        peer.wait_for("verified_event")["item"]["kind"],
        "permanent_delete"
    );
    let committed = peer.wait_for("terminal_outcome");
    assert_eq!(committed["operation_id"], retry["operation_id"]);
    assert_eq!(committed["status"], "committed");
    assert!(!source.exists());
}

#[test]
fn departing_editor_aborts_trash_without_losing_its_retry_state() {
    let fixture = Fixture::new();
    let anchor = IpcClient::spawn(&fixture, "event-observer", &["events"]);
    anchor.ready();
    let mut peer = IpcClient::spawn(&fixture, "departing-editor", &["preflight"]);
    let connection = connection_number(&peer.ready());
    let directory = fixture.root.join("departing-editor");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("unsaved");
    fs::write(&source, b"unsaved work").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);

    let mark = tui.mark();
    tui.send(b"d\r");
    let proposal = peer.wait_for("proposal");
    assert_eq!(proposal["operation"], "trash");
    assert!(source.exists());
    peer.stop();
    let aborted = anchor.wait_for("terminal_outcome");
    assert_eq!(aborted["operation_id"], proposal["operation_id"]);
    assert_eq!(aborted["status"], "aborted");
    assert!(tui.wait_for_text(mark, b"disconnected"));
    assert!(source.exists(), "peer disappearance ran trash");

    tui.send(b"\r");
    let committed = anchor.wait_for("terminal_outcome");
    assert_eq!(committed["status"], "committed");
    assert!(!source.exists(), "retry with no participants did not trash");
}

#[test]
fn cancelling_a_live_preflight_never_executes_an_old_approval_after_retry() {
    let fixture = Fixture::new();
    fs::write(
        &fixture.config,
        "[coordination]\npreflight_timeout_ms = 4000\n",
    )
    .unwrap();
    let mut peer = IpcClient::spawn(&fixture, "dirty-editor", &["preflight", "events"]);
    let connection = connection_number(&peer.ready());
    let directory = fixture.root.join("cancel-live");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("unsaved");
    fs::write(&source, b"unsaved work").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);

    tui.send(b"D\r");
    let first = peer.wait_for("proposal");
    assert!(source.exists(), "operation started before preflight");
    let mark = tui.mark();
    tui.send(b"\x1b");
    assert!(
        tui.wait_for_text(mark, b"Delete permanently 1 selected file?"),
        "cancelling the live request did not restore its confirmation"
    );
    tui.send(b"\r");
    let retry = peer.wait_for("proposal");
    assert_ne!(retry["request_id"], first["request_id"]);

    peer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": first["request_id"],
        "decision": "safe",
    }));
    let cancelled = peer.wait_for("terminal_outcome");
    assert_eq!(cancelled["request_id"], first["request_id"]);
    assert_eq!(cancelled["status"], "aborted");
    assert_eq!(cancelled["reason"], "cancelled by user");
    assert!(
        source.exists(),
        "late approval executed a cancelled operation"
    );

    peer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": retry["request_id"],
        "decision": "safe",
    }));
    assert_eq!(
        peer.wait_for("verified_event")["item"]["kind"],
        "permanent_delete"
    );
    let committed = peer.wait_for("terminal_outcome");
    assert_eq!(committed["request_id"], retry["request_id"]);
    assert_eq!(committed["status"], "committed");
    assert!(!source.exists());
}

#[test]
fn missing_editor_reply_aborts_trash_then_allows_a_safe_retry() {
    let fixture = Fixture::new();
    fs::write(
        &fixture.config,
        "[coordination]\npreflight_timeout_ms = 500\n",
    )
    .unwrap();
    let mut peer = IpcClient::spawn(&fixture, "unresponsive-editor", &["preflight", "events"]);
    let connection = connection_number(&peer.ready());
    let directory = fixture.root.join("trash-timeout");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("unsaved");
    fs::write(&source, b"unsaved work").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);

    let mark = tui.mark();
    tui.send(b"d\r");
    let proposal = peer.wait_for("proposal");
    assert_eq!(proposal["operation"], "trash");
    assert!(source.exists(), "trash started without the editor's reply");
    let aborted = peer.wait_for("terminal_outcome");
    assert_eq!(aborted["operation_id"], proposal["operation_id"]);
    assert_eq!(aborted["status"], "aborted");
    assert!(aborted["reason"].as_str().unwrap().contains("timed out"));
    assert!(tui.wait_for_text(mark, b"timed out"));
    assert!(source.exists());

    tui.send(b"\r");
    let retry = peer.wait_for("proposal");
    peer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": retry["request_id"],
        "decision": "safe",
    }));
    assert_eq!(peer.wait_for("verified_event")["item"]["kind"], "trash");
    let committed = peer.wait_for("terminal_outcome");
    assert_eq!(committed["request_id"], retry["request_id"]);
    assert_eq!(committed["status"], "committed");
    assert!(!source.exists());
}

#[test]
fn uncheckable_dirty_descendant_aborts_directory_delete_and_keeps_confirmation() {
    let fixture = Fixture::new();
    let mut peer = IpcClient::spawn(&fixture, "dirty-editor", &["preflight", "events"]);
    let connection = connection_number(&peer.ready());
    let directory = fixture.root.join("delete-dirty-descendant");
    let source = directory.join("folder");
    fs::create_dir_all(&source).unwrap();
    let descendant = source.join("unsaved");
    fs::write(&descendant, b"unsaved work").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);

    let mark = tui.mark();
    tui.send(b"D\r");
    let proposal = peer.wait_for("proposal");
    assert_eq!(proposal["operation"], "permanent_delete");
    assert_eq!(proposal["targets"][0]["subtree"], true);
    peer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": proposal["request_id"],
        "decision": "unable_to_check",
        "path": {
            "encoding": "unix_bytes",
            "data": STANDARD.encode(descendant.as_os_str().as_bytes()),
        },
        "reason": "buffer state unavailable",
    }));
    let aborted = peer.wait_for("terminal_outcome");
    assert_eq!(aborted["status"], "aborted");
    assert!(
        aborted["reason"]
            .as_str()
            .unwrap()
            .contains(&descendant.display().to_string())
    );
    assert!(tui.wait_for_text(mark, b"buffer state unavailable"));
    assert!(descendant.exists(), "uncheckable descendant was deleted");

    tui.send(b"\r");
    let retry = peer.wait_for("proposal");
    assert_eq!(retry["targets"], proposal["targets"]);
    peer.send(json!({
        "version": 1,
        "type": "preflight_reply",
        "request_id": retry["request_id"],
        "decision": "safe",
    }));
    assert_eq!(peer.wait_for("verified_event")["item"]["subtree"], true);
    assert_eq!(peer.wait_for("terminal_outcome")["status"], "committed");
    assert!(!source.exists());
}

#[test]
fn departing_editor_aborts_permanent_delete_before_any_io() {
    let fixture = Fixture::new();
    let anchor = IpcClient::spawn(&fixture, "event-observer", &["events"]);
    anchor.ready();
    let mut peer = IpcClient::spawn(&fixture, "departing-editor", &["preflight"]);
    let connection = connection_number(&peer.ready());
    let directory = fixture.root.join("delete-disconnect");
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("unsaved");
    fs::write(&source, b"unsaved work").unwrap();
    let mut tui = Tui::spawn(&fixture, &directory);
    wait_for_tui_registration(&fixture, connection);

    let mark = tui.mark();
    tui.send(b"D\r");
    let proposal = peer.wait_for("proposal");
    assert_eq!(proposal["operation"], "permanent_delete");
    peer.stop();
    let aborted = anchor.wait_for("terminal_outcome");
    assert_eq!(aborted["request_id"], proposal["request_id"]);
    assert_eq!(aborted["status"], "aborted");
    assert!(tui.wait_for_text(mark, b"disconnected"));
    assert!(source.exists(), "departing editor caused a delete");

    tui.send(b"\r");
    assert_eq!(anchor.wait_for("terminal_outcome")["status"], "committed");
    assert!(!source.exists());
}
