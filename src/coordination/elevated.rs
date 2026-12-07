use super::{
    path::NativePath,
    protocol::{
        ConnectionId, PreflightReply, PreflightResult, PreflightVerdict, Proposal, ProtocolError,
        Reconciliation, ReconciliationReason, VerifiedEvent, VerifiedItem, WireMessage,
        read_json_line, write_json_line,
    },
};
use crate::elevated_session::{InvokingUser, prepare};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, BufReader},
    os::{
        fd::{FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
};

const RELAY_UID_ENV: &str = "ELIO_COORDINATION_RELAY_UID";
const RELAY_CONNECTION_ID: &str = "elevated-relay";
const PRIVATE_PATH_REASON: &str = "invoking user cannot inspect an operation path";
const PRIVATE_REPLY_ERROR: &str = "invoking user cannot inspect preflight reply path";
const UNSAFE_REPLY_REASON: &str = "elevated safety client reported an unsafe operation";
const UNABLE_REPLY_REASON: &str = "elevated safety client could not inspect the operation";
const MAX_FILTERED_PROPOSALS: usize = 1024;

pub(crate) fn protection_unavailable(verdict: &PreflightVerdict) -> bool {
    matches!(
        verdict,
        PreflightVerdict::UnableToCheck {
            connection_id,
            reason,
            ..
        } if connection_id.0 == RELAY_CONNECTION_ID && reason == PRIVATE_PATH_REASON
    )
}

pub(crate) fn connect_as_invoking_user(user: &InvokingUser) -> io::Result<UnixStream> {
    if user.uid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid invoking user",
        ));
    }
    let (parent, child_socket) = UnixStream::pair()?;
    let child_stdin: OwnedFd = child_socket.try_clone()?.into();
    let child_stdout: OwnedFd = child_socket.into();
    let mut command = Command::new(env::current_exe()?);
    command
        .arg("--internal-ipc-relay")
        .stdin(Stdio::from(child_stdin))
        .stdout(Stdio::from(child_stdout))
        .stderr(Stdio::null())
        .env(RELAY_UID_ENV, user.uid.to_string());
    prepare(&mut command, user, Some(&user.home))?;

    let (started_tx, started_rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("elio-elevated-relay-child".into())
        .spawn(move || match command.spawn() {
            Ok(mut child) => {
                let _ = started_tx.send(Ok(()));
                let _ = child.wait();
            }
            Err(error) => {
                let _ = started_tx.send(Err(error));
            }
        })?;
    started_rx
        .recv()
        .map_err(|_| io::Error::other("coordination relay launcher stopped"))??;
    Ok(parent)
}

pub(crate) fn run_relay() -> anyhow::Result<()> {
    validate_relay_credentials()?;
    let root_reader = duplicate_stdio_socket(libc::STDIN_FILENO)?;
    let root_writer = Arc::new(Mutex::new(duplicate_stdio_socket(libc::STDOUT_FILENO)?));
    let broker = super::join_broker()
        .map_err(|_| io::Error::other("invoking-user coordination broker unavailable"))?;
    let broker_reader = broker.try_clone()?;
    let root_shutdown = root_reader.try_clone()?;
    let broker_shutdown = broker.try_clone()?;

    let incoming_writer = Arc::clone(&root_writer);
    let incoming = thread::Builder::new()
        .name("elio-elevated-relay-reader".into())
        .spawn(move || {
            let result = relay_from_broker(broker_reader, incoming_writer);
            let _ = broker_shutdown.shutdown(std::net::Shutdown::Both);
            let _ = root_shutdown.shutdown(std::net::Shutdown::Both);
            result
        })?;

    let outgoing = relay_from_root(root_reader, broker, root_writer);
    let incoming = incoming
        .join()
        .map_err(|_| io::Error::other("coordination relay reader stopped"))?;
    match (outgoing, incoming) {
        (Err(error), _) if !is_disconnect(&error) => Err(error.into()),
        (_, Err(error)) if !is_disconnect(&error) => Err(error.into()),
        _ => Ok(()),
    }
}

fn validate_relay_credentials() -> io::Result<()> {
    let expected_uid = env::var(RELAY_UID_ENV)
        .ok()
        .and_then(|value| value.parse::<libc::uid_t>().ok())
        .filter(|uid| *uid != 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "invalid relay identity"))?;
    let valid = unsafe { libc::getuid() == expected_uid && libc::geteuid() == expected_uid };
    if !valid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid relay identity",
        ));
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        let (mut real, mut effective, mut saved) = (0, 0, 0);
        if unsafe { libc::getresuid(&mut real, &mut effective, &mut saved) } != 0
            || (real, effective, saved) != (expected_uid, expected_uid, expected_uid)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "invalid relay identity",
            ));
        }
    }
    Ok(())
}

