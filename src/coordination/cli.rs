use super::{
    client::{Client, Notice},
    protocol::{
        ClientMessage, ErrorCode, ErrorMessage, Hello, PreflightReply, ProtocolError, RequestId,
        ServerMessage, WireMessage, read_json_line, write_json_line,
    },
};
use anyhow::{Context, Result, anyhow};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const INPUT_CAPACITY: usize = 32;
const MAX_PENDING_REPLIES: usize = 128;
const MAX_CORRELATION_AGE: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

type PendingReplies = BTreeMap<RequestId, Instant>;

enum Input {
    Message(ClientMessage),
    Eof,
    Error(String),
}

pub(crate) fn run_cli() -> Result<()> {
    let hello = {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        let Some(hello) = read_initial_hello(&mut input)? else {
            return Ok(());
        };
        hello
    };

    let (input_tx, input_rx) = mpsc::sync_channel(INPUT_CAPACITY);
    thread::Builder::new()
        .name("elio-coordination-stdin".into())
        .spawn(move || read_input(input_tx))
        .context("failed to start coordination stdin reader")?;

    let client = Client::new(hello);
    let stdout = io::stdout();
    let mut output = stdout.lock();
    let mut pending = PendingReplies::new();

    loop {
        while let Some(notice) = client.try_recv() {
            if !forward_notice(notice, &mut pending, &mut output)? {
                return Ok(());
            }
        }

        match input_rx.recv_timeout(POLL_INTERVAL) {
            Ok(Input::Message(message)) => {
                prune_expired(&mut pending);
                match take_correlated_reply(message, &mut pending) {
                    Ok(reply) => {
                        if !client.send(WireMessage::PreflightReply(reply)) {
                            eprintln!("coordination reply dropped while broker is unavailable");
                        }
                    }
                    Err(reason) => eprintln!("{reason}"),
                }
            }
            Ok(Input::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(Input::Error(error)) => return Err(anyhow!(error)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn read_initial_hello(input: &mut impl BufRead) -> Result<Option<Hello>> {
    match read_json_line::<_, ClientMessage>(input).context("failed to read coordination hello")? {
        None => Ok(None),
        Some(ClientMessage::Hello(hello)) => Ok(Some(hello)),
        Some(ClientMessage::PreflightReply(_)) => {
            Err(anyhow!("the first coordination message must be hello"))
        }
    }
}

fn read_input(sender: mpsc::SyncSender<Input>) {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    loop {
        let message = match read_json_line::<_, ClientMessage>(&mut input) {
            Ok(Some(message)) => Input::Message(message),
            Ok(None) => Input::Eof,
            Err(error) => Input::Error(error.to_string()),
        };
        let finished = matches!(message, Input::Eof | Input::Error(_));
        if sender.send(message).is_err() || finished {
            return;
        }
    }
}

fn forward_notice(
    notice: Notice,
    pending: &mut PendingReplies,
    output: &mut impl Write,
) -> Result<bool> {
    let message = match notice {
        Notice::Ready(message) => {
            pending.clear();
            Some(ServerMessage::Ready(message))
        }
        Notice::Proposal(message) => {
            prune_expired(pending);
            if pending.len() == MAX_PENDING_REPLIES && !pending.contains_key(&message.request_id) {
                eprintln!("coordination proposal dropped: too many pending replies");
                None
            } else {
                let expires = Instant::now() + message_deadline(message.deadline_ms);
                pending.insert(message.request_id.clone(), expires);
                Some(ServerMessage::Proposal(message))
            }
        }
        Notice::TerminalOutcome(message) => Some(ServerMessage::TerminalOutcome(message)),
        Notice::VerifiedEvent(message) => Some(ServerMessage::VerifiedEvent(message)),
        Notice::Reconciliation(message) => Some(ServerMessage::Reconciliation(message)),
        Notice::Error(message) => Some(ServerMessage::Error(message)),
        Notice::PreflightResult(_) => {
            eprintln!("broker sent a preflight result to the coordination helper");
            None
        }
        Notice::Disconnected(reason) => {
            pending.clear();
            eprintln!("coordination broker disconnected: {reason}");
            Some(ServerMessage::Error(ErrorMessage {
                code: ErrorCode::BrokerUnavailable,
                message: format!("coordination broker disconnected: {reason}"),
                request_id: None,
            }))
        }
    };

    match message {
        Some(message) => write_server_message(output, &message),
        None => Ok(true),
    }
}

fn write_server_message(output: &mut impl Write, message: &ServerMessage) -> Result<bool> {
    match write_json_line(output, message) {
        Ok(()) => Ok(true),
        Err(ProtocolError::Io(error)) if error.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(error).context("failed to write coordination message"),
    }
}

fn take_correlated_reply(
    message: ClientMessage,
    pending: &mut PendingReplies,
) -> std::result::Result<PreflightReply, &'static str> {
    let ClientMessage::PreflightReply(reply) = message else {
        return Err("coordination hello is only allowed as the first message");
    };
    if pending.remove(reply.request_id()).is_none() {
        return Err("coordination preflight reply has no pending proposal");
    }
    Ok(reply)
}

fn prune_expired(pending: &mut PendingReplies) {
    let now = Instant::now();
    pending.retain(|_, expires| *expires > now);
}

fn message_deadline(deadline_ms: u64) -> Duration {
    Duration::from_millis(deadline_ms).min(MAX_CORRELATION_AGE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordination::protocol::Capability;
    use std::{collections::BTreeSet, io::Cursor};

    fn hello() -> Hello {
        Hello {
            client_name: "cli-test".into(),
            capabilities: BTreeSet::from([Capability::Preflight]),
        }
    }

    #[test]
    fn requires_hello_as_the_first_message() {
        let mut encoded = Vec::new();
        write_json_line(&mut encoded, &ClientMessage::Hello(hello())).unwrap();
        assert_eq!(
            read_initial_hello(&mut Cursor::new(encoded))
                .unwrap()
                .unwrap(),
            hello()
        );

        let mut encoded = Vec::new();
        write_json_line(
            &mut encoded,
            &ClientMessage::PreflightReply(PreflightReply::Safe {
                request_id: RequestId::new("request"),
            }),
        )
        .unwrap();
        assert!(read_initial_hello(&mut Cursor::new(encoded)).is_err());
    }

    #[test]
    fn forwards_only_one_reply_for_a_pending_proposal() {
        let request_id = RequestId::new("pending");
        let reply = PreflightReply::Safe {
            request_id: request_id.clone(),
        };
        let mut pending =
            PendingReplies::from([(request_id, Instant::now() + Duration::from_secs(1))]);

        assert_eq!(
            take_correlated_reply(ClientMessage::PreflightReply(reply.clone()), &mut pending)
                .unwrap(),
            reply
        );
        assert!(take_correlated_reply(ClientMessage::PreflightReply(reply), &mut pending).is_err());
        assert!(take_correlated_reply(ClientMessage::Hello(hello()), &mut pending).is_err());
    }
}
