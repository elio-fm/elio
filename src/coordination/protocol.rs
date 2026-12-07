use super::path::NativePath;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    fmt,
    io::{self, BufRead, Write},
};

pub(crate) const PROTOCOL_VERSION: u16 = 1;
pub(crate) const MAX_JSON_LINE_BYTES: usize = 1024 * 1024;

macro_rules! string_id {
    ($name:ident) => {
        #[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
        #[serde(transparent)]
        pub(crate) struct $name(pub(crate) String);

        impl $name {
            pub(crate) fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }
        }
    };
}

string_id!(ConnectionId);
string_id!(OriginId);
string_id!(OperationId);
string_id!(RequestId);
string_id!(EventId);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Capability {
    Events,
    Preflight,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hello {
    pub(crate) client_name: String,
    pub(crate) capabilities: BTreeSet<Capability>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ready {
    pub(crate) connection_id: ConnectionId,
    pub(crate) capabilities: BTreeSet<Capability>,
    pub(crate) reconciliation_required: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OperationKind {
    Rename,
    Move,
    Trash,
    PermanentDelete,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProposalTarget {
    pub(crate) source: NativePath,
    pub(crate) proposed_destination: Option<NativePath>,
    pub(crate) subtree: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proposal {
    pub(crate) origin_id: OriginId,
    pub(crate) operation_id: OperationId,
    pub(crate) request_id: RequestId,
    pub(crate) deadline_ms: u64,
    pub(crate) operation: OperationKind,
    pub(crate) targets: Vec<ProposalTarget>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case", tag = "decision")]
pub(crate) enum PreflightReply {
    Safe {
        request_id: RequestId,
    },
    Unsafe {
        request_id: RequestId,
        path: NativePath,
        reason: String,
    },
    UnableToCheck {
        request_id: RequestId,
        path: NativePath,
        reason: String,
    },
}

impl PreflightReply {
    pub(crate) fn request_id(&self) -> &RequestId {
        match self {
            Self::Safe { request_id }
            | Self::Unsafe { request_id, .. }
            | Self::UnableToCheck { request_id, .. } => request_id,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreflightResult {
    pub(crate) request_id: RequestId,
    pub(crate) verdict: PreflightVerdict,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case", tag = "kind")]
pub(crate) enum PreflightVerdict {
    Safe,
    Unsafe {
        connection_id: ConnectionId,
        path: NativePath,
        reason: String,
    },
    UnableToCheck {
        connection_id: ConnectionId,
        path: NativePath,
        reason: String,
    },
    TimedOut {
        connection_id: ConnectionId,
    },
    PeerDisconnected {
        connection_id: ConnectionId,
    },
    NoParticipants,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TerminalStatus {
    Committed,
    Partial,
    Aborted,
    Failed,
    Uncertain,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TerminalOutcome {
    pub(crate) origin_id: OriginId,
    pub(crate) operation_id: OperationId,
    pub(crate) request_id: RequestId,
    pub(crate) status: TerminalStatus,
    pub(crate) reason: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case", tag = "kind")]
pub(crate) enum VerifiedItem {
    Rename {
        source: NativePath,
        actual_destination: NativePath,
        subtree: bool,
    },
    Move {
        source: NativePath,
        actual_destination: NativePath,
        subtree: bool,
    },
    Trash {
        source: NativePath,
        actual_destination: Option<NativePath>,
        subtree: bool,
    },
    PermanentDelete {
        source: NativePath,
        subtree: bool,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifiedEvent {
    pub(crate) origin_id: OriginId,
    pub(crate) operation_id: OperationId,
    pub(crate) event_id: EventId,
    pub(crate) sequence: u64,
    pub(crate) item: VerifiedItem,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case", tag = "kind")]
pub(crate) enum ReconciliationReason {
    Ready,
    Reconnected,
    SequenceGap {
        origin_id: OriginId,
        expected_sequence: u64,
        received_sequence: u64,
    },
    UncertainOutcome {
        origin_id: OriginId,
        operation_id: OperationId,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reconciliation {
    pub(crate) reason: ReconciliationReason,
    pub(crate) roots: Vec<NativePath>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ErrorCode {
    MalformedFrame,
    FrameTooLarge,
    UnsupportedVersion,
    UnsupportedMessage,
    BrokerUnavailable,
    ProtocolViolation,
    Internal,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ErrorMessage {
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
    pub(crate) request_id: Option<RequestId>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case", tag = "type")]
pub(crate) enum ClientMessage {
    Hello(Hello),
    PreflightReply(PreflightReply),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case", tag = "type")]
pub(crate) enum ServerMessage {
    Ready(Ready),
    Proposal(Proposal),
    TerminalOutcome(TerminalOutcome),
    VerifiedEvent(VerifiedEvent),
    Reconciliation(Reconciliation),
    Error(ErrorMessage),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case", tag = "type")]
pub(crate) enum WireMessage {
    Hello(Hello),
    Ready(Ready),
    Proposal(Proposal),
    PreflightReply(PreflightReply),
    PreflightResult(PreflightResult),
    TerminalOutcome(TerminalOutcome),
    VerifiedEvent(VerifiedEvent),
    Reconciliation(Reconciliation),
    Error(ErrorMessage),
}

#[derive(Deserialize, Serialize)]
struct Versioned<T> {
    version: u16,
    #[serde(flatten)]
    message: T,
}

pub(crate) fn read_json_line<R, T>(reader: &mut R) -> Result<Option<T>, ProtocolError>
where
    R: BufRead,
    T: DeserializeOwned,
{
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return Err(ProtocolError::TruncatedFrame);
        }

        let newline = available.iter().position(|byte| *byte == b'\n');
        let chunk = newline.map_or(available, |index| &available[..index]);
        if chunk.len() > MAX_JSON_LINE_BYTES.saturating_sub(line.len()) {
            return Err(ProtocolError::FrameTooLarge);
        }
        let required_capacity = line.len() + chunk.len();
        if required_capacity > line.capacity() {
            line.reserve_exact(required_capacity - line.len());
        }
        line.extend_from_slice(chunk);

        let consumed = chunk.len() + usize::from(newline.is_some());
        reader.consume(consumed);
        if newline.is_some() {
            break;
        }
    }

    let frame: Versioned<T> = serde_json::from_slice(&line)
        .map_err(|error| ProtocolError::InvalidJson(error.to_string()))?;
    if frame.version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(frame.version));
    }
    Ok(Some(frame.message))
}

pub(crate) fn write_json_line<W, T>(writer: &mut W, message: &T) -> Result<(), ProtocolError>
where
    W: Write,
    T: Serialize,
{
    let mut payload = BoundedPayload::default();
    let frame = Versioned {
        version: PROTOCOL_VERSION,
        message,
    };
    if let Err(error) = serde_json::to_writer(&mut payload, &frame) {
        return Err(if payload.overflowed {
            ProtocolError::FrameTooLarge
        } else {
            ProtocolError::InvalidJson(error.to_string())
        });
    }
    writer.write_all(&payload.bytes)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

#[derive(Default)]
struct BoundedPayload {
    bytes: Vec<u8>,
    overflowed: bool,
}

impl Write for BoundedPayload {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_JSON_LINE_BYTES.saturating_sub(self.bytes.len()) {
            self.overflowed = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "coordination JSON frame exceeds size limit",
            ));
        }
        let required_capacity = self.bytes.len() + bytes.len();
        if required_capacity > self.bytes.capacity() {
            self.bytes
                .reserve_exact(required_capacity - self.bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) enum ProtocolError {
    Io(io::Error),
    FrameTooLarge,
    TruncatedFrame,
    InvalidJson(String),
    UnsupportedVersion(u16),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "coordination protocol I/O failed: {error}"),
            Self::FrameTooLarge => write!(
                formatter,
                "coordination JSON frame exceeds {MAX_JSON_LINE_BYTES} bytes"
            ),
            Self::TruncatedFrame => {
                formatter.write_str("coordination JSON frame ended before its newline")
            }
            Self::InvalidJson(error) => write!(formatter, "invalid coordination JSON: {error}"),
            Self::UnsupportedVersion(version) => write!(
                formatter,
                "unsupported coordination protocol version {version}; expected {PROTOCOL_VERSION}"
            ),
        }
    }
}

impl std::error::Error for ProtocolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ProtocolError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    fn path(value: &str) -> NativePath {
        #[cfg(unix)]
        let path: std::path::PathBuf = value.into();
        #[cfg(windows)]
        let path: std::path::PathBuf = value
            .replacen("/tmp", r"C:\tmp", 1)
            .replace('/', "\\")
            .into();

        NativePath::new(path).unwrap()
    }

    fn assert_serde_round_trip<T>(value: T)
    where
        T: Serialize + DeserializeOwned + fmt::Debug + PartialEq,
    {
        let encoded = serde_json::to_vec(&value).unwrap();
        let decoded: T = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, value);
    }

    fn ids() -> (OriginId, OperationId, RequestId) {
        (
            OriginId::new("origin-1"),
            OperationId::new("operation-1"),
            RequestId::new("request-1"),
        )
    }

    fn proposal() -> Proposal {
        let (origin_id, operation_id, request_id) = ids();
        Proposal {
            origin_id,
            operation_id,
            request_id,
            deadline_ms: 2_000,
            operation: OperationKind::Rename,
            targets: vec![ProposalTarget {
                source: path("/tmp/link"),
                proposed_destination: Some(path("/tmp/renamed-link")),
                subtree: false,
            }],
        }
    }

    #[test]
    fn proposal_deadline_is_required() {
        let mut value = serde_json::to_value(proposal()).unwrap();
        value.as_object_mut().unwrap().remove("deadline_ms");
        assert!(serde_json::from_value::<Proposal>(value).is_err());
    }

    #[test]
    fn every_wire_message_round_trips() {
        let capabilities = BTreeSet::from([Capability::Events, Capability::Preflight]);
        let (origin_id, operation_id, request_id) = ids();
        let messages = vec![
            WireMessage::Hello(Hello {
                client_name: "editor".into(),
                capabilities: capabilities.clone(),
            }),
            WireMessage::Ready(Ready {
                connection_id: ConnectionId::new("connection-1"),
                capabilities,
                reconciliation_required: true,
            }),
            WireMessage::Proposal(proposal()),
            WireMessage::PreflightReply(PreflightReply::Safe {
                request_id: request_id.clone(),
            }),
            WireMessage::PreflightResult(PreflightResult {
                request_id: request_id.clone(),
                verdict: PreflightVerdict::Safe,
            }),
            WireMessage::TerminalOutcome(TerminalOutcome {
                origin_id: origin_id.clone(),
                operation_id: operation_id.clone(),
                request_id,
                status: TerminalStatus::Committed,
                reason: None,
            }),
            WireMessage::VerifiedEvent(VerifiedEvent {
                origin_id: origin_id.clone(),
                operation_id: operation_id.clone(),
                event_id: EventId::new("event-1"),
                sequence: 1,
                item: VerifiedItem::Rename {
                    source: path("/tmp/a"),
                    actual_destination: path("/tmp/b"),
                    subtree: true,
                },
            }),
            WireMessage::Reconciliation(Reconciliation {
                reason: ReconciliationReason::SequenceGap {
                    origin_id,
                    expected_sequence: 2,
                    received_sequence: 3,
                },
                roots: vec![path("/tmp")],
            }),
            WireMessage::Error(ErrorMessage {
                code: ErrorCode::ProtocolViolation,
                message: "duplicate reply".into(),
                request_id: None,
            }),
        ];

        for message in messages {
            let mut encoded = Vec::new();
            write_json_line(&mut encoded, &message).unwrap();
            let decoded = read_json_line::<_, WireMessage>(&mut Cursor::new(encoded))
                .unwrap()
                .unwrap();
            assert_eq!(decoded, message);
        }
    }

    #[test]
    fn all_preflight_replies_are_correlated_and_round_trip() {
        let request_id = RequestId::new("request-1");
        let replies = [
            PreflightReply::Safe {
                request_id: request_id.clone(),
            },
            PreflightReply::Unsafe {
                request_id: request_id.clone(),
                path: path("/tmp/dirty"),
                reason: "unsaved changes".into(),
            },
            PreflightReply::UnableToCheck {
                request_id,
                path: path("/tmp/unknown"),
                reason: "path encoding unsupported".into(),
            },
        ];

        for reply in replies {
            let message = ClientMessage::PreflightReply(reply.clone());
            let mut encoded = Vec::new();
            write_json_line(&mut encoded, &message).unwrap();
            let decoded = read_json_line::<_, ClientMessage>(&mut Cursor::new(encoded))
                .unwrap()
                .unwrap();
            assert_eq!(decoded, message);
            assert_eq!(reply.request_id(), &RequestId::new("request-1"));
        }
    }

    #[test]
    fn nested_protocol_variants_round_trip() {
        let connection_id = ConnectionId::new("connection-1");
        for verdict in [
            PreflightVerdict::Safe,
            PreflightVerdict::Unsafe {
                connection_id: connection_id.clone(),
                path: path("/tmp/dirty"),
                reason: "unsaved changes".into(),
            },
            PreflightVerdict::UnableToCheck {
                connection_id: connection_id.clone(),
                path: path("/tmp/unknown"),
                reason: "cannot inspect path".into(),
            },
            PreflightVerdict::TimedOut {
                connection_id: connection_id.clone(),
            },
            PreflightVerdict::PeerDisconnected { connection_id },
            PreflightVerdict::NoParticipants,
        ] {
            assert_serde_round_trip(verdict);
        }

        for item in [
            VerifiedItem::Rename {
                source: path("/tmp/a"),
                actual_destination: path("/tmp/b"),
                subtree: false,
            },
            VerifiedItem::Move {
                source: path("/tmp/a"),
                actual_destination: path("/tmp/b"),
                subtree: true,
            },
            VerifiedItem::Trash {
                source: path("/tmp/a"),
                actual_destination: None,
                subtree: false,
            },
            VerifiedItem::PermanentDelete {
                source: path("/tmp/a"),
                subtree: true,
            },
        ] {
            assert_serde_round_trip(item);
        }

        let origin_id = OriginId::new("origin-1");
        for reason in [
            ReconciliationReason::Ready,
            ReconciliationReason::Reconnected,
            ReconciliationReason::SequenceGap {
                origin_id: origin_id.clone(),
                expected_sequence: 4,
                received_sequence: 6,
            },
            ReconciliationReason::UncertainOutcome {
                origin_id,
                operation_id: OperationId::new("operation-1"),
            },
        ] {
            assert_serde_round_trip(reason);
        }

        for status in [
            TerminalStatus::Committed,
            TerminalStatus::Partial,
            TerminalStatus::Aborted,
            TerminalStatus::Failed,
            TerminalStatus::Uncertain,
        ] {
            assert_serde_round_trip(status);
        }
    }

    #[test]
    fn malformed_truncated_oversized_and_incompatible_frames_are_rejected() {
        let malformed = b"{not json}\n".to_vec();
        assert!(matches!(
            read_json_line::<_, ClientMessage>(&mut Cursor::new(malformed)),
            Err(ProtocolError::InvalidJson(_))
        ));

        let truncated = br#"{"version":1,"type":"hello"}"#.to_vec();
        assert!(matches!(
            read_json_line::<_, ClientMessage>(&mut Cursor::new(truncated)),
            Err(ProtocolError::TruncatedFrame)
        ));

        let mut oversized = vec![b' '; MAX_JSON_LINE_BYTES + 1];
        oversized.push(b'\n');
        let mut reader = BufReader::with_capacity(64, Cursor::new(oversized));
        assert!(matches!(
            read_json_line::<_, ClientMessage>(&mut reader),
            Err(ProtocolError::FrameTooLarge)
        ));

        let incompatible =
            br#"{"version":2,"type":"hello","client_name":"editor","capabilities":[]}
"#
            .to_vec();
        assert!(matches!(
            read_json_line::<_, ClientMessage>(&mut Cursor::new(incompatible)),
            Err(ProtocolError::UnsupportedVersion(2))
        ));
    }

    #[test]
    fn client_cannot_send_proposals_or_mutation_events() {
        let mut proposal_frame = Vec::new();
        write_json_line(&mut proposal_frame, &WireMessage::Proposal(proposal())).unwrap();
        assert!(matches!(
            read_json_line::<_, ClientMessage>(&mut Cursor::new(proposal_frame)),
            Err(ProtocolError::InvalidJson(_))
        ));

        let (origin_id, operation_id, _) = ids();
        let mut event_frame = Vec::new();
        write_json_line(
            &mut event_frame,
            &WireMessage::VerifiedEvent(VerifiedEvent {
                origin_id,
                operation_id,
                event_id: EventId::new("event-1"),
                sequence: 1,
                item: VerifiedItem::PermanentDelete {
                    source: path("/tmp/a"),
                    subtree: false,
                },
            }),
        )
        .unwrap();
        assert!(matches!(
            read_json_line::<_, ClientMessage>(&mut Cursor::new(event_frame)),
            Err(ProtocolError::InvalidJson(_))
        ));

        let oversized = ServerMessage::Error(ErrorMessage {
            code: ErrorCode::Internal,
            message: "x".repeat(MAX_JSON_LINE_BYTES),
            request_id: None,
        });
        assert!(matches!(
            write_json_line(&mut Vec::new(), &oversized),
            Err(ProtocolError::FrameTooLarge)
        ));
    }
}
