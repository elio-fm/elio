#![cfg(windows)]

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::mem::{replace, size_of};
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE,
    ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_FAILED,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    EqualSid, GetLengthSid, GetTokenInformation, IsValidSid, PSID, RevertToSelf,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
    ImpersonateNamedPipeClient, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, INFINITE, OpenProcess, OpenProcessToken,
    OpenThreadToken, PROCESS_QUERY_LIMITED_INFORMATION, ResetEvent, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};

const PIPE_BUFFER_SIZE: u32 = 64 * 1024;
const ELECTION_ATTEMPTS: usize = 8;
const ELECTION_WAIT_MS: u32 = 250;
const CLIENT_HELLO: &[u8] = b"elio-ipc-v1\0";
const CLIENT_HELLO_TIMEOUT: Duration = Duration::from_secs(1);
const NAMESPACE_ENV: &str = "ELIO_COORDINATION_NAMESPACE";

pub(super) enum ConnectOrHost {
    Connected(Stream),
    Host(Listener),
}

pub(super) fn connect_or_host() -> io::Result<ConnectOrHost> {
    let owner_sid = process_user_sid()?;
    let sid_string = owner_sid.to_string()?;
    let name = coordination_pipe_name(&sid_string);
    let mut last_error = None;

    for attempt in 0..ELECTION_ATTEMPTS {
        match open_client(&name, &owner_sid) {
            Ok(stream) => return Ok(ConnectOrHost::Connected(stream)),
            Err(error) if error_code(&error) == Some(ERROR_FILE_NOT_FOUND) => {
                match Listener::new(
                    name.clone(),
                    owner_sid.clone(),
                    SecurityDescriptor::for_owner(&sid_string)?,
                ) {
                    Ok(listener) => return Ok(ConnectOrHost::Host(listener)),
                    Err(create_error)
                        if matches!(
                            error_code(&create_error),
                            Some(ERROR_ACCESS_DENIED) | Some(ERROR_PIPE_BUSY)
                        ) =>
                    {
                        last_error = Some(create_error);
                    }
                    Err(create_error) => return Err(create_error),
                }
            }
            Err(error) if error_code(&error) == Some(ERROR_PIPE_BUSY) => {
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }

        if attempt + 1 < ELECTION_ATTEMPTS {
            // A failed wait is expected if the competing first instance disappeared;
            // the next iteration either connects or wins a fresh election.
            unsafe {
                WaitNamedPipeW(name.as_ptr(), ELECTION_WAIT_MS);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| io::Error::other("named-pipe election failed")))
}

pub(super) struct Listener {
    name: Vec<u16>,
    owner_sid: Sid,
    descriptor: SecurityDescriptor,
    pending: OwnedHandle,
    operation_event: OwnedHandle,
    shutdown: Shutdown,
}

impl Listener {
    fn new(name: Vec<u16>, owner_sid: Sid, descriptor: SecurityDescriptor) -> io::Result<Self> {
        let pending = create_server_instance(&name, &descriptor, true)?;
        Ok(Self {
            name,
            owner_sid,
            descriptor,
            pending,
            operation_event: new_event()?,
            shutdown: Shutdown::new()?,
        })
    }

    pub(super) fn accept(&mut self) -> io::Result<Stream> {
        connect_pipe(
            raw_handle(&self.pending),
            &self.operation_event,
            &self.shutdown,
        )?;

        if self.shutdown.is_set()? {
            self.disconnect_pending()?;
            return Err(interrupted());
        }
        if let Err(error) = read_client_hello(
            raw_handle(&self.pending),
            &self.operation_event,
            &self.shutdown,
        ) {
            self.disconnect_pending()?;
            return Err(error);
        }

        match connected_client_sid(raw_handle(&self.pending)) {
            Ok(sid) if sid == self.owner_sid => {}
            Ok(_) => {
                self.disconnect_pending()?;
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "named-pipe client SID does not match the owner",
                ));
            }
            Err(error) => {
                self.disconnect_pending()?;
                return Err(error);
            }
        }

        let next = match create_server_instance(&self.name, &self.descriptor, false) {
            Ok(next) => next,
            Err(error) => {
                self.disconnect_pending()?;
                return Err(error);
            }
        };
        let accepted = replace(&mut self.pending, next);
        Stream::from_handle(accepted)
    }

    pub(super) fn shutdown_handle(&self) -> Shutdown {
        self.shutdown.clone()
    }

    fn disconnect_pending(&self) -> io::Result<()> {
        if unsafe { DisconnectNamedPipe(raw_handle(&self.pending)) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error_code(&error) == Some(ERROR_PIPE_NOT_CONNECTED) {
            Ok(())
        } else {
            Err(error)
        }
    }
}

pub(super) struct Stream {
    handle: OwnedHandle,
    operation_event: OwnedHandle,
    shutdown: Shutdown,
}

impl Stream {
    fn from_handle(handle: OwnedHandle) -> io::Result<Self> {
        Ok(Self {
            handle,
            operation_event: new_event()?,
            shutdown: Shutdown::new()?,
        })
    }

    pub(super) fn try_clone(&self) -> io::Result<Self> {
        let process = unsafe { GetCurrentProcess() };
        let mut duplicate = null_mut();
        if unsafe {
            DuplicateHandle(
                process,
                raw_handle(&self.handle),
                process,
                &mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(duplicate as RawHandle) };
        Ok(Self {
            handle,
            operation_event: new_event()?,
            shutdown: self.shutdown.clone(),
        })
    }

    pub(super) fn shutdown(&self) -> io::Result<()> {
        self.shutdown.shutdown()
    }

    pub(super) fn shutdown_handle(&self) -> Shutdown {
        self.shutdown.clone()
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        read_pipe(
            raw_handle(&self.handle),
            &self.operation_event,
            &self.shutdown,
            buffer,
            INFINITE,
        )
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.shutdown.is_set()? {
            return Err(interrupted());
        }
        let mut overlapped = prepare_overlapped(&self.operation_event)?;
        let length = buffer.len().min(u32::MAX as usize) as u32;
        let started = unsafe {
            WriteFile(
                raw_handle(&self.handle),
                buffer.as_ptr(),
                length,
                null_mut(),
                &mut overlapped,
            )
        };
        let result = if started != 0 {
            completed_bytes(raw_handle(&self.handle), &overlapped)
        } else {
            let error = io::Error::last_os_error();
            if error_code(&error) != Some(ERROR_IO_PENDING) {
                Err(error)
            } else {
                wait_for_operation(
                    raw_handle(&self.handle),
                    &overlapped,
                    &self.operation_event,
                    &self.shutdown,
                    INFINITE,
                )
            }
        };
        result.map(|bytes| bytes as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Shutdown {
    event: Arc<OwnedHandle>,
}

impl Shutdown {
    fn new() -> io::Result<Self> {
        Ok(Self {
            event: Arc::new(new_event()?),
        })
    }

    pub(super) fn shutdown(&self) -> io::Result<()> {
        if unsafe { SetEvent(raw_handle(&self.event)) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn is_set(&self) -> io::Result<bool> {
        match unsafe { WaitForSingleObject(raw_handle(&self.event), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other(
                "unexpected named-pipe shutdown wait result",
            )),
        }
    }
}

#[derive(Clone)]
struct Sid {
    words: Vec<u32>,
}

impl Sid {
    fn copy_from(pointer: PSID) -> io::Result<Self> {
        if pointer.is_null() || unsafe { IsValidSid(pointer) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid user SID",
            ));
        }
        let length = unsafe { GetLengthSid(pointer) } as usize;
        let mut words = vec![0u32; length.div_ceil(size_of::<u32>())];
        unsafe {
            std::ptr::copy_nonoverlapping(pointer.cast::<u8>(), words.as_mut_ptr().cast(), length);
        }
        Ok(Self { words })
    }

    fn as_ptr(&self) -> PSID {
        self.words.as_ptr() as PSID
    }

    fn to_string(&self) -> io::Result<String> {
        let mut pointer = null_mut();
        if unsafe { ConvertSidToStringSidW(self.as_ptr(), &mut pointer) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let allocation = LocalMemory(pointer as usize);
        let mut length = 0;
        while unsafe { *pointer.add(length) } != 0 {
            length += 1;
        }
        let result = String::from_utf16(unsafe { std::slice::from_raw_parts(pointer, length) })
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "user SID is not UTF-16"));
        drop(allocation);
        result
    }
}

impl PartialEq for Sid {
    fn eq(&self, other: &Self) -> bool {
        unsafe { EqualSid(self.as_ptr(), other.as_ptr()) != 0 }
    }
}

impl Eq for Sid {}

struct SecurityDescriptor(LocalMemory);

impl SecurityDescriptor {
    fn for_owner(owner_sid: &str) -> io::Result<Self> {
        let sddl = wide(&format!("O:{owner_sid}D:P(A;;GA;;;{owner_sid})"));
        let mut descriptor = null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(LocalMemory(descriptor as usize)))
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0.0 as *mut c_void
    }
}

struct LocalMemory(usize);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0 as *mut c_void);
        }
    }
}

