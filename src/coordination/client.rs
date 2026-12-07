use super::{
    Stream,
    protocol::{
        ErrorMessage, Hello, PreflightResult, Proposal, Ready, Reconciliation, TerminalOutcome,
        VerifiedEvent, WireMessage, read_json_line, write_json_line,
    },
};
use std::{
    collections::VecDeque,
    io::{self, BufReader},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread,
    time::Duration,
};

const OUTBOUND_CAPACITY: usize = 64;
const NOTICE_CAPACITY: usize = 64;
const READER_CAPACITY: usize = 8;
const CONNECTION_POLL: Duration = Duration::from_millis(10);
const INITIAL_BACKOFF: Duration = Duration::from_millis(25);
const MAX_BACKOFF: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(crate) enum Notice {
    Ready(Ready),
    #[expect(dead_code)]
    PreflightResult(PreflightResult),
    Proposal(Proposal),
    TerminalOutcome(TerminalOutcome),
    VerifiedEvent(VerifiedEvent),
    Reconciliation(Reconciliation),
    Error(ErrorMessage),
    Disconnected(String),
}

pub(crate) struct Client {
    outbound: SyncSender<Outbound>,
    notices: Arc<Mutex<VecDeque<Notice>>>,
    generation: Arc<AtomicU64>,
}

impl Client {
    pub(crate) fn new(hello: Hello) -> Self {
        Self::new_with_connector(hello, super::join_broker)
    }

    pub(crate) fn send(&self, message: WireMessage) -> bool {
        if !outbound_message(&message) {
            return false;
        }
        let generation = self.generation.load(Ordering::Acquire);
        generation != 0
            && self
                .outbound
                .try_send(Outbound {
                    generation,
                    message,
                })
                .is_ok()
    }

    pub(crate) fn try_recv(&self) -> Option<Notice> {
        lock(&self.notices).pop_front()
    }

    fn new_with_connector<F>(hello: Hello, connector: F) -> Self
    where
        F: FnMut() -> io::Result<Stream> + Send + 'static,
    {
        let (outbound, outbound_rx) = mpsc::sync_channel(OUTBOUND_CAPACITY);
        let notices = Arc::new(Mutex::new(VecDeque::with_capacity(NOTICE_CAPACITY)));
        let generation = Arc::new(AtomicU64::new(0));
        let worker_notices = Arc::clone(&notices);
        let worker_generation = Arc::clone(&generation);

        if let Err(error) = thread::Builder::new()
            .name("elio-coordination-client".into())
            .spawn(move || {
                run_worker(
                    hello,
                    connector,
                    outbound_rx,
                    worker_notices,
                    worker_generation,
                )
            })
        {
            replace_with_disconnect(
                &notices,
                format!("failed to start coordination client: {error}"),
            );
        }

        Self {
            outbound,
            notices,
            generation,
        }
    }
}

struct Outbound {
    generation: u64,
    message: WireMessage,
}

enum ReadEvent {
    Message(WireMessage),
    Disconnected(String),
}

