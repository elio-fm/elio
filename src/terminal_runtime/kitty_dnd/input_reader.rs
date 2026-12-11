use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossterm::{event::Event, terminal};

use super::{KittyDndEvent, Osc72State, parse_osc72_with_state};
use crate::terminal_runtime::{crossterm_parser, input_reader::InputEvent};

const ESCAPE_DELAY: Duration = Duration::from_millis(25);
const PARTIAL_INPUT_TIMEOUT: Duration = Duration::from_secs(1);

pub(in crate::terminal_runtime) struct InputReader {
    receiver: Receiver<io::Result<InputEvent>>,
    paused: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    control: UnixStream,
    thread: Option<JoinHandle<()>>,
    signal: signal_hook::SigId,
    ack: std::sync::Mutex<Receiver<()>>,
}

impl InputReader {
    pub(in crate::terminal_runtime) fn spawn() -> io::Result<Self> {
        let tty = OpenOptions::new().read(true).open("/dev/tty")?;
        set_nonblocking(tty.as_raw_fd())?;
        let (control, control_rx) = UnixStream::pair()?;
        control.set_nonblocking(true)?;
        control_rx.set_nonblocking(true)?;
        let (resize_rx, resize_tx) = UnixStream::pair()?;
        resize_rx.set_nonblocking(true)?;
        let signal = signal_hook::low_level::pipe::register(libc::SIGWINCH, resize_tx)?;
        let (sender, receiver) = mpsc::channel();
        let (ack_tx, ack_rx) = mpsc::channel();
        let paused = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_paused = Arc::clone(&paused);
        let thread_shutdown = Arc::clone(&shutdown);
        let thread = match thread::Builder::new()
            .name("elio-runtime-input".into())
            .spawn(move || {
                if let Err(error) = read_loop(
                    tty,
                    control_rx,
                    resize_rx,
                    &sender,
                    &ack_tx,
                    &thread_paused,
                    &thread_shutdown,
                ) {
                    let _ = sender.send(Err(error));
                }
            }) {
            Ok(thread) => thread,
            Err(error) => {
                signal_hook::low_level::unregister(signal);
                return Err(error);
            }
        };
        Ok(Self {
            receiver,
            paused,
            shutdown,
            control,
            thread: Some(thread),
            signal,
            ack: std::sync::Mutex::new(ack_rx),
        })
    }

    pub(in crate::terminal_runtime) fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        let _ = (&self.control).write_all(&[1]);
        if let Ok(ack) = self.ack.lock() {
            let _ = ack.recv();
        }
    }

    pub(in crate::terminal_runtime) fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> io::Result<Option<InputEvent>> {
        match self.receiver.recv_timeout(timeout) {
            Ok(event) => event.map(Some),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "input reader stopped",
            )),
        }
    }

    pub(in crate::terminal_runtime) fn try_recv(&self) -> io::Result<Option<InputEvent>> {
        match self.receiver.try_recv() {
            Ok(event) => event.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "input reader stopped",
            )),
        }
    }
}

impl Drop for InputReader {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = (&self.control).write_all(&[1]);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        signal_hook::low_level::unregister(self.signal);
    }
}

fn current_terminal_size() -> Option<(u16, u16)> {
    terminal::size().ok()
}