fn duplicate_stdio_socket(fd: RawFd) -> io::Result<UnixStream> {
    let duplicate = unsafe { libc::dup(fd) };
    if duplicate == -1 {
        return Err(io::Error::last_os_error());
    }
    let stream = unsafe { UnixStream::from_raw_fd(duplicate) };
    stream.peer_addr().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "coordination relay requires socket standard I/O",
        )
    })?;
    Ok(stream)
}

enum RootMessage {
    Broker(WireMessage),
    Root(WireMessage),
    Drop,
}

fn relay_from_root(
    stream: UnixStream,
    mut broker: UnixStream,
    root_writer: Arc<Mutex<UnixStream>>,
) -> io::Result<()> {
    let root_shutdown = stream.try_clone()?;
    let broker_shutdown = broker.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut filtered = BTreeSet::new();
    let result = (|| {
        while let Some(message) = read_frame(&mut reader)? {
            match filter_root_message(message, &mut filtered)? {
                RootMessage::Broker(message) => write_frame(&mut broker, &message)?,
                RootMessage::Root(message) => {
                    let mut writer = root_writer
                        .lock()
                        .map_err(|_| io::Error::other("coordination relay writer stopped"))?;
                    write_frame(&mut *writer, &message)?;
                }
                RootMessage::Drop => {}
            }
        }
        Ok(())
    })();
    let _ = broker_shutdown.shutdown(std::net::Shutdown::Both);
    let _ = root_shutdown.shutdown(std::net::Shutdown::Both);
    result
}

fn relay_from_broker(stream: UnixStream, root_writer: Arc<Mutex<UnixStream>>) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    while let Some(message) = read_frame(&mut reader)? {
        let mut writer = root_writer
            .lock()
            .map_err(|_| io::Error::other("coordination relay writer stopped"))?;
        write_frame(&mut *writer, &message)?;
    }
    Ok(())
}

fn filter_root_message(
    message: WireMessage,
    filtered: &mut BTreeSet<super::protocol::RequestId>,
) -> io::Result<RootMessage> {
    Ok(match message {
        WireMessage::Proposal(proposal) => {
            let Some(private_path) = private_proposal_path(&proposal) else {
                return Ok(RootMessage::Broker(WireMessage::Proposal(proposal)));
            };
            if filtered.len() >= MAX_FILTERED_PROPOSALS && !filtered.contains(&proposal.request_id)
            {
                return Err(io::Error::other("too many filtered coordination proposals"));
            }
            filtered.insert(proposal.request_id.clone());
            RootMessage::Root(WireMessage::PreflightResult(PreflightResult {
                request_id: proposal.request_id,
                verdict: PreflightVerdict::UnableToCheck {
                    connection_id: ConnectionId::new(RELAY_CONNECTION_ID),
                    path: private_path,
                    reason: PRIVATE_PATH_REASON.into(),
                },
            }))
        }
        WireMessage::PreflightReply(reply) => {
            RootMessage::Broker(WireMessage::PreflightReply(filter_preflight_reply(reply)?))
        }
        WireMessage::TerminalOutcome(outcome) if filtered.remove(&outcome.request_id) => {
            RootMessage::Drop
        }
        WireMessage::TerminalOutcome(mut outcome) => {
            outcome.reason = None;
            RootMessage::Broker(WireMessage::TerminalOutcome(outcome))
        }
        WireMessage::VerifiedEvent(event) if !verified_event_is_inspectable(&event) => {
            RootMessage::Broker(WireMessage::Reconciliation(Reconciliation {
                reason: ReconciliationReason::UncertainOutcome {
                    origin_id: event.origin_id,
                    operation_id: event.operation_id,
                },
                roots: Vec::new(),
            }))
        }
        WireMessage::Reconciliation(mut reconciliation) => {
            if reconciliation
                .roots
                .iter()
                .any(|root| !path_is_inspectable(root.as_path(), true, false))
            {
                reconciliation.roots.clear();
            }
            RootMessage::Broker(WireMessage::Reconciliation(reconciliation))
        }
        message => RootMessage::Broker(message),
    })
}