fn process_user_sid() -> io::Result<Sid> {
    process_sid(unsafe { GetCurrentProcess() })
}

fn process_sid(process: HANDLE) -> io::Result<Sid> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token as RawHandle) };
    token_user_sid(raw_handle(&token))
}

fn connected_server_sid(pipe: HANDLE) -> io::Result<Sid> {
    let mut process_id = 0;
    if unsafe { GetNamedPipeServerProcessId(pipe, &mut process_id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process as RawHandle) };
    process_sid(raw_handle(&process))
}

fn token_user_sid(token: HANDLE) -> io::Result<Sid> {
    let mut required = 0;
    let first = unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut required) };
    let error = io::Error::last_os_error();
    if first != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token information size query unexpectedly succeeded",
        ));
    }
    if error_code(&error) != Some(ERROR_INSUFFICIENT_BUFFER) {
        return Err(error);
    }
    if required < size_of::<TOKEN_USER>() as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token user information is truncated",
        ));
    }

    let mut storage = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            storage.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let user = unsafe { &*storage.as_ptr().cast::<TOKEN_USER>() };
    Sid::copy_from(user.User.Sid)
}

fn connected_client_sid(pipe: HANDLE) -> io::Result<Sid> {
    if unsafe { ImpersonateNamedPipeClient(pipe) } == 0 {
        return Err(io::Error::last_os_error());
    }

    let result = (|| {
        let mut token = null_mut();
        if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(token as RawHandle) };
        token_user_sid(raw_handle(&token))
    })();

    // Continuing under a client's token would be a security boundary failure.
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort();
    }
    result
}

