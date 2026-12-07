use super::{
    Host, Stream,
    protocol::{
        Capability, ConnectionId, ErrorCode, ErrorMessage, EventId, Hello, OperationId,
        OperationKind, OriginId, PreflightReply, PreflightResult, PreflightVerdict, Proposal,
        Ready, Reconciliation, ReconciliationReason, RequestId, TerminalOutcome, TerminalStatus,
        VerifiedEvent, VerifiedItem, WireMessage, read_json_line, write_json_line,
    },
};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    io::BufReader,
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
    time::{Duration, Instant},
};

const ROUTER_QUEUE: usize = 256;
const CLIENT_QUEUE: usize = 32;
const ACCEPT_RETRY: Duration = Duration::from_millis(10);
const MIN_DEADLINE_MS: u64 = 100;
const MAX_DEADLINE_MS: u64 = 60_000;
// ponytail: retain at most 4096 live event/origin records; eviction triggers a
// conservative rescan instead of growing a durable replay index.
const EVENT_HISTORY_LIMIT: usize = 4096;

pub(super) fn serve(host: Host) {
    let (sender, receiver) = mpsc::sync_channel(ROUTER_QUEUE);
    let accept_sender = sender.clone();
    if thread::Builder::new()
        .name("elio-coordination-accept".to_string())
        .spawn(move || accept_loop(host, accept_sender))
        .is_err()
    {
        return;
    }
    drop(sender);
    run_router(receiver);
}

#[cfg(unix)]
fn accept_loop(host: Host, sender: SyncSender<RouterInput>) {
    if host.listener.set_nonblocking(true).is_err() {
        return;
    }
    let mut next_connection = 1_u64;
    loop {
        match host.listener.accept() {
            Ok((stream, _)) => {
                if stream.set_nonblocking(false).is_ok()
                    && super::unix::authenticate(&stream).is_ok()
                {
                    register_stream(stream, &sender, &mut next_connection);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_RETRY);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => thread::sleep(ACCEPT_RETRY),
        }
    }
}

#[cfg(windows)]
fn accept_loop(mut host: Host, sender: SyncSender<RouterInput>) {
    let mut next_connection = 1_u64;
    loop {
        match host.accept() {
            Ok(stream) => register_stream(stream, &sender, &mut next_connection),
            Err(_) => thread::sleep(ACCEPT_RETRY),
        }
    }
}

fn register_stream(stream: Stream, sender: &SyncSender<RouterInput>, next_connection: &mut u64) {
    let Ok(reader) = stream.try_clone() else {
        close_stream(&stream);
        return;
    };
    let Ok(writer) = stream.try_clone() else {
        close_stream(&stream);
        return;
    };

    let id = ConnectionId::new(format!("connection-{next_connection}"));
    *next_connection = next_connection.wrapping_add(1).max(1);
    let (output, messages) = mpsc::sync_channel(CLIENT_QUEUE);
    if sender
        .try_send(RouterInput::Connected {
            id: id.clone(),
            output,
            closer: stream,
        })
        .is_err()
    {
        close_stream(&reader);
        close_stream(&writer);
        return;
    }

    let reader_sender = sender.clone();
    let reader_id = id.clone();
    if thread::Builder::new()
        .name("elio-coordination-reader".to_string())
        .spawn(move || read_client(reader_id, reader, reader_sender))
        .is_err()
    {
        let _ = sender.send(RouterInput::Disconnected(id.clone()));
    }

    let writer_sender = sender.clone();
    let writer_id = id.clone();
    if thread::Builder::new()
        .name("elio-coordination-writer".to_string())
        .spawn(move || write_client(writer_id, writer, messages, writer_sender))
        .is_err()
    {
        let _ = sender.send(RouterInput::Disconnected(id));
    }
}

fn read_client(id: ConnectionId, stream: Stream, sender: SyncSender<RouterInput>) {
    let mut reader = BufReader::new(stream);
    loop {
        match read_json_line::<_, WireMessage>(&mut reader) {
            Ok(Some(message)) => {
                match sender.try_send(RouterInput::Message {
                    id: id.clone(),
                    message,
                }) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        close_stream(reader.get_ref());
                        let _ = sender.send(RouterInput::Disconnected(id));
                        return;
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        close_stream(reader.get_ref());
                        return;
                    }
                }
            }
            Ok(None) => {
                let _ = sender.send(RouterInput::Disconnected(id));
                return;
            }
            Err(error) => {
                let failure = match error {
                    super::protocol::ProtocolError::Io(_) => None,
                    super::protocol::ProtocolError::FrameTooLarge => Some((
                        ErrorCode::FrameTooLarge,
                        "coordination frame exceeds the size limit".to_string(),
                    )),
                    super::protocol::ProtocolError::UnsupportedVersion(version) => Some((
                        ErrorCode::UnsupportedVersion,
                        format!("unsupported coordination protocol version {version}"),
                    )),
                    super::protocol::ProtocolError::TruncatedFrame => Some((
                        ErrorCode::MalformedFrame,
                        "coordination frame ended before its newline".to_string(),
                    )),
                    super::protocol::ProtocolError::InvalidJson(message) => {
                        Some((ErrorCode::MalformedFrame, message))
                    }
                };
                if let Some((code, message)) = failure {
                    let _ = sender.send(RouterInput::FrameError { id, code, message });
                } else {
                    let _ = sender.send(RouterInput::Disconnected(id));
                }
                return;
            }
        }
    }
}

fn write_client(
    id: ConnectionId,
    mut stream: Stream,
    messages: Receiver<WireMessage>,
    sender: SyncSender<RouterInput>,
) {
    while let Ok(message) = messages.recv() {
        if write_json_line(&mut stream, &message).is_err() {
            break;
        }
    }
    close_stream(&stream);
    let _ = sender.send(RouterInput::Disconnected(id));
}

