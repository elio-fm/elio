use super::{
    coordination::{Fixture, IpcClient},
    elio,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    os::fd::FromRawFd,
    process::{Child, Stdio},
};
use unicode_width::UnicodeWidthChar;

#[cfg(target_os = "macos")]
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_os = "macos"))]
const TIMEOUT: Duration = Duration::from_secs(5);
const ROWS: usize = 30;
const COLUMNS: usize = 120;
#[cfg(target_os = "freebsd")]
static OPENPTY_LOCK: Mutex<()> = Mutex::new(());

struct TerminalScreen {
    cells: Vec<Vec<char>>,
    row: usize,
    column: usize,
}

impl TerminalScreen {
    fn from_output(output: &[u8]) -> Self {
        let mut screen = Self {
            cells: vec![vec![' '; COLUMNS]; ROWS],
            row: 0,
            column: 0,
        };
        let mut index = 0;
        while index < output.len() {
            match output[index] {
                b'\x1b' => {
                    index += 1;
                    match output.get(index) {
                        Some(b'[') => {
                            index += 1;
                            let start = index;
                            while output
                                .get(index)
                                .is_some_and(|byte| !(0x40..=0x7e).contains(byte))
                            {
                                index += 1;
                            }
                            let Some(&command) = output.get(index) else {
                                break;
                            };
                            screen.apply_csi(command, &output[start..index]);
                            index += 1;
                        }
                        Some(b']' | b'P' | b'_' | b'^') => {
                            index += 1;
                            while index < output.len() {
                                if output[index] == b'\x07' {
                                    index += 1;
                                    break;
                                }
                                if output[index] == b'\x1b' && output.get(index + 1) == Some(&b'\\')
                                {
                                    index += 2;
                                    break;
                                }
                                index += 1;
                            }
                        }
                        Some(b'c') => {
                            screen.clear();
                            index += 1;
                        }
                        Some(b'(' | b')') => index = (index + 2).min(output.len()),
                        Some(_) => index += 1,
                        None => break,
                    }
                }
                b'\r' => {
                    screen.column = 0;
                    index += 1;
                }
                b'\n' => {
                    screen.line_feed();
                    index += 1;
                }
                byte if byte < b' ' || byte == 0x7f => index += 1,
                byte => {
                    let length = match byte {
                        0x00..=0x7f => 1,
                        0xc0..=0xdf => 2,
                        0xe0..=0xef => 3,
                        0xf0..=0xf7 => 4,
                        _ => {
                            index += 1;
                            continue;
                        }
                    };
                    let Some(encoded) = output.get(index..index + length) else {
                        break;
                    };
                    if let Ok(text) = std::str::from_utf8(encoded)
                        && let Some(character) = text.chars().next()
                    {
                        screen.write(character);
                    }
                    index += length;
                }
            }
        }
        screen
    }

    fn contains(&self, text: &str) -> bool {
        self.cells
            .iter()
            .any(|row| row.iter().collect::<String>().contains(text))
    }

    fn apply_csi(&mut self, command: u8, encoded: &[u8]) {
        let parameter = |index, default| {
            encoded
                .split(|byte| *byte == b';')
                .nth(index)
                .and_then(|value| {
                    value
                        .iter()
                        .skip_while(|byte| !byte.is_ascii_digit())
                        .take_while(|byte| byte.is_ascii_digit())
                        .try_fold(0_usize, |number, byte| {
                            number
                                .checked_mul(10)?
                                .checked_add(usize::from(*byte - b'0'))
                        })
                })
                .filter(|value| *value != 0)
                .unwrap_or(default)
        };
        match command {
            b'H' | b'f' => {
                self.row = parameter(0, 1).saturating_sub(1).min(ROWS - 1);
                self.column = parameter(1, 1).saturating_sub(1).min(COLUMNS - 1);
            }
            b'G' => self.column = parameter(0, 1).saturating_sub(1).min(COLUMNS - 1),
            b'd' => self.row = parameter(0, 1).saturating_sub(1).min(ROWS - 1),
            b'A' => self.row = self.row.saturating_sub(parameter(0, 1)),
            b'B' => self.row = (self.row + parameter(0, 1)).min(ROWS - 1),
            b'C' => self.column = (self.column + parameter(0, 1)).min(COLUMNS - 1),
            b'D' => self.column = self.column.saturating_sub(parameter(0, 1)),
            b'J' if parameter(0, 0) >= 2 => self.clear(),
            _ => {}
        }
    }