fn create_server_instance(
    name: &[u16],
    descriptor: &SecurityDescriptor,
    first: bool,
) -> io::Result<OwnedHandle> {
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.as_ptr(),
        bInheritHandle: 0,
    };
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER_SIZE,
            PIPE_BUFFER_SIZE,
            0,
            &attributes,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })
    }
}

fn open_pipe_handle(name: &[u16]) -> io::Result<OwnedHandle> {
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })
    }
}

fn open_client(name: &[u16], owner_sid: &Sid) -> io::Result<Stream> {
    let handle = open_pipe_handle(name)?;
    if connected_server_sid(raw_handle(&handle))? != *owner_sid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "named-pipe server SID does not match the owner",
        ));
    }
    let mut stream = Stream::from_handle(handle)?;
    stream.write_all(CLIENT_HELLO)?;
    Ok(stream)
}

fn read_client_hello(
    pipe: HANDLE,
    operation_event: &OwnedHandle,
    shutdown: &Shutdown,
) -> io::Result<()> {
    let deadline = Instant::now() + CLIENT_HELLO_TIMEOUT;
    let mut hello = [0u8; CLIENT_HELLO.len()];
    let mut filled = 0;
    while filled < hello.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "named-pipe client authentication timed out",
            ));
        }
        let wait_ms = remaining.as_millis().max(1) as u32;
        let read = read_pipe(
            pipe,
            operation_event,
            shutdown,
            &mut hello[filled..],
            wait_ms,
        )?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "named-pipe client disconnected before authentication",
            ));
        }
        filled += read;
    }
    if hello != CLIENT_HELLO {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid named-pipe client preamble",
        ));
    }
    Ok(())
}

fn read_pipe(
    pipe: HANDLE,
    operation_event: &OwnedHandle,
    shutdown: &Shutdown,
    buffer: &mut [u8],
    wait_ms: u32,
) -> io::Result<usize> {
    if buffer.is_empty() {
        return Ok(0);
    }
    if shutdown.is_set()? {
        return Err(interrupted());
    }
    let mut overlapped = prepare_overlapped(operation_event)?;
    let length = buffer.len().min(u32::MAX as usize) as u32;
    let started = unsafe {
        ReadFile(
            pipe,
            buffer.as_mut_ptr(),
            length,
            null_mut(),
            &mut overlapped,
        )
    };
    let result = if started != 0 {
        completed_bytes(pipe, &overlapped)
    } else {
        let error = io::Error::last_os_error();
        if error_code(&error) != Some(ERROR_IO_PENDING) {
            Err(error)
        } else {
            wait_for_operation(pipe, &overlapped, operation_event, shutdown, wait_ms)
        }
    };

    match result {
        Err(error)
            if matches!(
                error_code(&error),
                Some(ERROR_BROKEN_PIPE) | Some(ERROR_NO_DATA) | Some(ERROR_PIPE_NOT_CONNECTED)
            ) =>
        {
            Ok(0)
        }
        Err(error) if error_code(&error) == Some(ERROR_OPERATION_ABORTED) => Err(interrupted()),
        result => result.map(|bytes| bytes as usize),
    }
}