fn run_worker<F>(
    hello: Hello,
    mut connector: F,
    outbound: Receiver<Outbound>,
    notices: Arc<Mutex<VecDeque<Notice>>>,
    active_generation: Arc<AtomicU64>,
) where
    F: FnMut() -> io::Result<Stream>,
{
    let mut backoff = INITIAL_BACKOFF;
    let mut ever_ready = false;
    let mut generation = 1_u64;

    loop {
        if discard_outbound(&outbound) {
            return;
        }

        let stream = match connector() {
            Ok(stream) => stream,
            Err(_) => {
                if wait_for_retry(&outbound, backoff) {
                    return;
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };

        let (reason, became_ready) = run_connection(
            stream,
            &hello,
            generation,
            ever_ready,
            &outbound,
            &notices,
            &active_generation,
        );
        ever_ready |= became_ready;
        if became_ready {
            backoff = INITIAL_BACKOFF;
        }

        let was_connected = active_generation.swap(0, Ordering::AcqRel) != 0;
        let Some(reason) = reason else {
            return;
        };
        if was_connected {
            replace_with_disconnect(&notices, reason);
        }

        generation = generation.wrapping_add(1).max(1);
        if wait_for_retry(&outbound, backoff) {
            return;
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

fn run_connection(
    mut stream: Stream,
    hello: &Hello,
    generation: u64,
    reconnecting: bool,
    outbound: &Receiver<Outbound>,
    notices: &Arc<Mutex<VecDeque<Notice>>>,
    active_generation: &AtomicU64,
) -> (Option<String>, bool) {
    if let Err(error) = write_json_line(&mut stream, &WireMessage::Hello(hello.clone())) {
        return (Some(error.to_string()), false);
    }

    let reader = match stream.try_clone() {
        Ok(reader) => reader,
        Err(error) => return (Some(error.to_string()), false),
    };
    let (read_tx, read_rx) = mpsc::sync_channel(READER_CAPACITY);
    if let Err(error) = thread::Builder::new()
        .name("elio-coordination-reader".into())
        .spawn(move || read_connection(reader, read_tx))
    {
        shutdown(&stream);
        return (
            Some(format!("failed to start coordination reader: {error}")),
            false,
        );
    }

    let mut ready = false;
    let reason = 'connection: loop {
        match read_rx.recv_timeout(CONNECTION_POLL) {
            Ok(ReadEvent::Message(message)) => match message {
                WireMessage::Ready(mut message) if !ready => {
                    message.reconciliation_required |= reconnecting;
                    active_generation.store(generation, Ordering::Release);
                    ready = true;
                    if !push_notice(notices, Notice::Ready(message)) {
                        break 'connection "coordination notification queue overflow".into();
                    }
                }
                WireMessage::Ready(_) => {
                    break 'connection "broker sent a duplicate ready message".into();
                }
                WireMessage::Error(message) if !ready => {
                    if !push_notice(notices, Notice::Error(message)) {
                        break 'connection "coordination notification queue overflow".into();
                    }
                }
                WireMessage::Hello(_) | WireMessage::PreflightReply(_) => {
                    break 'connection "broker sent a client-only message".into();
                }
                _ if !ready => {
                    break 'connection "broker sent a message before ready".into();
                }
                message => {
                    let notice = match message {
                        WireMessage::PreflightResult(message) => Notice::PreflightResult(message),
                        WireMessage::Proposal(message) => Notice::Proposal(message),
                        WireMessage::TerminalOutcome(message) => Notice::TerminalOutcome(message),
                        WireMessage::VerifiedEvent(message) => Notice::VerifiedEvent(message),
                        WireMessage::Reconciliation(message) => Notice::Reconciliation(message),
                        WireMessage::Error(message) => Notice::Error(message),
                        WireMessage::Hello(_)
                        | WireMessage::Ready(_)
                        | WireMessage::PreflightReply(_) => unreachable!(),
                    };
                    if !push_notice(notices, notice) {
                        break 'connection "coordination notification queue overflow".into();
                    }
                }
            },
            Ok(ReadEvent::Disconnected(reason)) => break 'connection reason,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break 'connection "coordination reader stopped".into();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        for _ in 0..OUTBOUND_CAPACITY {
            match outbound.try_recv() {
                Ok(message) if ready && message.generation == generation => {
                    if let Err(error) = write_json_line(&mut stream, &message.message) {
                        break 'connection error.to_string();
                    }
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    shutdown(&stream);
                    return (None, ready);
                }
            }
        }
    };

    shutdown(&stream);
    (Some(reason), ready)
}

fn read_connection(stream: Stream, sender: SyncSender<ReadEvent>) {
    let mut reader = BufReader::new(stream);
    loop {
        let event = match read_json_line::<_, WireMessage>(&mut reader) {
            Ok(Some(message)) => ReadEvent::Message(message),
            Ok(None) => ReadEvent::Disconnected("coordination broker closed the connection".into()),
            Err(error) => ReadEvent::Disconnected(error.to_string()),
        };
        let disconnected = matches!(event, ReadEvent::Disconnected(_));
        if disconnected {
            shutdown(reader.get_ref());
        }
        match sender.try_send(event) {
            Ok(()) if !disconnected => {}
            Ok(()) | Err(mpsc::TrySendError::Disconnected(_)) => return,
            Err(mpsc::TrySendError::Full(_)) => {
                shutdown(reader.get_ref());
                return;
            }
        }
    }
}

fn outbound_message(message: &WireMessage) -> bool {
    matches!(
        message,
        WireMessage::Proposal(_)
            | WireMessage::PreflightReply(_)
            | WireMessage::TerminalOutcome(_)
            | WireMessage::VerifiedEvent(_)
            | WireMessage::Reconciliation(_)
    )
}

fn discard_outbound(outbound: &Receiver<Outbound>) -> bool {
    loop {
        match outbound.try_recv() {
            Ok(_) => {}
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => return true,
        }
    }
}

fn wait_for_retry(outbound: &Receiver<Outbound>, delay: Duration) -> bool {
    match outbound.recv_timeout(delay) {
        Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => false,
        Err(mpsc::RecvTimeoutError::Disconnected) => true,
    }
}

fn push_notice(notices: &Mutex<VecDeque<Notice>>, notice: Notice) -> bool {
    let mut notices = lock(notices);
    if notices.len() == NOTICE_CAPACITY {
        return false;
    }
    notices.push_back(notice);
    true
}

fn replace_with_disconnect(notices: &Mutex<VecDeque<Notice>>, reason: String) {
    let mut notices = lock(notices);
    notices.clear();
    notices.push_back(Notice::Disconnected(reason));
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(unix)]
fn shutdown(stream: &Stream) {
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[cfg(windows)]
fn shutdown(stream: &Stream) {
    let _ = stream.shutdown();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::coordination::protocol::{
        Capability, ConnectionId, ErrorCode, PreflightReply, RequestId,
    };
    use std::{
        collections::{BTreeSet, VecDeque},
        os::unix::net::UnixStream,
        sync::mpsc,
        time::Instant,
    };

    fn hello() -> Hello {
        Hello {
            client_name: "client-test".into(),
            capabilities: BTreeSet::from([Capability::Preflight]),
        }
    }

    fn ready(id: &str) -> WireMessage {
        WireMessage::Ready(Ready {
            connection_id: ConnectionId::new(id),
            capabilities: BTreeSet::from([Capability::Preflight]),
            reconciliation_required: false,
        })
    }

    fn next_notice(client: &Client) -> Notice {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(notice) = client.try_recv() {
                return notice;
            }
            assert!(Instant::now() < deadline, "timed out waiting for notice");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn read_wire(stream: &UnixStream) -> WireMessage {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        read_json_line(&mut reader).unwrap().unwrap()
    }

    #[test]
    fn handshakes_again_after_disconnect_without_blocking_sends() {
        let (client_one, mut broker_one) = UnixStream::pair().unwrap();
        let (client_two, mut broker_two) = UnixStream::pair().unwrap();
        let mut streams = VecDeque::from([client_one, client_two]);
        let client = Client::new_with_connector(hello(), move || {
            streams
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no test broker"))
        });
        assert!(
            !client.send(WireMessage::PreflightReply(PreflightReply::Safe {
                request_id: RequestId::new("too-early"),
            }))
        );

        let (release_tx, release_rx) = mpsc::channel();
        let (received_tx, received_rx) = mpsc::channel();
        let broker = thread::spawn(move || {
            assert!(matches!(read_wire(&broker_one), WireMessage::Hello(_)));
            write_json_line(&mut broker_one, &ready("one")).unwrap();
            release_rx.recv().unwrap();
            drop(broker_one);

            assert!(matches!(read_wire(&broker_two), WireMessage::Hello(_)));
            write_json_line(&mut broker_two, &ready("two")).unwrap();
            let message = read_wire(&broker_two);
            received_tx.send(message).unwrap();
            release_rx.recv().unwrap();
        });

        assert!(matches!(next_notice(&client), Notice::Ready(_)));
        release_tx.send(()).unwrap();
        assert!(matches!(next_notice(&client), Notice::Disconnected(_)));
        match next_notice(&client) {
            Notice::Ready(message) => assert!(message.reconciliation_required),
            notice => panic!("expected ready, got {notice:?}"),
        }

        let reply = PreflightReply::Safe {
            request_id: RequestId::new("reply-two"),
        };
        assert!(client.send(WireMessage::PreflightReply(reply.clone())));
        assert_eq!(
            received_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            WireMessage::PreflightReply(reply)
        );
        release_tx.send(()).unwrap();
        broker.join().unwrap();
    }

    #[test]
    fn notification_backpressure_forces_reconciliation_on_reconnect() {
        let (client_one, mut broker_one) = UnixStream::pair().unwrap();
        let (client_two, mut broker_two) = UnixStream::pair().unwrap();
        let mut streams = VecDeque::from([client_one, client_two]);
        let client = Client::new_with_connector(hello(), move || {
            streams
                .pop_front()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no test broker"))
        });
        let (flood_tx, flood_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (reconnected_tx, reconnected_rx) = mpsc::channel();
        let broker = thread::spawn(move || {
            assert!(matches!(read_wire(&broker_one), WireMessage::Hello(_)));
            write_json_line(&mut broker_one, &ready("one")).unwrap();
            flood_rx.recv().unwrap();
            for index in 0..=NOTICE_CAPACITY {
                let message = WireMessage::Error(ErrorMessage {
                    code: ErrorCode::Internal,
                    message: format!("error-{index}"),
                    request_id: None,
                });
                if write_json_line(&mut broker_one, &message).is_err() {
                    break;
                }
            }
            drop(broker_one);

            assert!(matches!(read_wire(&broker_two), WireMessage::Hello(_)));
            write_json_line(&mut broker_two, &ready("two")).unwrap();
            reconnected_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });

        assert!(matches!(next_notice(&client), Notice::Ready(_)));
        flood_tx.send(()).unwrap();
        reconnected_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(next_notice(&client), Notice::Disconnected(_)));
        match next_notice(&client) {
            Notice::Ready(message) => assert!(message.reconciliation_required),
            notice => panic!("expected reconnect ready, got {notice:?}"),
        }
        release_tx.send(()).unwrap();
        broker.join().unwrap();
    }

    #[test]
    fn send_reports_full_and_disconnected_channels() {
        let (outbound, receiver) = mpsc::sync_channel(0);
        let client = Client {
            outbound,
            notices: Arc::new(Mutex::new(VecDeque::new())),
            generation: Arc::new(AtomicU64::new(1)),
        };
        let message = || {
            WireMessage::PreflightReply(PreflightReply::Safe {
                request_id: RequestId::new("request"),
            })
        };

        assert!(!client.send(message()));
        drop(receiver);
        assert!(!client.send(message()));
    }

    #[test]
    fn rejects_server_only_outbound_messages() {
        assert!(!outbound_message(&ready("server-only")));
        assert!(!outbound_message(&WireMessage::Error(ErrorMessage {
            code: ErrorCode::Internal,
            message: "server-only".into(),
            request_id: None,
        })));
        assert!(outbound_message(&WireMessage::PreflightReply(
            PreflightReply::Safe {
                request_id: RequestId::new("request"),
            }
        )));
    }
}
