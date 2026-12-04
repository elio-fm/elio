use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::{elio, temp_path};

#[cfg(target_os = "macos")]
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_os = "macos"))]
const TIMEOUT: Duration = Duration::from_secs(5);

pub struct Fixture {
    root: PathBuf,
    runtime: PathBuf,
    config_home: PathBuf,
    data_home: PathBuf,
    cache_home: PathBuf,
    home: PathBuf,
    config: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let root = temp_path("coordination");
        #[cfg(target_os = "macos")]
        let root = PathBuf::from("/private/tmp").join(root.file_name().unwrap());
        #[cfg(windows)]
        let root = root
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(root.file_name().unwrap());
        let runtime = root.join("runtime");
        let config_home = root.join("config");
        let data_home = root.join("data");
        let cache_home = root.join("cache");
        let home = root.join("home");
        for path in [
            &root,
            &runtime,
            &config_home,
            &data_home,
            &cache_home,
            &home,
        ] {
            fs::create_dir_all(path).unwrap();
            set_private_permissions(path);
        }
        let config = root.join("config.toml");
        #[cfg(target_os = "macos")]
        let config_contents = "[coordination]\npreflight_timeout_ms = 4000\n";
        #[cfg(not(target_os = "macos"))]
        let config_contents = "[coordination]\npreflight_timeout_ms = 1000\n";
        fs::write(&config, config_contents).unwrap();
        Self {
            root,
            runtime,
            config_home,
            data_home,
            cache_home,
            home,
            config,
        }
    }

    pub fn configure(&self, command: &mut Command) {
        command
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_DATA_HOME", &self.data_home)
            .env("XDG_CACHE_HOME", &self.cache_home)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("LOCALAPPDATA", &self.data_home)
            .env("APPDATA", &self.config_home)
            .env("ELIO_COORDINATION_NAMESPACE", &self.root)
            .env("TERM", "xterm-256color")
            .env_remove("KITTY_WINDOW_ID")
            .env_remove("ELIO_IMAGE_PREVIEWS");
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn runtime(&self) -> &Path {
        &self.runtime
    }
    pub fn namespace(&self) -> &std::ffi::OsStr {
        self.root.as_os_str()
    }

    #[cfg(windows)]
    pub fn pipe_path(&self, owner_sid: &str) -> String {
        use std::os::windows::ffi::OsStrExt;

        let mut hasher = blake3::Hasher::new();
        for unit in self.namespace().encode_wide() {
            hasher.update(&unit.to_le_bytes());
        }
        format!(
            r"\\.\pipe\elio-coordination-{owner_sid}-{}",
            hasher.finalize().to_hex()
        )
    }

    pub fn config(&self) -> &Path {
        &self.config
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
fn set_private_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(not(unix))]
fn set_private_permissions(_path: &Path) {}

pub struct IpcClient {
    child: Option<Child>,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Value>,
    reader: Option<JoinHandle<()>>,
}

impl IpcClient {
    pub fn spawn(fixture: &Fixture, name: &str, capabilities: &[&str]) -> Self {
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
        let reader = thread::spawn(move || {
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
            child: Some(child),
            input: Some(input),
            frames,
            reader: Some(reader),
        };
        client.send(json!({
            "version": 1,
            "type": "hello",
            "client_name": name,
            "capabilities": capabilities,
        }));
        client
    }

    pub fn send(&mut self, frame: Value) {
        let input = self.input.as_mut().unwrap();
        serde_json::to_writer(&mut *input, &frame).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Value, mpsc::RecvTimeoutError> {
        self.frames.recv_timeout(timeout)
    }

    pub fn wait_for(&self, message_type: &str) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for {message_type}");
            let frame = self
                .frames
                .recv_timeout(remaining)
                .unwrap_or_else(|error| panic!("waiting for {message_type}: {error}"));
            if frame["type"] == message_type {
                return frame;
            }
            assert_ne!(frame["type"], "error", "broker error: {frame}");
        }
    }

    pub fn ready(&self) -> Value {
        self.wait_for("ready")
    }

    pub fn stop(&mut self) -> ExitStatus {
        self.input.take();
        self.finish(false)
    }

    pub fn kill(&mut self) -> ExitStatus {
        self.input.take();
        self.finish(true)
    }

    fn finish(&mut self, kill: bool) -> ExitStatus {
        let Some(child) = self.child.as_mut() else {
            panic!("coordination helper already stopped");
        };
        if kill {
            let _ = child.kill();
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                break child.wait().unwrap();
            }
            thread::sleep(Duration::from_millis(10));
        };
        self.child.take();
        if let Some(reader) = self.reader.take() {
            reader.join().unwrap();
        }
        status
    }
}

impl Drop for IpcClient {
    fn drop(&mut self) {
        if self.child.is_some() {
            let _ = self.stop();
        }
    }
}