fn connect_pipe(
    pipe: HANDLE,
    operation_event: &OwnedHandle,
    shutdown: &Shutdown,
) -> io::Result<()> {
    let mut overlapped = prepare_overlapped(operation_event)?;
    if unsafe { ConnectNamedPipe(pipe, &mut overlapped) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error_code(&error) {
        Some(ERROR_PIPE_CONNECTED) => Ok(()),
        Some(ERROR_IO_PENDING) => {
            wait_for_operation(pipe, &overlapped, operation_event, shutdown, INFINITE).map(|_| ())
        }
        _ => Err(error),
    }
}

fn new_event() -> io::Result<OwnedHandle> {
    let handle = unsafe { CreateEventW(null(), 1, 0, null()) };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })
    }
}

fn prepare_overlapped(event: &OwnedHandle) -> io::Result<OVERLAPPED> {
    if unsafe { ResetEvent(raw_handle(event)) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut overlapped = OVERLAPPED::default();
    overlapped.hEvent = raw_handle(event);
    Ok(overlapped)
}

fn wait_for_operation(
    handle: HANDLE,
    overlapped: &OVERLAPPED,
    operation_event: &OwnedHandle,
    shutdown: &Shutdown,
    wait_ms: u32,
) -> io::Result<u32> {
    let handles = [raw_handle(operation_event), raw_handle(&shutdown.event)];
    match unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, wait_ms) } {
        WAIT_OBJECT_0 => completed_bytes(handle, overlapped),
        value if value == WAIT_OBJECT_0 + 1 => {
            cancel_operation(handle, overlapped);
            Err(interrupted())
        }
        WAIT_TIMEOUT => {
            cancel_operation(handle, overlapped);
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "named-pipe operation timed out",
            ))
        }
        WAIT_FAILED => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other("unexpected named-pipe I/O wait result")),
    }
}

fn cancel_operation(handle: HANDLE, overlapped: &OVERLAPPED) {
    unsafe {
        CancelIoEx(handle, overlapped);
    }
    let mut ignored = 0;
    unsafe {
        GetOverlappedResult(handle, overlapped, &mut ignored, 1);
    }
}

fn completed_bytes(handle: HANDLE, overlapped: &OVERLAPPED) -> io::Result<u32> {
    let mut bytes = 0;
    if unsafe { GetOverlappedResult(handle, overlapped, &mut bytes, 0) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(bytes)
    }
}

fn raw_handle(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle() as HANDLE
}

fn error_code(error: &io::Error) -> Option<u32> {
    error.raw_os_error().map(|code| code as u32)
}

fn interrupted() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "named-pipe operation interrupted",
    )
}

fn coordination_pipe_name(owner_sid: &str) -> Vec<u16> {
    let name = match std::env::var_os(NAMESPACE_ENV) {
        Some(namespace) => {
            let mut hasher = blake3::Hasher::new();
            for unit in namespace.as_os_str().encode_wide() {
                hasher.update(&unit.to_le_bytes());
            }
            format!(
                r"\\.\pipe\elio-coordination-{owner_sid}-{}",
                hasher.finalize().to_hex()
            )
        }
        None => format!(r"\\.\pipe\elio-coordination-{owner_sid}"),
    };
    wide(&name)
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timed_out_preamble_does_not_poison_listener() {
        let owner_sid = process_user_sid().unwrap();
        let owner_string = owner_sid.to_string().unwrap();
        let name = wide(&format!(
            r"\\.\pipe\elio-coordination-timeout-test-{}",
            std::process::id()
        ));
        let descriptor = SecurityDescriptor::for_owner(&owner_string).unwrap();
        let mut listener = Listener::new(name.clone(), owner_sid.clone(), descriptor).unwrap();

        let unauthenticated = open_pipe_handle(&name).unwrap();
        let rejection = listener.accept();
        drop(unauthenticated);
        match rejection {
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::TimedOut),
            Ok(_) => panic!("unauthenticated client was accepted"),
        }

        let client = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match open_client(&name, &owner_sid) {
                    Ok(stream) => break stream,
                    Err(error)
                        if error_code(&error) == Some(ERROR_PIPE_BUSY)
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("listener remained busy after timeout: {error}"),
                }
            }
        });
        let accepted = listener.accept();
        drop(client.join().unwrap());
        match accepted {
            Ok(stream) => drop(stream),
            Err(error) => panic!("listener did not recover after timeout: {error}"),
        }
    }
}