fn drain_signal(stream: &mut UnixStream) -> io::Result<()> {
    let mut buffer = [0; 256];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn read_loop(
    mut tty: std::fs::File,
    mut control: UnixStream,
    mut resize: UnixStream,
    sender: &mpsc::Sender<io::Result<InputEvent>>,
    ack: &mpsc::Sender<()>,
    paused: &AtomicBool,
    shutdown: &AtomicBool,
) -> io::Result<()> {
    let mut buffer = Vec::<u8>::new();
    let mut parser = EventParser::default();
    let mut deadline: Option<Instant> = None;
    let mut last_size = current_terminal_size();
    let mut chunk = [0u8; 4096];
    loop {
        let is_paused = paused.load(Ordering::Acquire);
        let timeout = if is_paused {
            None
        } else {
            deadline.map(|at| at.saturating_duration_since(Instant::now()))
        };
        let ready = wait_for_events(
            tty.as_raw_fd(),
            control.as_raw_fd(),
            resize.as_raw_fd(),
            !is_paused,
            timeout,
        )?;
        if ready[1] {
            drain_signal(&mut control)?;
            if shutdown.load(Ordering::Acquire) {
                return Ok(());
            }
            let _ = ack.send(());
        }
        if ready[2] {
            drain_signal(&mut resize)?;
        }
        if paused.load(Ordering::Acquire) {
            continue;
        }
        // Check after resume as well as SIGWINCH: the child may have resized the tty.
        if (ready[1] || ready[2])
            && let Some(size) = current_terminal_size()
            && last_size != Some(size)
        {
            last_size = Some(size);
            if sender
                .send(Ok(InputEvent::Terminal(Event::Resize(size.0, size.1))))
                .is_err()
            {
                return Ok(());
            }
        }
        if ready[0] {
            // Return to poll periodically under sustained input so resize and
            // control events cannot be starved by a continuously readable tty.
            for _ in 0..16 {
                if paused.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                    break;
                }
                match tty.read(&mut chunk) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "terminal input closed",
                        ));
                    }
                    Ok(count) => {
                        // The existing parser consumes one event at a time; frame incrementally
                        // in memory so adjacent keys, mouse events and OSC messages survive.
                        feed_chunk(&mut parser, &mut buffer, sender, &chunk[..count]);
                        deadline = (!buffer.is_empty()).then(|| {
                            Instant::now()
                                + if buffer == [0x1b] {
                                    ESCAPE_DELAY
                                } else {
                                    PARTIAL_INPUT_TIMEOUT
                                }
                        });
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            if buffer == [0x1b] {
                parse_buffer(&mut parser, &mut buffer, sender, false);
            } else {
                // Drop an abandoned incomplete sequence rather than blocking all future input.
                buffer.clear();
                parser = EventParser::default();
            }
            deadline = None;
        }
    }
}

fn feed_chunk(
    parser: &mut EventParser,
    buffer: &mut Vec<u8>,
    sender: &mpsc::Sender<io::Result<InputEvent>>,
    chunk: &[u8],
) {
    for &byte in chunk {
        buffer.push(byte);
        // OSC and bracketed paste may contain arbitrarily long payloads. Wait for
        // their terminators without repeatedly scanning or decoding each prefix.
        if buffer.starts_with(b"\x1b]") && byte != 7 && !buffer.ends_with(b"\x1b\\") {
            continue;
        }
        if buffer.starts_with(b"\x1b[200~") && !buffer.ends_with(b"\x1b[201~") {
            continue;
        }
        parse_buffer(parser, buffer, sender, true);
    }
}

#[cfg(not(target_os = "macos"))]
fn wait_for_events(
    tty: RawFd,
    control: RawFd,
    resize: RawFd,
    read_tty: bool,
    timeout: Option<Duration>,
) -> io::Result<[bool; 3]> {
    let mut fds = [
        libc::pollfd {
            fd: if read_tty { tty } else { -1 },
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: control,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: resize,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let timeout_ms = timeout.map_or(-1, |d| {
        d.as_millis()
            .saturating_add(u128::from(d.subsec_nanos() % 1_000_000 != 0))
            .min(i32::MAX as u128) as i32
    });
    // SAFETY: fds is a valid mutable array for the duration of poll.
    let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok([false; 3]);
        }
        return Err(error);
    }
    Ok(fds.map(|fd| fd.revents != 0))
}