    fn write(&mut self, character: char) {
        let width = UnicodeWidthChar::width(character).unwrap_or(0);
        if width == 0 {
            return;
        }
        if self.column >= COLUMNS {
            self.column = 0;
            self.line_feed();
        }
        self.cells[self.row][self.column] = character;
        for offset in 1..width {
            if self.column + offset < COLUMNS {
                self.cells[self.row][self.column + offset] = ' ';
            }
        }
        self.column += width;
    }

    fn line_feed(&mut self) {
        if self.row + 1 < ROWS {
            self.row += 1;
        } else {
            self.cells.rotate_left(1);
            self.cells[ROWS - 1].fill(' ');
        }
    }

    fn clear(&mut self) {
        for row in &mut self.cells {
            row.fill(' ');
        }
        self.row = 0;
        self.column = 0;
    }
}

pub struct Tui {
    #[cfg(unix)]
    child: Child,
    #[cfg(windows)]
    process: conpty::Process,
    input: File,
    transcript: Arc<(Mutex<Vec<u8>>, Condvar)>,
}

impl Tui {
    pub fn spawn(fixture: &Fixture, directory: &Path) -> Self {
        #[cfg(unix)]
        let (child, input, mut output) = spawn_unix(fixture, directory);
        #[cfg(windows)]
        let (process, input, mut output) = conpty::spawn(fixture, directory);
        let transcript = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let transcript_copy = Arc::clone(&transcript);
        thread::spawn(move || {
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
        Self {
            #[cfg(unix)]
            child,
            #[cfg(windows)]
            process,
            input,
            transcript,
        }
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.input.write_all(bytes).unwrap();
        self.input.flush().unwrap();
    }

    pub fn mark(&self) -> usize {
        self.transcript.0.lock().unwrap().len()
    }

    #[cfg(windows)]
    pub fn screen_contains(&self, text: &str) -> bool {
        TerminalScreen::from_output(&self.transcript.0.lock().unwrap()).contains(text)
    }

    pub fn wait_for_screen_text(&self, mark: usize, text: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let (bytes, changed) = &*self.transcript;
        let mut bytes = bytes.lock().unwrap();
        loop {
            if bytes.len() > mark && TerminalScreen::from_output(&bytes).contains(text) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                #[cfg(any(windows, target_os = "macos"))]
                eprintln!(
                    "TUI did not render {text:?}: {} bytes captured, tail: {:?}",
                    bytes.len(),
                    String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(200)..])
                );
                return false;
            }
            bytes = changed.wait_timeout(bytes, remaining).unwrap().0;
        }
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        #[cfg(windows)]
        self.process.stop();
    }
}

#[cfg(unix)]
fn spawn_unix(fixture: &Fixture, directory: &Path) -> (Child, File, File) {
    let mut master = 0;
    let mut slave = 0;
    let size = libc::winsize {
        ws_row: ROWS as u16,
        ws_col: COLUMNS as u16,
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
    assert!(controlling_tty >= 0);
    let slave_file = unsafe { File::from_raw_fd(slave) };
    let stdout = slave_file.try_clone().unwrap();
    let master_file = unsafe { File::from_raw_fd(master) };
    let input = master_file.try_clone().unwrap();

    let mut command = elio();
    fixture.configure(&mut command);
    command
        .arg("--config")
        .arg(fixture.config())
        .arg(directory)
        .stdin(Stdio::from(slave_file))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::null());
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
    (child, input, master_file)
}