fn filter_preflight_reply(mut reply: PreflightReply) -> io::Result<PreflightReply> {
    let path = match &mut reply {
        PreflightReply::Safe { .. } => return Ok(reply),
        PreflightReply::Unsafe { path, reason, .. } => {
            *reason = UNSAFE_REPLY_REASON.into();
            path
        }
        PreflightReply::UnableToCheck { path, reason, .. } => {
            *reason = UNABLE_REPLY_REASON.into();
            path
        }
    };
    let inspectable = parent_is_inspectable(path.as_path())
        && match fs::symlink_metadata(path.as_path()) {
            Ok(_) => true,
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        };
    inspectable
        .then_some(reply)
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, PRIVATE_REPLY_ERROR))
}

fn private_proposal_path(proposal: &Proposal) -> Option<NativePath> {
    proposal.targets.iter().find_map(|target| {
        (!path_is_inspectable(target.source.as_path(), target.subtree, false))
            .then(|| target.source.clone())
            .or_else(|| {
                target.proposed_destination.as_ref().and_then(|path| {
                    (!path_is_inspectable(path.as_path(), target.subtree, true))
                        .then(|| path.clone())
                })
            })
    })
}

fn verified_event_is_inspectable(event: &VerifiedEvent) -> bool {
    match &event.item {
        VerifiedItem::Rename {
            source,
            actual_destination,
            subtree,
        }
        | VerifiedItem::Move {
            source,
            actual_destination,
            subtree,
        } => {
            path_is_inspectable(source.as_path(), *subtree, true)
                && path_is_inspectable(actual_destination.as_path(), *subtree, false)
        }
        VerifiedItem::Trash {
            source,
            actual_destination,
            subtree,
        } => {
            path_is_inspectable(source.as_path(), *subtree, true)
                && actual_destination.as_ref().is_none_or(|destination| {
                    path_is_inspectable(destination.as_path(), *subtree, false)
                })
        }
        VerifiedItem::PermanentDelete { source, subtree } => {
            path_is_inspectable(source.as_path(), *subtree, true)
        }
    }
}

fn path_is_inspectable(path: &std::path::Path, subtree: bool, allow_missing: bool) -> bool {
    if !parent_is_inspectable(path) {
        return false;
    }
    match fs::symlink_metadata(path) {
        Ok(_) => !subtree || fs::read_dir(path).is_ok(),
        Err(error) => allow_missing && error.kind() == io::ErrorKind::NotFound,
    }
}

fn parent_is_inspectable(path: &std::path::Path) -> bool {
    fs::read_dir(path.parent().unwrap_or(path)).is_ok()
}

fn read_frame(reader: &mut impl io::BufRead) -> io::Result<Option<WireMessage>> {
    read_json_line(reader).map_err(protocol_error)
}

fn write_frame(writer: &mut impl io::Write, message: &WireMessage) -> io::Result<()> {
    write_json_line(writer, message).map_err(protocol_error)
}

fn protocol_error(error: ProtocolError) -> io::Error {
    match error {
        ProtocolError::Io(error) => error,
        error => io::Error::new(io::ErrorKind::InvalidData, error),
    }
}