#[cfg(target_os = "macos")]
fn wait_for_events(
    tty: RawFd,
    control: RawFd,
    resize: RawFd,
    read_tty: bool,
    timeout: Option<Duration>,
) -> io::Result<[bool; 3]> {
    let fds = [if read_tty { tty } else { -1 }, control, resize];
    if fds.iter().any(|fd| *fd >= libc::FD_SETSIZE as RawFd) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "terminal descriptor exceeds select limit",
        ));
    }
    // SAFETY: fd_set is initialized before use; each nonnegative fd is within FD_SETSIZE.
    unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut set);
        for &fd in &fds {
            if fd >= 0 {
                libc::FD_SET(fd, &mut set);
            }
        }
        let mut tv = timeout.map(|d| libc::timeval {
            tv_sec: d.as_secs().min(i64::MAX as u64) as _,
            tv_usec: d.subsec_micros() as _,
        });
        let result = libc::select(
            fds.iter().copied().max().unwrap_or(0) + 1,
            &mut set,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            tv.as_mut().map_or(std::ptr::null_mut(), |v| v),
        );
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok([false; 3]);
            }
            return Err(error);
        }
        Ok(fds.map(|fd| fd >= 0 && libc::FD_ISSET(fd, &set)))
    }
}

fn parse_buffer(
    parser_state: &mut EventParser,
    buffer: &mut Vec<u8>,
    sender: &mpsc::Sender<io::Result<InputEvent>>,
    input_available: bool,
) {
    loop {
        if buffer.is_empty() {
            return;
        }
        let len_before = buffer.len();
        match parse_event(parser_state, buffer, input_available) {
            Ok(Some(event)) => {
                if buffer.len() == len_before {
                    buffer.clear();
                }
                let _ = sender.send(Ok(event));
            }
            Ok(None) => {
                if buffer.len() != len_before && !buffer.is_empty() {
                    continue;
                }
                return;
            }
            Err(error) => {
                buffer.clear();
                if !is_unsupported_input_sequence(&error) {
                    let _ = sender.send(Err(error));
                }
            }
        }
    }
}

fn is_unsupported_input_sequence(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Other && error.to_string() == "Could not parse an event."
}

fn set_nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: fcntl is called with a live /dev/tty fd and does not retain pointers.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: same fd; OR-ing O_NONBLOCK preserves existing flags.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Default)]
struct EventParser {
    kitty_dnd: KittyDndParser,
}

fn parse_event(
    parser: &mut EventParser,
    buffer: &mut Vec<u8>,
    input_available: bool,
) -> io::Result<Option<InputEvent>> {
    let len_before_dnd = buffer.len();
    if let Some(event) = parser.kitty_dnd.parse(buffer) {
        return Ok(Some(InputEvent::KittyDnd(event)));
    }
    if buffer.len() != len_before_dnd {
        return Ok(None);
    }
    if buffer.is_empty() {
        return Ok(None);
    }
    if starts_with_osc(buffer) && osc_end(buffer).is_none() {
        return Ok(None);
    }
    match crossterm_parser::parse_event(buffer, input_available) {
        Ok(Some(crossterm_parser::InternalEvent::Event(event))) => {
            Ok(Some(InputEvent::Terminal(event)))
        }
        Ok(Some(_)) => Ok(None),
        Ok(None) => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Default)]
struct KittyDndParser {
    state: Osc72State,
}

impl KittyDndParser {
    fn parse(&mut self, buffer: &mut Vec<u8>) -> Option<KittyDndEvent> {
        if !buffer.starts_with(b"\x1b]72;") {
            return None;
        }
        let end = osc_end(buffer)?;
        let sequence: Vec<u8> = buffer.drain(..end).collect();
        parse_osc72_with_state(&sequence, &mut self.state)
    }
}

fn starts_with_osc(buffer: &[u8]) -> bool {
    buffer.starts_with(b"\x1b]")
}

fn osc_end(buffer: &[u8]) -> Option<usize> {
    let mut index = 0;
    while index < buffer.len() {
        if buffer[index] == b'\x07' {
            return Some(index + 1);
        }
        if buffer[index] == b'\x1b' && buffer.get(index + 1) == Some(&b'\\') {
            return Some(index + 2);
        }
        index += 1;
    }
    None
}

#[cfg(test)]
#[path = "tests/input_reader.rs"]
mod tests;