pub fn connection_number(ready: &Value) -> u64 {
    ready["connection_id"]
        .as_str()
        .and_then(|id| id.strip_prefix("connection-"))
        .and_then(|id| id.parse().ok())
        .unwrap()
}

pub fn wait_for_tui_registration(fixture: &Fixture, mut last_connection: u64) -> u64 {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let mut probe = IpcClient::spawn(fixture, "registration-probe", &[]);
        let connection = connection_number(&probe.ready());
        probe.stop();
        if connection > last_connection + 1 {
            thread::sleep(Duration::from_millis(100));
            return connection;
        }
        last_connection = connection;
        assert!(Instant::now() < deadline, "TUI did not register");
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn finish_operation(client: &IpcClient, operation_id: &Value) -> (Vec<Value>, Value) {
    let deadline = Instant::now() + TIMEOUT;
    let mut events = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for terminal outcome"
        );
        let frame = client.recv_timeout(remaining).unwrap();
        assert_ne!(frame["type"], "error", "broker error: {frame}");
        if frame["type"] == "verified_event" && frame["operation_id"] == *operation_id {
            events.push(frame);
        } else if frame["type"] == "terminal_outcome" && frame["operation_id"] == *operation_id {
            return (events, frame);
        }
    }
}

#[cfg(unix)]
pub fn native_path(path: &Path) -> Value {
    use std::os::unix::ffi::OsStrExt as _;

    json!({
        "encoding": "unix_bytes",
        "data": STANDARD.encode(path.as_os_str().as_bytes()),
    })
}

#[cfg(windows)]
pub fn native_path(path: &Path) -> Value {
    use std::os::windows::ffi::OsStrExt as _;

    let bytes = path
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    json!({
        "encoding": "windows_utf16le",
        "data": STANDARD.encode(bytes),
    })
}