#[cfg(unix)]
fn close_stream(stream: &Stream) {
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[cfg(windows)]
fn close_stream(stream: &Stream) {
    let _ = stream.shutdown();
}

enum RouterInput {
    Connected {
        id: ConnectionId,
        output: SyncSender<WireMessage>,
        closer: Stream,
    },
    Message {
        id: ConnectionId,
        message: WireMessage,
    },
    FrameError {
        id: ConnectionId,
        code: ErrorCode,
        message: String,
    },
    Disconnected(ConnectionId),
}

struct RuntimeClient {
    output: SyncSender<WireMessage>,
    closer: Stream,
}

fn run_router(receiver: Receiver<RouterInput>) {
    let mut router = Router::default();
    let mut clients = HashMap::<ConnectionId, RuntimeClient>::new();

    loop {
        let expired = router.expire(Instant::now());
        dispatch(&mut router, &mut clients, expired);
        let input = match router.next_deadline() {
            Some(deadline) => {
                match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(input) => input,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match receiver.recv() {
                Ok(input) => input,
                Err(_) => break,
            },
        };

        let actions = match input {
            RouterInput::Connected { id, output, closer } => {
                clients.insert(id.clone(), RuntimeClient { output, closer });
                router.connected(id)
            }
            RouterInput::Message { id, message } => router.message(&id, message, Instant::now()),
            RouterInput::FrameError { id, code, message } => router.frame_error(&id, code, message),
            RouterInput::Disconnected(id) => router.disconnected(&id),
        };
        dispatch(&mut router, &mut clients, actions);
    }

    for client in clients.into_values() {
        close_stream(&client.closer);
    }
}

fn dispatch(
    router: &mut Router,
    clients: &mut HashMap<ConnectionId, RuntimeClient>,
    actions: Vec<Action>,
) {
    let mut actions = VecDeque::from(actions);
    while let Some(action) = actions.pop_front() {
        match action {
            Action::Send(id, message) => {
                let failed = match clients.get(&id) {
                    Some(client) => match client.output.try_send(message) {
                        Ok(()) => false,
                        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => true,
                    },
                    None => true,
                };
                if failed {
                    if let Some(client) = clients.remove(&id) {
                        close_stream(&client.closer);
                    }
                    actions.extend(router.disconnected(&id));
                }
            }
            Action::Close(id) => {
                clients.remove(&id);
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Action {
    Send(ConnectionId, WireMessage),
    Close(ConnectionId),
}

#[derive(Default)]
struct Router {
    clients: HashMap<ConnectionId, ClientState>,
    operations: HashMap<RequestId, Operation>,
    operation_requests: HashMap<(OriginId, OperationId), RequestId>,
    event_ids: HashSet<(OriginId, EventId)>,
    event_order: VecDeque<(OriginId, EventId)>,
    last_sequence: HashMap<OriginId, u64>,
    origin_order: VecDeque<OriginId>,
}

#[derive(Default)]
struct ClientState {
    capabilities: Option<BTreeSet<Capability>>,
    produced: bool,
}

struct Operation {
    proposal: Proposal,
    producer: ConnectionId,
    participants: BTreeSet<ConnectionId>,
    replies: BTreeSet<ConnectionId>,
    deadline: Instant,
    result: Option<PreflightVerdict>,
}

impl Router {
    fn connected(&mut self, id: ConnectionId) -> Vec<Action> {
        if self
            .clients
            .insert(id.clone(), ClientState::default())
            .is_some()
        {
            return vec![Action::Close(id)];
        }
        Vec::new()
    }

    fn message(&mut self, id: &ConnectionId, message: WireMessage, now: Instant) -> Vec<Action> {
        let mut actions = self.expire(now);
        let Some(client) = self.clients.get(id) else {
            return actions;
        };
        if client.capabilities.is_none() {
            if let WireMessage::Hello(hello) = message {
                actions.extend(self.hello(id, hello));
            } else {
                actions.extend(self.fatal_error(
                    id,
                    ErrorCode::ProtocolViolation,
                    "hello must be the first coordination message",
                    None,
                ));
            }
            return actions;
        }

        actions.extend(match message {
            WireMessage::Hello(_) => self.fatal_error(
                id,
                ErrorCode::ProtocolViolation,
                "hello was already received",
                None,
            ),
            WireMessage::Proposal(proposal) => self.proposal(id, proposal, now),
            WireMessage::PreflightReply(reply) => self.preflight_reply(id, reply),
            WireMessage::TerminalOutcome(outcome) => self.terminal_outcome(id, outcome),
            WireMessage::VerifiedEvent(event) => self.verified_event(id, event),
            WireMessage::Reconciliation(reconciliation) => self.reconciliation(id, reconciliation),
            WireMessage::Ready(_) | WireMessage::PreflightResult(_) | WireMessage::Error(_) => self
                .error(
                    id,
                    ErrorCode::UnsupportedMessage,
                    "message is not valid from a broker client",
                    None,
                ),
        });
        actions
    }

    fn hello(&mut self, id: &ConnectionId, hello: Hello) -> Vec<Action> {
        let capabilities = hello.capabilities;
        self.clients
            .get_mut(id)
            .expect("connected client must exist")
            .capabilities = Some(capabilities.clone());
        vec![Action::Send(
            id.clone(),
            WireMessage::Ready(Ready {
                connection_id: id.clone(),
                reconciliation_required: capabilities.contains(&Capability::Events),
                capabilities,
            }),
        )]
    }

    fn proposal(
        &mut self,
        producer: &ConnectionId,
        mut proposal: Proposal,
        now: Instant,
    ) -> Vec<Action> {
        if let Some(message) = invalid_proposal(&proposal) {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                message,
                Some(proposal.request_id),
            );
        }
        let operation_key = (proposal.origin_id.clone(), proposal.operation_id.clone());
        if self.operations.contains_key(&proposal.request_id)
            || self.operation_requests.contains_key(&operation_key)
        {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                "proposal identifiers were already used",
                Some(proposal.request_id),
            );
        }
        self.clients
            .get_mut(producer)
            .expect("ready producer must be connected")
            .produced = true;

        proposal.deadline_ms = proposal.deadline_ms.clamp(MIN_DEADLINE_MS, MAX_DEADLINE_MS);
        let participants =
            self.clients
                .iter()
                .filter(|(id, client)| {
                    *id != producer
                        && client.capabilities.as_ref().is_some_and(|capabilities| {
                            capabilities.contains(&Capability::Preflight)
                        })
                })
                .map(|(id, _)| id.clone())
                .collect::<BTreeSet<_>>();
        let request_id = proposal.request_id.clone();
        let deadline = now + Duration::from_millis(proposal.deadline_ms);
        self.operation_requests
            .insert(operation_key, request_id.clone());
        self.operations.insert(
            request_id.clone(),
            Operation {
                proposal: proposal.clone(),
                producer: producer.clone(),
                participants: participants.clone(),
                replies: BTreeSet::new(),
                deadline,
                result: None,
            },
        );

        let mut actions = participants
            .iter()
            .map(|participant| {
                Action::Send(participant.clone(), WireMessage::Proposal(proposal.clone()))
            })
            .collect::<Vec<_>>();
        if participants.is_empty() {
            actions.extend(self.finish_request(&request_id, PreflightVerdict::NoParticipants));
        }
        actions
    }

    fn preflight_reply(
        &mut self,
        participant: &ConnectionId,
        reply: PreflightReply,
    ) -> Vec<Action> {
        if !self.has_capability(participant, Capability::Preflight) {
            return self.error(
                participant,
                ErrorCode::ProtocolViolation,
                "client did not register the preflight capability",
                Some(reply.request_id().clone()),
            );
        }
        let request_id = reply.request_id().clone();
        let Some(operation) = self.operations.get(&request_id) else {
            return self.error(
                participant,
                ErrorCode::ProtocolViolation,
                "preflight reply has no matching proposal",
                Some(request_id),
            );
        };
        if operation.result.is_some() {
            return self.error(
                participant,
                ErrorCode::ProtocolViolation,
                "preflight reply arrived after the result",
                Some(request_id),
            );
        }
        if !operation.participants.contains(participant) {
            return self.error(
                participant,
                ErrorCode::ProtocolViolation,
                "client was not a participant in this proposal",
                Some(request_id),
            );
        }
        if operation.replies.contains(participant) {
            return self.error(
                participant,
                ErrorCode::ProtocolViolation,
                "duplicate preflight reply",
                Some(request_id),
            );
        }

        self.operations
            .get_mut(&request_id)
            .expect("operation was just checked")
            .replies
            .insert(participant.clone());
        match reply {
            PreflightReply::Safe { .. } => {
                let operation = self
                    .operations
                    .get(&request_id)
                    .expect("operation was just checked");
                if operation.replies.len() == operation.participants.len() {
                    self.finish_request(&request_id, PreflightVerdict::Safe)
                } else {
                    Vec::new()
                }
            }
            PreflightReply::Unsafe { path, reason, .. } => self.finish_request(
                &request_id,
                PreflightVerdict::Unsafe {
                    connection_id: participant.clone(),
                    path,
                    reason,
                },
            ),
            PreflightReply::UnableToCheck { path, reason, .. } => self.finish_request(
                &request_id,
                PreflightVerdict::UnableToCheck {
                    connection_id: participant.clone(),
                    path,
                    reason,
                },
            ),
        }
    }

    fn terminal_outcome(
        &mut self,
        producer: &ConnectionId,
        outcome: TerminalOutcome,
    ) -> Vec<Action> {
        let request_id = outcome.request_id.clone();
        let Some(operation) = self.operations.get(&request_id) else {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                "terminal outcome has no matching proposal",
                Some(request_id),
            );
        };
        if operation.producer != *producer
            || operation.proposal.origin_id != outcome.origin_id
            || operation.proposal.operation_id != outcome.operation_id
        {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                "terminal outcome does not match its proposal",
                Some(request_id),
            );
        }
        if operation.result.is_none() {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                "terminal outcome arrived before a preflight result",
                Some(request_id),
            );
        }
        if !result_allows_mutation(operation.result.as_ref().unwrap())
            && outcome.status != TerminalStatus::Aborted
        {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                "a vetoed proposal may only finish as aborted",
                Some(request_id),
            );
        }

        let mut recipients = operation.participants.clone();
        recipients.extend(self.clients_with(Capability::Events));
        let operation_key = (
            operation.proposal.origin_id.clone(),
            operation.proposal.operation_id.clone(),
        );
        self.operations.remove(&request_id);
        self.operation_requests.remove(&operation_key);
        recipients
            .into_iter()
            .filter(|recipient| self.clients.contains_key(recipient))
            .map(|participant| {
                Action::Send(participant, WireMessage::TerminalOutcome(outcome.clone()))
            })
            .collect()
    }

    fn verified_event(&mut self, producer: &ConnectionId, event: VerifiedEvent) -> Vec<Action> {
        let key = (event.origin_id.clone(), event.operation_id.clone());
        let Some(request_id) = self.operation_requests.get(&key) else {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                "verified event has no matching proposal",
                None,
            );
        };
        let operation = self
            .operations
            .get(request_id)
            .expect("operation index must reference an operation");
        if operation.producer != *producer
            || operation
                .result
                .as_ref()
                .is_none_or(|result| !result_allows_mutation(result))
            || !event_matches_proposal(&event.item, &operation.proposal)
        {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                "verified event is not valid for its proposal",
                None,
            );
        }
        let event_key = (event.origin_id.clone(), event.event_id.clone());
        if self.event_ids.contains(&event_key) {
            return self.error(
                producer,
                ErrorCode::ProtocolViolation,
                "duplicate verified event",
                None,
            );
        }

        let previous = self.last_sequence.get(&event.origin_id).copied();
        let gap = match previous {
            None => None,
            Some(previous) => match previous.checked_add(1) {
                Some(expected) if event.sequence == expected => None,
                Some(expected) if event.sequence > expected => Some(expected),
                _ => {
                    return self.error(
                        producer,
                        ErrorCode::ProtocolViolation,
                        "verified event sequence did not increase",
                        None,
                    );
                }
            },
        };
        let mut history_evicted = false;
        if previous.is_none() {
            if self.last_sequence.len() == EVENT_HISTORY_LIMIT
                && let Some(oldest) = self.origin_order.pop_front()
            {
                self.last_sequence.remove(&oldest);
                history_evicted = true;
            }
            self.origin_order.push_back(event.origin_id.clone());
        }
        self.last_sequence
            .insert(event.origin_id.clone(), event.sequence);
        self.event_ids.insert(event_key.clone());
        self.event_order.push_back(event_key);
        if self.event_ids.len() > EVENT_HISTORY_LIMIT
            && let Some(oldest) = self.event_order.pop_front()
        {
            self.event_ids.remove(&oldest);
        }

        let subscribers = self.clients_with(Capability::Events);
        let mut actions = Vec::new();
        if history_evicted {
            let reconciliation = WireMessage::Reconciliation(Reconciliation {
                reason: ReconciliationReason::Reconnected,
                roots: Vec::new(),
            });
            actions.extend(
                subscribers
                    .iter()
                    .map(|subscriber| Action::Send(subscriber.clone(), reconciliation.clone())),
            );
        }
        if let Some(expected_sequence) = gap {
            let reconciliation = WireMessage::Reconciliation(Reconciliation {
                reason: ReconciliationReason::SequenceGap {
                    origin_id: event.origin_id.clone(),
                    expected_sequence,
                    received_sequence: event.sequence,
                },
                roots: Vec::new(),
            });
            actions.extend(
                subscribers
                    .iter()
                    .map(|subscriber| Action::Send(subscriber.clone(), reconciliation.clone())),
            );
        }
        actions.extend(
            subscribers.into_iter().map(|subscriber| {
                Action::Send(subscriber, WireMessage::VerifiedEvent(event.clone()))
            }),
        );
        actions
    }

    fn reconciliation(
        &self,
        producer: &ConnectionId,
        reconciliation: Reconciliation,
    ) -> Vec<Action> {
        if let ReconciliationReason::UncertainOutcome {
            origin_id,
            operation_id,
        } = &reconciliation.reason
        {
            let Some(request_id) = self
                .operation_requests
                .get(&(origin_id.clone(), operation_id.clone()))
            else {
                return self.error(
                    producer,
                    ErrorCode::ProtocolViolation,
                    "reconciliation has no matching operation",
                    None,
                );
            };
            if self
                .operations
                .get(request_id)
                .is_none_or(|operation| operation.producer != *producer)
            {
                return self.error(
                    producer,
                    ErrorCode::ProtocolViolation,
                    "reconciliation does not belong to this producer",
                    None,
                );
            }
        }

        self.clients_with(Capability::Events)
            .into_iter()
            .map(|subscriber| {
                Action::Send(
                    subscriber,
                    WireMessage::Reconciliation(reconciliation.clone()),
                )
            })
            .collect()
    }

    fn finish_request(&mut self, request_id: &RequestId, verdict: PreflightVerdict) -> Vec<Action> {
        let Some(operation) = self.operations.get_mut(request_id) else {
            return Vec::new();
        };
        if operation.result.is_some() {
            return Vec::new();
        }
        operation.result = Some(verdict.clone());
        vec![Action::Send(
            operation.producer.clone(),
            WireMessage::PreflightResult(PreflightResult {
                request_id: request_id.clone(),
                verdict,
            }),
        )]
    }

    fn expire(&mut self, now: Instant) -> Vec<Action> {
        let expired = self
            .operations
            .iter()
            .filter(|(_, operation)| operation.result.is_none() && operation.deadline <= now)
            .map(|(request_id, operation)| {
                let missing = operation
                    .participants
                    .iter()
                    .find(|participant| !operation.replies.contains(*participant))
                    .cloned()
                    .expect("an unresolved proposal must have a missing participant");
                (request_id.clone(), missing)
            })
            .collect::<Vec<_>>();
        let mut actions = Vec::new();
        for (request_id, participant) in expired {
            actions.extend(self.finish_request(
                &request_id,
                PreflightVerdict::TimedOut {
                    connection_id: participant,
                },
            ));
        }
        actions
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.operations
            .values()
            .filter(|operation| operation.result.is_none())
            .map(|operation| operation.deadline)
            .min()
    }

    fn disconnected(&mut self, id: &ConnectionId) -> Vec<Action> {
        let (existed, was_producer) = match self.clients.remove(id) {
            Some(client) => (true, client.produced),
            None => (false, false),
        };
        let affected = self
            .operations
            .iter()
            .filter(|(_, operation)| {
                operation.result.is_none() && operation.participants.contains(id)
            })
            .map(|(request_id, _)| request_id.clone())
            .collect::<Vec<_>>();
        let mut actions = Vec::new();
        for request_id in affected {
            actions.extend(self.finish_request(
                &request_id,
                PreflightVerdict::PeerDisconnected {
                    connection_id: id.clone(),
                },
            ));
        }

        let produced = self
            .operations
            .iter()
            .filter(|(_, operation)| operation.producer == *id)
            .map(|(request_id, _)| request_id.clone())
            .collect::<Vec<_>>();
        for request_id in produced {
            let operation = self
                .operations
                .remove(&request_id)
                .expect("operation was just selected");
            self.operation_requests.remove(&(
                operation.proposal.origin_id.clone(),
                operation.proposal.operation_id.clone(),
            ));
            if !operation
                .result
                .as_ref()
                .is_some_and(result_allows_mutation)
            {
                continue;
            }
            let reconciliation = WireMessage::Reconciliation(Reconciliation {
                reason: ReconciliationReason::UncertainOutcome {
                    origin_id: operation.proposal.origin_id,
                    operation_id: operation.proposal.operation_id,
                },
                roots: Vec::new(),
            });
            let mut recipients = operation.participants;
            recipients.extend(self.clients_with(Capability::Events));
            actions.extend(
                recipients
                    .into_iter()
                    .map(|recipient| Action::Send(recipient, reconciliation.clone())),
            );
        }
        if was_producer {
            let reconciliation = WireMessage::Reconciliation(Reconciliation {
                reason: ReconciliationReason::Reconnected,
                roots: Vec::new(),
            });
            actions.extend(
                self.clients_with(Capability::Events)
                    .into_iter()
                    .map(|subscriber| Action::Send(subscriber, reconciliation.clone())),
            );
        }
        if existed {
            actions.push(Action::Close(id.clone()));
        }
        actions
    }

    fn frame_error(&mut self, id: &ConnectionId, code: ErrorCode, message: String) -> Vec<Action> {
        let mut actions = self.error(id, code, message, None);
        actions.extend(self.disconnected(id));
        actions
    }

    fn fatal_error(
        &mut self,
        id: &ConnectionId,
        code: ErrorCode,
        message: impl Into<String>,
        request_id: Option<RequestId>,
    ) -> Vec<Action> {
        let mut actions = self.error(id, code, message, request_id);
        actions.extend(self.disconnected(id));
        actions
    }

    fn error(
        &self,
        id: &ConnectionId,
        code: ErrorCode,
        message: impl Into<String>,
        request_id: Option<RequestId>,
    ) -> Vec<Action> {
        vec![Action::Send(
            id.clone(),
            WireMessage::Error(ErrorMessage {
                code,
                message: message.into(),
                request_id,
            }),
        )]
    }

    fn has_capability(&self, id: &ConnectionId, capability: Capability) -> bool {
        self.clients
            .get(id)
            .and_then(|client| client.capabilities.as_ref())
            .is_some_and(|capabilities| capabilities.contains(&capability))
    }

    fn clients_with(&self, capability: Capability) -> BTreeSet<ConnectionId> {
        self.clients
            .iter()
            .filter(|(_, client)| {
                client
                    .capabilities
                    .as_ref()
                    .is_some_and(|capabilities| capabilities.contains(&capability))
            })
            .map(|(id, _)| id.clone())
            .collect()
    }
}