fn is_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected
            | io::ErrorKind::UnexpectedEof
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordination::protocol::{
        EventId, OperationId, OperationKind, OriginId, ProposalTarget, RequestId, TerminalOutcome,
        TerminalStatus,
    };
    use std::{
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TestTree {
        root: PathBuf,
        private: PathBuf,
    }

    impl TestTree {
        fn new() -> Self {
            let root = env::temp_dir().join(format!(
                "elio-elevated-relay-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            let private = root.join("private");
            fs::create_dir_all(&private).unwrap();
            fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(private.join("secret"), b"secret").unwrap();
            Self { root, private }
        }

        fn deny_access(&self) {
            fs::set_permissions(&self.private, fs::Permissions::from_mode(0o000)).unwrap();
        }
    }

    impl Drop for TestTree {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.private, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn native(path: impl AsRef<Path>) -> NativePath {
        NativePath::new(path.as_ref().to_path_buf()).unwrap()
    }

    fn proposal(path: &Path, request: &str) -> Proposal {
        Proposal {
            origin_id: OriginId::new("root-origin"),
            operation_id: OperationId::new("operation"),
            request_id: RequestId::new(request),
            deadline_ms: 2_000,
            operation: OperationKind::PermanentDelete,
            targets: vec![ProposalTarget {
                source: native(path),
                proposed_destination: None,
                subtree: false,
            }],
        }
    }

    fn decode(bytes: &[u8]) -> WireMessage {
        read_json_line(&mut io::Cursor::new(bytes))
            .unwrap()
            .unwrap()
    }

    fn encoded_path_data(path: &NativePath) -> String {
        serde_json::to_value(path).unwrap()["data"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn serialize_root_message(
        message: WireMessage,
        filtered: &mut BTreeSet<RequestId>,
        broker: &mut Vec<u8>,
        root: &mut Vec<u8>,
    ) -> io::Result<()> {
        match filter_root_message(message, filtered)? {
            RootMessage::Broker(message) => write_frame(broker, &message),
            RootMessage::Root(message) => write_frame(root, &message),
            RootMessage::Drop => Ok(()),
        }
    }

    #[test]
    fn inaccessible_proposal_fails_closed_and_its_terminal_stays_private() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tree = TestTree::new();
        let secret = tree.private.join("secret");
        tree.deny_access();
        let private_path = native(&secret);
        let private_encoding = encoded_path_data(&private_path);
        let mut filtered = BTreeSet::new();
        let mut broker = Vec::new();
        let mut root = Vec::new();

        serialize_root_message(
            WireMessage::Proposal(proposal(&secret, "private-request")),
            &mut filtered,
            &mut broker,
            &mut root,
        )
        .unwrap();
        assert!(broker.is_empty());
        assert!(!String::from_utf8_lossy(&broker).contains(&private_encoding));
        assert!(matches!(
            decode(&root),
            WireMessage::PreflightResult(PreflightResult {
                request_id,
                verdict: PreflightVerdict::UnableToCheck { path, reason, .. },
            }) if request_id == RequestId::new("private-request")
                && path == private_path
                && reason == PRIVATE_PATH_REASON
        ));

        serialize_root_message(
            WireMessage::TerminalOutcome(TerminalOutcome {
                origin_id: OriginId::new("root-origin"),
                operation_id: OperationId::new("operation"),
                request_id: RequestId::new("private-request"),
                status: TerminalStatus::Aborted,
                reason: Some("PRIVATE_FILTERED_TERMINAL_PATH".into()),
            }),
            &mut filtered,
            &mut broker,
            &mut root,
        )
        .unwrap();
        assert!(broker.is_empty());
    }

    #[test]
    fn mixed_access_proposal_keeps_private_destination_off_broker() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tree = TestTree::new();
        let source = tree.root.join("visible");
        fs::write(&source, b"visible").unwrap();
        let private_destination = native(tree.private.join("secret"));
        let private_encoding = encoded_path_data(&private_destination);
        let mut request = proposal(&source, "mixed-request");
        request.operation = OperationKind::Rename;
        request.targets[0].proposed_destination = Some(private_destination.clone());
        tree.deny_access();
        let mut broker = Vec::new();
        let mut root = Vec::new();

        serialize_root_message(
            WireMessage::Proposal(request),
            &mut BTreeSet::new(),
            &mut broker,
            &mut root,
        )
        .unwrap();

        assert!(broker.is_empty());
        assert!(!String::from_utf8_lossy(&broker).contains(&private_encoding));
        assert!(matches!(
            decode(&root),
            WireMessage::PreflightResult(PreflightResult { verdict, .. })
                if protection_unavailable(&verdict)
                    && matches!(
                        &verdict,
                        PreflightVerdict::UnableToCheck { path, .. }
                            if path == &private_destination
                    )
        ));
    }

    #[test]
    fn inaccessible_preflight_replies_disconnect_without_serializing_the_path() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tree = TestTree::new();
        let private_path = native(tree.private.join("secret"));
        let private_encoding = encoded_path_data(&private_path);
        tree.deny_access();
        let request_id = RequestId::new("private-reply");
        let replies = [
            PreflightReply::Unsafe {
                request_id: request_id.clone(),
                path: private_path.clone(),
                reason: "private detail".into(),
            },
            PreflightReply::UnableToCheck {
                request_id,
                path: private_path,
                reason: "private detail".into(),
            },
        ];

        for reply in replies {
            let mut broker = Vec::new();
            let mut root = Vec::new();
            let error = serialize_root_message(
                WireMessage::PreflightReply(reply),
                &mut BTreeSet::new(),
                &mut broker,
                &mut root,
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(error.to_string(), PRIVATE_REPLY_ERROR);
            assert!(broker.is_empty());
            assert!(root.is_empty());
            assert!(!String::from_utf8_lossy(&broker).contains(&private_encoding));
        }
    }

    #[test]
    fn outbound_free_form_reasons_are_redacted() {
        let tree = TestTree::new();
        let visible_path = native(tree.private.join("secret"));
        let marker = "PRIVATE_PATH_MARKER";
        let replies = [
            PreflightReply::Unsafe {
                request_id: RequestId::new("unsafe"),
                path: visible_path.clone(),
                reason: marker.into(),
            },
            PreflightReply::UnableToCheck {
                request_id: RequestId::new("unable"),
                path: visible_path,
                reason: marker.into(),
            },
        ];

        for (reply, expected_reason) in replies
            .into_iter()
            .zip([UNSAFE_REPLY_REASON, UNABLE_REPLY_REASON])
        {
            let mut broker = Vec::new();
            serialize_root_message(
                WireMessage::PreflightReply(reply),
                &mut BTreeSet::new(),
                &mut broker,
                &mut Vec::new(),
            )
            .unwrap();
            assert!(!String::from_utf8_lossy(&broker).contains(marker));
            assert!(matches!(
                decode(&broker),
                WireMessage::PreflightReply(PreflightReply::Unsafe { reason, .. })
                    | WireMessage::PreflightReply(PreflightReply::UnableToCheck { reason, .. })
                    if reason == expected_reason
            ));
        }

        let mut broker = Vec::new();
        serialize_root_message(
            WireMessage::TerminalOutcome(TerminalOutcome {
                origin_id: OriginId::new("root-origin"),
                operation_id: OperationId::new("operation"),
                request_id: RequestId::new("terminal"),
                status: TerminalStatus::Failed,
                reason: Some(marker.into()),
            }),
            &mut BTreeSet::new(),
            &mut broker,
            &mut Vec::new(),
        )
        .unwrap();
        assert!(!String::from_utf8_lossy(&broker).contains(marker));
        assert!(matches!(
            decode(&broker),
            WireMessage::TerminalOutcome(TerminalOutcome { reason: None, .. })
        ));
    }

    #[test]
    fn owner_inspectable_0700_proposal_is_forwarded() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tree = TestTree::new();
        let secret = tree.private.join("secret");
        let expected = proposal(&secret, "visible-request");
        let mut broker = Vec::new();
        let mut root = Vec::new();

        serialize_root_message(
            WireMessage::Proposal(expected.clone()),
            &mut BTreeSet::new(),
            &mut broker,
            &mut root,
        )
        .unwrap();
        assert_eq!(decode(&broker), WireMessage::Proposal(expected));
        assert!(root.is_empty());
    }

    #[test]
    fn inaccessible_event_and_reconciliation_never_serialize_the_private_path() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tree = TestTree::new();
        let secret = native(tree.private.join("secret"));
        let private_root = native(&tree.private);
        let private_encoding = encoded_path_data(&secret);
        let private_root_encoding = encoded_path_data(&private_root);
        tree.deny_access();
        let event = VerifiedEvent {
            origin_id: OriginId::new("root-origin"),
            operation_id: OperationId::new("operation"),
            event_id: EventId::new("event"),
            sequence: 1,
            item: VerifiedItem::PermanentDelete {
                source: secret,
                subtree: false,
            },
        };
        let mut broker = Vec::new();
        let mut root = Vec::new();

        serialize_root_message(
            WireMessage::VerifiedEvent(event),
            &mut BTreeSet::new(),
            &mut broker,
            &mut root,
        )
        .unwrap();
        assert!(matches!(
            decode(&broker),
            WireMessage::Reconciliation(Reconciliation { roots, .. }) if roots.is_empty()
        ));
        let wire = String::from_utf8_lossy(&broker);
        assert!(!wire.contains(&private_encoding));
        broker.clear();

        serialize_root_message(
            WireMessage::Reconciliation(Reconciliation {
                reason: ReconciliationReason::Ready,
                roots: vec![private_root],
            }),
            &mut BTreeSet::new(),
            &mut broker,
            &mut root,
        )
        .unwrap();
        assert!(matches!(
            decode(&broker),
            WireMessage::Reconciliation(Reconciliation { roots, .. }) if roots.is_empty()
        ));
        assert!(!String::from_utf8_lossy(&broker).contains(&private_root_encoding));
        assert!(root.is_empty());
    }
}