#[cfg(windows)]
mod conpty {
    use super::{COLUMNS, Fixture, Path, ROWS, elio};
    use std::{
        ffi::{OsStr, c_void},
        fs::File,
        mem::size_of,
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        process::Command,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON},
            Pipes::CreatePipe,
            Threading::{
                CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
                EXTENDED_STARTUPINFO_PRESENT, INFINITE, InitializeProcThreadAttributeList,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
                STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
            },
        },
    };

    struct Handle(HANDLE);

    impl Handle {
        fn into_file(mut self) -> File {
            let handle = self.0;
            self.0 = null_mut();
            unsafe { File::from_raw_handle(handle) }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct PseudoConsole(HPCON);

    impl Drop for PseudoConsole {
        fn drop(&mut self) {
            unsafe {
                ClosePseudoConsole(self.0);
            }
        }
    }

    pub(super) struct Process {
        process: Handle,
        _console: PseudoConsole,
        stopped: bool,
    }

    impl Process {
        pub(super) fn stop(&mut self) {
            if self.stopped {
                return;
            }
            self.stopped = true;
            unsafe {
                TerminateProcess(self.process.0, 1);
                WaitForSingleObject(self.process.0, INFINITE);
            }
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            self.stop();
        }
    }

    pub(super) fn spawn(fixture: &Fixture, directory: &Path) -> (Process, File, File) {
        let (input_read, input_write) = pipe();
        let (output_read, output_write) = pipe();
        let mut console = 0;
        let result = unsafe {
            CreatePseudoConsole(
                COORD {
                    X: COLUMNS as i16,
                    Y: ROWS as i16,
                },
                input_read.0,
                output_write.0,
                0,
                &mut console,
            )
        };
        assert!(result >= 0, "CreatePseudoConsole failed: {result:#x}");
        let console = PseudoConsole(console);

        let mut attribute_bytes = 0;
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attribute_bytes);
        }
        assert!(attribute_bytes > 0);
        let mut attribute_storage = vec![0_usize; attribute_bytes.div_ceil(size_of::<usize>())];
        let attributes = attribute_storage.as_mut_ptr().cast();
        assert_ne!(
            unsafe { InitializeProcThreadAttributeList(attributes, 1, 0, &mut attribute_bytes) },
            0,
            "InitializeProcThreadAttributeList failed: {}",
            std::io::Error::last_os_error()
        );
        assert_ne!(
            unsafe {
                UpdateProcThreadAttribute(
                    attributes,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    console.0 as *const c_void,
                    size_of::<HPCON>(),
                    null_mut(),
                    null(),
                )
            },
            0,
            "UpdateProcThreadAttribute failed: {}",
            std::io::Error::last_os_error()
        );

        let mut configured = elio();
        fixture.configure(&mut configured);
        configured
            .arg("--config")
            .arg(fixture.config())
            .arg(directory);
        let executable = configured.get_program().to_owned();
        let mut command_line =
            command_line(std::iter::once(configured.get_program()).chain(configured.get_args()));
        let executable = wide_nul(&executable);
        let environment = environment_block(&configured);
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = attributes;
        let mut info = PROCESS_INFORMATION::default();
        let created = unsafe {
            CreateProcessW(
                executable.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                null(),
                &startup.StartupInfo,
                &mut info,
            )
        };
        unsafe {
            DeleteProcThreadAttributeList(attributes);
        }
        assert_ne!(
            created,
            0,
            "CreateProcessW failed: {}",
            std::io::Error::last_os_error()
        );
        drop(input_read);
        drop(output_write);
        drop(Handle(info.hThread));

        (
            Process {
                process: Handle(info.hProcess),
                _console: console,
                stopped: false,
            },
            input_write.into_file(),
            output_read.into_file(),
        )
    }

    fn pipe() -> (Handle, Handle) {
        let mut read = null_mut();
        let mut write = null_mut();
        assert_ne!(
            unsafe { CreatePipe(&mut read, &mut write, null(), 0) },
            0,
            "CreatePipe failed: {}",
            std::io::Error::last_os_error()
        );
        (Handle(read), Handle(write))
    }

    fn wide_nul(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(Some(0)).collect()
    }

    fn command_line<'a>(arguments: impl IntoIterator<Item = &'a OsStr>) -> Vec<u16> {
        let mut line = Vec::new();
        for (index, argument) in arguments.into_iter().enumerate() {
            if index != 0 {
                line.push(b' ' as u16);
            }
            line.push(b'"' as u16);
            let mut backslashes = 0;
            for unit in argument.encode_wide() {
                if unit == b'\\' as u16 {
                    backslashes += 1;
                } else {
                    line.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
                    if unit == b'"' as u16 {
                        line.extend(std::iter::repeat_n(b'\\' as u16, backslashes + 1));
                    }
                    line.push(unit);
                    backslashes = 0;
                }
            }
            line.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2));
            line.push(b'"' as u16);
        }
        line.push(0);
        line
    }

    fn environment_block(command: &Command) -> Vec<u16> {
        let mut variables = std::env::vars_os().collect::<Vec<_>>();
        for (name, value) in command.get_envs() {
            variables.retain(|(key, _)| {
                !key.to_string_lossy()
                    .eq_ignore_ascii_case(&name.to_string_lossy())
            });
            if let Some(value) = value {
                variables.push((name.to_owned(), value.to_owned()));
            }
        }
        variables.sort_unstable_by(|(left, _), (right, _)| {
            left.to_string_lossy()
                .to_ascii_lowercase()
                .cmp(&right.to_string_lossy().to_ascii_lowercase())
        });
        let mut block = Vec::new();
        for (name, value) in variables {
            block.extend(name.encode_wide());
            block.push(b'=' as u16);
            block.extend(value.encode_wide());
            block.push(0);
        }
        block.push(0);
        block
    }
}