fn invalid_proposal(proposal: &Proposal) -> Option<&'static str> {
    if proposal.origin_id.0.is_empty()
        || proposal.operation_id.0.is_empty()
        || proposal.request_id.0.is_empty()
    {
        return Some("proposal identifiers must not be empty");
    }
    if proposal.targets.is_empty() {
        return Some("proposal must contain at least one target");
    }
    let destinations_are_valid = proposal
        .targets
        .iter()
        .all(|target| match proposal.operation {
            OperationKind::Rename | OperationKind::Move => target.proposed_destination.is_some(),
            OperationKind::Trash | OperationKind::PermanentDelete => {
                target.proposed_destination.is_none()
            }
        });
    (!destinations_are_valid).then_some("proposal destinations do not match the operation")
}

fn result_allows_mutation(result: &PreflightVerdict) -> bool {
    matches!(
        result,
        PreflightVerdict::Safe | PreflightVerdict::NoParticipants
    )
}

fn event_matches_proposal(item: &VerifiedItem, proposal: &Proposal) -> bool {
    let (operation, source, subtree) = match item {
        VerifiedItem::Rename {
            source, subtree, ..
        } => (OperationKind::Rename, source, subtree),
        VerifiedItem::Move {
            source, subtree, ..
        } => (OperationKind::Move, source, subtree),
        VerifiedItem::Trash {
            source, subtree, ..
        } => (OperationKind::Trash, source, subtree),
        VerifiedItem::PermanentDelete { source, subtree } => {
            (OperationKind::PermanentDelete, source, subtree)
        }
    };
    operation == proposal.operation
        && proposal
            .targets
            .iter()
            .any(|target| target.source == *source && target.subtree == *subtree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordination::{path::NativePath, protocol::ProposalTarget};
    use std::path::PathBuf;

    fn id(value: &str) -> ConnectionId {
        ConnectionId::new(value)
    }

    fn request(value: &str) -> RequestId {
        RequestId::new(value)
    }

    #[cfg(unix)]
    fn path(value: &str) -> NativePath {
        NativePath::new(PathBuf::from(value)).unwrap()
    }

    #[cfg(windows)]
    fn path(value: &str) -> NativePath {
        NativePath::new(PathBuf::from(format!(
            r"C:\\{}",
            value.trim_start_matches('/')
        )))
        .unwrap()
    }

    fn connect(router: &mut Router, value: &str, capabilities: &[Capability]) -> ConnectionId {
        let connection = id(value);
        assert!(router.connected(connection.clone()).is_empty());
        let actions = router.message(
            &connection,
            WireMessage::Hello(Hello {
                client_name: value.to_string(),
                capabilities: capabilities.iter().copied().collect(),
            }),
            Instant::now(),
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::Send(_, WireMessage::Ready(_))]
        ));
        connection
    }

    fn proposal(request_id: &str, deadline_ms: u64) -> Proposal {
        Proposal {
            origin_id: OriginId::new("origin"),
            operation_id: OperationId::new(format!("operation-{request_id}")),
            request_id: request(request_id),
            deadline_ms,
            operation: OperationKind::Rename,
            targets: vec![ProposalTarget {
                source: path("/old"),
                proposed_destination: Some(path("/new")),
                subtree: false,
            }],
        }
    }

    fn result(actions: &[Action]) -> Option<&PreflightResult> {
        actions.iter().find_map(|action| match action {
            Action::Send(_, WireMessage::PreflightResult(result)) => Some(result),
            _ => None,
        })
    }

    fn setup_participants(count: usize) -> (Router, ConnectionId, Vec<ConnectionId>, Instant) {
        let mut router = Router::default();
        let producer = connect(&mut router, "producer", &[]);
        let participants = (0..count)
            .map(|index| {
                connect(
                    &mut router,
                    &format!("participant-{index}"),
                    &[Capability::Preflight],
                )
            })
            .collect();
        (router, producer, participants, Instant::now())
    }

    #[test]
    fn all_safe_replies_produce_one_safe_result() {
        let (mut router, producer, participants, now) = setup_participants(2);
        let request_id = request("safe");
        assert_eq!(
            router
                .message(
                    &producer,
                    WireMessage::Proposal(proposal("safe", 1_000)),
                    now,
                )
                .iter()
                .filter(|action| matches!(action, Action::Send(_, WireMessage::Proposal(_))))
                .count(),
            2
        );
        assert!(
            result(&router.message(
                &participants[0],
                WireMessage::PreflightReply(PreflightReply::Safe {
                    request_id: request_id.clone(),
                }),
                now,
            ))
            .is_none()
        );
        let actions = router.message(
            &participants[1],
            WireMessage::PreflightReply(PreflightReply::Safe { request_id }),
            now,
        );
        assert!(matches!(
            result(&actions),
            Some(PreflightResult {
                verdict: PreflightVerdict::Safe,
                ..
            })
        ));
    }

    #[test]
    fn unsafe_reply_vetoes_the_proposal() {
        let (mut router, producer, participants, now) = setup_participants(1);
        router.message(
            &producer,
            WireMessage::Proposal(proposal("unsafe", 1_000)),
            now,
        );
        let actions = router.message(
            &participants[0],
            WireMessage::PreflightReply(PreflightReply::Unsafe {
                request_id: request("unsafe"),
                path: path("/old"),
                reason: "dirty buffer".to_string(),
            }),
            now,
        );
        assert!(matches!(
            result(&actions),
            Some(PreflightResult {
                verdict: PreflightVerdict::Unsafe { reason, .. },
                ..
            }) if reason == "dirty buffer"
        ));
    }

    #[test]
    fn unable_reply_vetoes_the_proposal() {
        let (mut router, producer, participants, now) = setup_participants(1);
        router.message(
            &producer,
            WireMessage::Proposal(proposal("unable", 1_000)),
            now,
        );
        let actions = router.message(
            &participants[0],
            WireMessage::PreflightReply(PreflightReply::UnableToCheck {
                request_id: request("unable"),
                path: path("/old"),
                reason: "unsupported path".to_string(),
            }),
            now,
        );
        assert!(matches!(
            result(&actions),
            Some(PreflightResult {
                verdict: PreflightVerdict::UnableToCheck { reason, .. },
                ..
            }) if reason == "unsupported path"
        ));
    }

    #[test]
    fn producer_deadline_is_clamped_and_missing_reply_times_out() {
        let (mut router, producer, participants, now) = setup_participants(1);
        let actions = router.message(
            &producer,
            WireMessage::Proposal(proposal("timeout", 1)),
            now,
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::Send(
                _,
                WireMessage::Proposal(Proposal {
                    deadline_ms: 100,
                    ..
                })
            )]
        ));
        assert!(router.expire(now + Duration::from_millis(99)).is_empty());
        let actions = router.expire(now + Duration::from_millis(100));
        assert!(matches!(
            result(&actions),
            Some(PreflightResult {
                verdict: PreflightVerdict::TimedOut { connection_id },
                ..
            }) if connection_id == &participants[0]
        ));
    }

    #[test]
    fn participant_disconnect_vetoes_the_proposal() {
        let (mut router, producer, participants, now) = setup_participants(1);
        router.message(
            &producer,
            WireMessage::Proposal(proposal("disconnect", 1_000)),
            now,
        );
        let actions = router.disconnected(&participants[0]);
        assert!(matches!(
            result(&actions),
            Some(PreflightResult {
                verdict: PreflightVerdict::PeerDisconnected { connection_id },
                ..
            }) if connection_id == &participants[0]
        ));
    }

    #[test]
    fn no_participants_returns_an_aggregate_result_immediately() {
        let (mut router, producer, _, now) = setup_participants(0);
        let actions = router.message(
            &producer,
            WireMessage::Proposal(proposal("alone", 1_000)),
            now,
        );
        assert!(matches!(
            result(&actions),
            Some(PreflightResult {
                verdict: PreflightVerdict::NoParticipants,
                ..
            })
        ));
    }

    #[test]
    fn duplicate_reply_does_not_count_twice() {
        let (mut router, producer, participants, now) = setup_participants(2);
        router.message(
            &producer,
            WireMessage::Proposal(proposal("duplicate", 1_000)),
            now,
        );
        let safe = WireMessage::PreflightReply(PreflightReply::Safe {
            request_id: request("duplicate"),
        });
        assert!(result(&router.message(&participants[0], safe.clone(), now)).is_none());
        let duplicate = router.message(&participants[0], safe, now);
        assert!(result(&duplicate).is_none());
        assert!(matches!(
            duplicate.as_slice(),
            [Action::Send(
                _,
                WireMessage::Error(ErrorMessage {
                    code: ErrorCode::ProtocolViolation,
                    ..
                })
            )]
        ));
        let actions = router.message(
            &participants[1],
            WireMessage::PreflightReply(PreflightReply::Safe {
                request_id: request("duplicate"),
            }),
            now,
        );
        assert!(matches!(
            result(&actions),
            Some(PreflightResult {
                verdict: PreflightVerdict::Safe,
                ..
            })
        ));
    }

    #[test]
    fn events_fan_out_and_a_per_origin_gap_requests_reconciliation() {
        let (mut router, producer, _, now) = setup_participants(0);
        let subscriber = connect(&mut router, "subscriber", &[Capability::Events]);
        router.message(
            &producer,
            WireMessage::Proposal(proposal("events", 1_000)),
            now,
        );
        let event = |event_id: &str, sequence| VerifiedEvent {
            origin_id: OriginId::new("origin"),
            operation_id: OperationId::new("operation-events"),
            event_id: EventId::new(event_id),
            sequence,
            item: VerifiedItem::Rename {
                source: path("/old"),
                actual_destination: path("/new"),
                subtree: false,
            },
        };
        let first = router.message(
            &producer,
            WireMessage::VerifiedEvent(event("event-4", 4)),
            now,
        );
        assert_eq!(
            first,
            vec![Action::Send(
                subscriber.clone(),
                WireMessage::VerifiedEvent(event("event-4", 4))
            )]
        );
        let duplicate = router.message(
            &producer,
            WireMessage::VerifiedEvent(event("event-4", 4)),
            now,
        );
        assert!(matches!(
            duplicate.as_slice(),
            [Action::Send(
                _,
                WireMessage::Error(ErrorMessage {
                    code: ErrorCode::ProtocolViolation,
                    ..
                })
            )]
        ));
        let gap = router.message(
            &producer,
            WireMessage::VerifiedEvent(event("event-6", 6)),
            now,
        );
        assert!(matches!(
            gap.as_slice(),
            [
                Action::Send(
                    _,
                    WireMessage::Reconciliation(Reconciliation {
                        reason: ReconciliationReason::SequenceGap {
                            expected_sequence: 5,
                            received_sequence: 6,
                            ..
                        },
                        ..
                    })
                ),
                Action::Send(_, WireMessage::VerifiedEvent(_))
            ]
        ));
    }

    #[test]
    fn terminal_outcome_goes_once_to_the_original_snapshot() {
        let (mut router, producer, participants, now) = setup_participants(1);
        router.message(
            &producer,
            WireMessage::Proposal(proposal("terminal", 1_000)),
            now,
        );
        router.message(
            &participants[0],
            WireMessage::PreflightReply(PreflightReply::Safe {
                request_id: request("terminal"),
            }),
            now,
        );
        let late = connect(&mut router, "late", &[Capability::Preflight]);
        let outcome = TerminalOutcome {
            origin_id: OriginId::new("origin"),
            operation_id: OperationId::new("operation-terminal"),
            request_id: request("terminal"),
            status: TerminalStatus::Committed,
            reason: None,
        };
        let actions = router.message(
            &producer,
            WireMessage::TerminalOutcome(outcome.clone()),
            now,
        );
        assert_eq!(
            actions,
            vec![Action::Send(
                participants[0].clone(),
                WireMessage::TerminalOutcome(outcome.clone())
            )]
        );
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, Action::Send(id, _) if id == &late))
        );
        let duplicate = router.message(&producer, WireMessage::TerminalOutcome(outcome), now);
        assert!(matches!(
            duplicate.as_slice(),
            [Action::Send(
                _,
                WireMessage::Error(ErrorMessage {
                    code: ErrorCode::ProtocolViolation,
                    ..
                })
            )]
        ));
    }

    #[test]
    fn terminal_outcome_deduplicates_snapshot_and_current_event_subscribers() {
        let mut router = Router::default();
        let producer = connect(&mut router, "producer", &[]);
        let snapshot = connect(
            &mut router,
            "snapshot",
            &[Capability::Events, Capability::Preflight],
        );
        let now = Instant::now();
        router.message(
            &producer,
            WireMessage::Proposal(proposal("terminal-union", 1_000)),
            now,
        );
        router.message(
            &snapshot,
            WireMessage::PreflightReply(PreflightReply::Safe {
                request_id: request("terminal-union"),
            }),
            now,
        );
        let current_events = connect(&mut router, "current-events", &[Capability::Events]);
        let outcome = TerminalOutcome {
            origin_id: OriginId::new("origin"),
            operation_id: OperationId::new("operation-terminal-union"),
            request_id: request("terminal-union"),
            status: TerminalStatus::Committed,
            reason: None,
        };

        let actions = router.message(
            &producer,
            WireMessage::TerminalOutcome(outcome.clone()),
            now,
        );

        assert_eq!(
            actions,
            vec![
                Action::Send(
                    current_events,
                    WireMessage::TerminalOutcome(outcome.clone())
                ),
                Action::Send(snapshot, WireMessage::TerminalOutcome(outcome)),
            ]
        );
    }

    #[test]
    fn producer_disconnect_reconciliation_does_not_disclose_paths() {
        let mut router = Router::default();
        let producer = connect(&mut router, "producer", &[]);
        let subscriber = connect(&mut router, "subscriber", &[Capability::Events]);
        router.message(
            &producer,
            WireMessage::Proposal(proposal("producer-disconnect", 1_000)),
            Instant::now(),
        );

        let actions = router.disconnected(&producer);

        assert_eq!(
            actions,
            vec![
                Action::Send(
                    subscriber.clone(),
                    WireMessage::Reconciliation(Reconciliation {
                        reason: ReconciliationReason::UncertainOutcome {
                            origin_id: OriginId::new("origin"),
                            operation_id: OperationId::new("operation-producer-disconnect"),
                        },
                        roots: Vec::new(),
                    })
                ),
                Action::Send(
                    subscriber,
                    WireMessage::Reconciliation(Reconciliation {
                        reason: ReconciliationReason::Reconnected,
                        roots: Vec::new(),
                    })
                ),
                Action::Close(producer),
            ]
        );
    }

    #[test]
    fn completed_and_abandoned_proposals_do_not_accumulate_router_state() {
        let mut router = Router::default();
        let completed_producer = connect(&mut router, "completed-producer", &[]);
        let now = Instant::now();

        for index in 0..32 {
            let request_id = format!("completed-{index}");
            router.message(
                &completed_producer,
                WireMessage::Proposal(proposal(&request_id, 1_000)),
                now,
            );
            router.message(
                &completed_producer,
                WireMessage::TerminalOutcome(TerminalOutcome {
                    origin_id: OriginId::new("origin"),
                    operation_id: OperationId::new(format!("operation-{request_id}")),
                    request_id: request(&request_id),
                    status: TerminalStatus::Committed,
                    reason: None,
                }),
                now,
            );
        }

        for index in 0..32 {
            let producer = connect(&mut router, &format!("abandoned-producer-{index}"), &[]);
            let request_id = format!("abandoned-{index}");
            router.message(
                &producer,
                WireMessage::Proposal(proposal(&request_id, 1_000)),
                now,
            );
            router.disconnected(&producer);
        }

        assert!(router.operations.is_empty());
        assert!(router.operation_requests.is_empty());
    }

    #[test]
    fn producer_disconnect_after_terminal_forces_pathless_rescan() {
        let mut router = Router::default();
        let producer = connect(&mut router, "producer", &[]);
        let subscriber = connect(&mut router, "subscriber", &[Capability::Events]);
        let now = Instant::now();
        router.message(
            &producer,
            WireMessage::Proposal(proposal("completed-disconnect", 1_000)),
            now,
        );
        router.message(
            &producer,
            WireMessage::TerminalOutcome(TerminalOutcome {
                origin_id: OriginId::new("origin"),
                operation_id: OperationId::new("operation-completed-disconnect"),
                request_id: request("completed-disconnect"),
                status: TerminalStatus::Committed,
                reason: None,
            }),
            now,
        );

        assert_eq!(
            router.disconnected(&producer),
            vec![
                Action::Send(
                    subscriber.clone(),
                    WireMessage::Reconciliation(Reconciliation {
                        reason: ReconciliationReason::Reconnected,
                        roots: Vec::new(),
                    })
                ),
                Action::Close(producer),
            ]
        );

        let event_only = connect(&mut router, "event-only", &[Capability::Events]);
        assert_eq!(
            router.disconnected(&event_only),
            vec![Action::Close(event_only)]
        );
    }

    #[test]
    fn event_history_is_bounded_and_eviction_requests_reconciliation() {
        let mut router = Router::default();
        let producer = connect(&mut router, "producer", &[]);
        let subscriber = connect(&mut router, "subscriber", &[Capability::Events]);
        let now = Instant::now();
        let mut last_actions = Vec::new();

        for index in 0..=EVENT_HISTORY_LIMIT {
            let request_id = format!("history-{index}");
            let origin_id = OriginId::new(format!("origin-{index}"));
            let operation_id = OperationId::new(format!("operation-{request_id}"));
            let mut next_proposal = proposal(&request_id, 1_000);
            next_proposal.origin_id = origin_id.clone();
            router.message(&producer, WireMessage::Proposal(next_proposal), now);
            let event_actions = router.message(
                &producer,
                WireMessage::VerifiedEvent(VerifiedEvent {
                    origin_id: origin_id.clone(),
                    operation_id: operation_id.clone(),
                    event_id: EventId::new(format!("event-{index}")),
                    sequence: 1,
                    item: VerifiedItem::Rename {
                        source: path("/old"),
                        actual_destination: path("/new"),
                        subtree: false,
                    },
                }),
                now,
            );
            if index == EVENT_HISTORY_LIMIT {
                last_actions = event_actions;
            }
            router.message(
                &producer,
                WireMessage::TerminalOutcome(TerminalOutcome {
                    origin_id,
                    operation_id,
                    request_id: request(&request_id),
                    status: TerminalStatus::Committed,
                    reason: None,
                }),
                now,
            );
        }

        assert_eq!(router.event_ids.len(), EVENT_HISTORY_LIMIT);
        assert_eq!(router.event_order.len(), EVENT_HISTORY_LIMIT);
        assert_eq!(router.last_sequence.len(), EVENT_HISTORY_LIMIT);
        assert_eq!(router.origin_order.len(), EVENT_HISTORY_LIMIT);
        assert!(matches!(
            last_actions.as_slice(),
            [
                Action::Send(
                    id,
                    WireMessage::Reconciliation(Reconciliation {
                        reason: ReconciliationReason::Reconnected,
                        roots,
                    })
                ),
                Action::Send(_, WireMessage::VerifiedEvent(_)),
            ] if id == &subscriber && roots.is_empty()
        ));
    }
}
