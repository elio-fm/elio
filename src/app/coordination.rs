use super::App;
use crate::{
    background_jobs::job_results::{PasteBuild, TrashBuild},
    coordination::{
        client::{Client, Notice},
        path::NativePath,
        protocol::{
            Capability, ConnectionId, EventId, Hello, OperationId, OperationKind, OriginId,
            PreflightVerdict, Proposal, ProposalTarget, Reconciliation, ReconciliationReason,
            RequestId, TerminalOutcome, TerminalStatus, VerifiedEvent, VerifiedItem, WireMessage,
        },
    },
    file_browser::{DirectoryHistoryMode, DirectoryLoadCompletion, PendingDirectoryLoad},
    file_operations::{ClipOp, PasteRequest, RenameOp, RenamePlan, TrashOverlay},
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const UNPROTECTED_WARNING: &str = "Coordination unavailable; other applications were not checked";

#[derive(Clone)]
struct OperationRef {
    operation_id: OperationId,
    request_id: RequestId,
    operation: OperationKind,
    target_count: usize,
    publish_paths: bool,
}

fn terminal_outcome(
    origin_id: OriginId,
    reference: &OperationRef,
    status: TerminalStatus,
    reason: Option<String>,
) -> TerminalOutcome {
    TerminalOutcome {
        origin_id,
        operation_id: reference.operation_id.clone(),
        request_id: reference.request_id.clone(),
        status,
        reason: if reference.publish_paths {
            reason
        } else {
            None
        },
    }
}

pub(crate) enum PendingMutation {
    Rename { plan: RenamePlan, duplicate: bool },
    BulkRename { plan: Vec<RenameOp>, editor: bool },
    Paste(PasteRequest),
    Trash(TrashOverlay),
}

struct Pending {
    reference: OperationRef,
    mutation: PendingMutation,
    expires: Instant,
}

struct AwaitingBroker {
    operation: OperationKind,
    targets: Vec<(PathBuf, Option<PathBuf>, bool)>,
    mutation: PendingMutation,
    expires: Instant,
}

pub(crate) struct CoordinationState {
    client: Client,
    origin_id: OriginId,
    seen: HashMap<OriginId, (u64, EventId)>,
    ready: bool,
    next_id: u64,
    sequence: u64,
    pending: Option<Pending>,
    cancelled: HashMap<RequestId, OperationRef>,
    awaiting_broker: Option<AwaitingBroker>,
    trash_jobs: HashMap<u64, OperationRef>,
    trash_published: HashMap<u64, HashSet<PathBuf>>,
    unprotected_trash_jobs: HashSet<u64>,
    pending_reconciliation: VecDeque<(OperationId, Vec<NativePath>)>,
    paste_jobs: HashMap<u64, OperationRef>,
    unprotected_paste_jobs: HashSet<u64>,
    event_reconciliation_token: Option<u64>,
    buffered_events: VecDeque<VerifiedEvent>,
    pending_terminals: VecDeque<TerminalOutcome>,
}

impl App {
    pub(crate) fn enable_coordination(&mut self, origin_id: Option<String>) {
        let origin_id = OriginId::new(origin_id.unwrap_or_else(|| {
            format!(
                "elio-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            )
        }));
        self.coordination = Some(CoordinationState {
            client: Client::new(Hello {
                client_name: "elio".into(),
                capabilities: [Capability::Events].into_iter().collect(),
            }),
            origin_id,
            seen: HashMap::new(),
            ready: false,
            next_id: 0,
            sequence: 0,
            pending: None,
            cancelled: HashMap::new(),
            awaiting_broker: None,
            trash_jobs: HashMap::new(),
            trash_published: HashMap::new(),
            unprotected_trash_jobs: HashSet::new(),
            pending_reconciliation: VecDeque::new(),
            paste_jobs: HashMap::new(),
            unprotected_paste_jobs: HashSet::new(),
            event_reconciliation_token: None,
            buffered_events: VecDeque::new(),
            pending_terminals: VecDeque::new(),
        });
    }

    pub(crate) fn coordination_pending(&self) -> bool {
        self.coordination
            .as_ref()
            .is_some_and(|state| state.pending.is_some() || state.awaiting_broker.is_some())
    }

    pub(crate) fn cancel_waiting_for_broker(&mut self) -> bool {
        let Some(awaiting) = self
            .coordination
            .as_mut()
            .and_then(|state| state.awaiting_broker.take())
        else {
            return false;
        };
        self.restore_unstarted(awaiting.mutation);
        self.status = "Operation cancelled while connecting to other applications".into();
        true
    }

    pub(crate) fn cancel_pending_preflight(&mut self) -> bool {
        let Some(state) = self.coordination.as_mut() else {
            return false;
        };
        let Some(pending) = state.pending.take() else {
            return false;
        };
        state
            .cancelled
            .insert(pending.reference.request_id.clone(), pending.reference);
        self.restore_unstarted(pending.mutation);
        self.status = "Operation cancelled while checking other applications".into();
        true
    }

    pub(crate) fn begin_coordinated_rename(
        &mut self,
        plan: RenamePlan,
        duplicate: bool,
    ) -> anyhow::Result<()> {
        let targets = vec![(
            plan.source.clone(),
            Some(plan.destination.clone()),
            plan.affects_subtree,
        )];
        self.begin_coordinated(
            OperationKind::Rename,
            targets,
            PendingMutation::Rename { plan, duplicate },
        )
    }

    pub(crate) fn begin_coordinated_bulk_rename(
        &mut self,
        plan: Vec<RenameOp>,
        editor: bool,
    ) -> anyhow::Result<()> {
        if plan.is_empty() {
            return self.apply_coordinated_bulk_rename(plan, editor, None);
        }
        let targets = plan
            .iter()
            .map(|op| {
                (
                    op.old_path.clone(),
                    Some(op.new_path.clone()),
                    op.affects_subtree,
                )
            })
            .collect();
        self.begin_coordinated(
            OperationKind::Rename,
            targets,
            PendingMutation::BulkRename { plan, editor },
        )
    }

    pub(crate) fn begin_cut_or_copy_paste(&mut self, request: PasteRequest) -> anyhow::Result<()> {
        if request.op != ClipOp::Cut {
            return self.execute_coordinated(PendingMutation::Paste(request), None);
        }
        let mut targets = Vec::new();
        for (source, destination) in request.paths.iter().zip(
            request
                .planned_destinations
                .as_ref()
                .expect("cut destinations were planned"),
        ) {
            let Some(destination) = destination else {
                continue;
            };
            if source == destination {
                continue;
            }
            let subtree = match std::fs::symlink_metadata(source) {
                Ok(metadata) => metadata.file_type().is_dir(),
                Err(error) => {
                    self.file_operations.abort_paste_preflight(&request);
                    self.status = format!(
                        "Could not check {} before moving: {error}",
                        source.display()
                    );
                    return Ok(());
                }
            };
            targets.push((source.clone(), Some(destination.clone()), subtree));
        }
        if targets.is_empty() {
            return self.execute_coordinated(PendingMutation::Paste(request), None);
        }
        self.begin_coordinated(
            OperationKind::Move,
            targets,
            PendingMutation::Paste(request),
        )
    }

    pub(crate) fn begin_coordinated(
        &mut self,
        operation: OperationKind,
        targets: Vec<(PathBuf, Option<PathBuf>, bool)>,
        mutation: PendingMutation,
    ) -> anyhow::Result<()> {
        if self
            .coordination
            .as_ref()
            .is_some_and(|state| state.pending.is_some() || state.awaiting_broker.is_some())
        {
            self.restore_unstarted(mutation);
            self.status = "Waiting for another application's safety check".into();
            return Ok(());
        }
        let Some(state) = self.coordination.as_mut() else {
            return self.execute_coordinated(mutation, None);
        };
        if !state.ready {
            state.awaiting_broker = Some(AwaitingBroker {
                operation,
                targets,
                mutation,
                expires: Instant::now() + crate::config::preflight_timeout(),
            });
            self.status = "Connecting to other applications…".into();
            return Ok(());
        }
        let target_count = targets.len();
        let mut planned = Vec::with_capacity(target_count);
        for (source, destination, subtree) in targets {
            let source = NativePath::new(source);
            let destination = destination.map(NativePath::new).transpose();
            match (source, destination) {
                (Ok(source), Ok(proposed_destination)) => planned.push(ProposalTarget {
                    source,
                    proposed_destination,
                    subtree,
                }),
                _ => {
                    self.restore_unstarted(mutation);
                    self.status =
                        "Operation cancelled: coordination requires absolute native paths".into();
                    return Ok(());
                }
            }
        }
        if planned.is_empty() {
            return self.execute_coordinated(mutation, None);
        }
        let state = self
            .coordination
            .as_mut()
            .expect("coordination state was checked");
        state.next_id += 1;
        let id = format!("{}-{}", state.origin_id.0, state.next_id);
        let reference = OperationRef {
            operation_id: OperationId::new(id.clone()),
            request_id: RequestId::new(id),
            operation,
            target_count,
            publish_paths: true,
        };
        let timeout = crate::config::preflight_timeout();
        let proposal = Proposal {
            origin_id: state.origin_id.clone(),
            operation_id: reference.operation_id.clone(),
            request_id: reference.request_id.clone(),
            deadline_ms: timeout.as_millis() as u64,
            operation,
            targets: planned,
        };
        if !state.client.send(WireMessage::Proposal(proposal)) {
            state.ready = false;
            self.restore_unstarted(mutation);
            self.status =
                "Operation cancelled: coordination connection is overloaded or lost".into();
            return Ok(());
        }
        state.pending = Some(Pending {
            reference,
            mutation,
            expires: Instant::now() + timeout + Duration::from_millis(150),
        });
        self.status = "Checking other applications…".into();
        Ok(())
    }

    pub(crate) fn process_coordination_notifications(&mut self) -> bool {
        let active_load_token = self
            .file_browser
            .directory_runtime
            .pending_load
            .as_ref()
            .map(|load| load.token);
        let mut pause_events = self
            .coordination
            .as_ref()
            .and_then(|state| state.event_reconciliation_token)
            .is_some_and(|token| active_load_token == Some(token));
        if !pause_events && let Some(state) = self.coordination.as_mut() {
            state.event_reconciliation_token = None;
        }
        let mut changed = false;
        while !pause_events {
            let event = self
                .coordination
                .as_mut()
                .and_then(|state| state.buffered_events.pop_front());
            let Some(event) = event else {
                break;
            };
            pause_events = self.apply_coordination_event(event);
            changed = true;
        }
        while let Some(notice) = self
            .coordination
            .as_ref()
            .and_then(|state| state.client.try_recv())
        {
            match notice {
                Notice::Ready(ready) => {
                    let awaiting = self.coordination.as_mut().and_then(|state| {
                        state.ready = true;
                        state.awaiting_broker.take()
                    });
                    if ready.reconciliation_required {
                        pause_events |= self.begin_coordination_reconciliation(&[]);
                    }
                    if let Some(awaiting) = awaiting
                        && let Err(error) = self.begin_coordinated(
                            awaiting.operation,
                            awaiting.targets,
                            awaiting.mutation,
                        )
                    {
                        self.status = format!("Operation failed: {error}");
                    }
                    changed = true;
                }
                Notice::PreflightResult(result) => {
                    let cancelled = self
                        .coordination
                        .as_mut()
                        .and_then(|state| state.cancelled.remove(&result.request_id));
                    if let Some(reference) = cancelled {
                        self.terminal(
                            &reference,
                            TerminalStatus::Aborted,
                            Some("cancelled by user".into()),
                        );
                    } else {
                        let pending = self.coordination.as_mut().and_then(|state| {
                            if state.pending.as_ref().is_some_and(|pending| {
                                pending.reference.request_id == result.request_id
                            }) {
                                state.pending.take()
                            } else {
                                None
                            }
                        });
                        if let Some(pending) = pending {
                            self.finish_preflight(pending, result.verdict);
                        }
                    }
                    changed = true;
                }
                Notice::VerifiedEvent(event) => {
                    if pause_events {
                        if let Some(state) = self.coordination.as_mut() {
                            state.buffered_events.push_back(event);
                        }
                    } else {
                        pause_events = self.apply_coordination_event(event);
                    }
                    changed = true;
                }
                Notice::Reconciliation(reconciliation) => {
                    pause_events |= self.begin_coordination_reconciliation(&reconciliation.roots);
                    changed = true;
                }
                Notice::Disconnected(_) => {
                    if let Some(state) = self.coordination.as_mut() {
                        state.ready = false;
                        state.pending_terminals.clear();
                        state.cancelled.clear();
                        state.pending_reconciliation.clear();
                    }
                    if let Some(pending) = self
                        .coordination
                        .as_mut()
                        .and_then(|state| state.pending.take())
                    {
                        self.abort_coordinated(
                            pending,
                            PreflightVerdict::PeerDisconnected {
                                connection_id: ConnectionId::new("broker"),
                            },
                        );
                    }
                    pause_events |= self.begin_coordination_reconciliation(&[]);
                    changed = true;
                }
                Notice::Error(error) => {
                    if let Some(pending) = self.coordination.as_mut().and_then(|state| {
                        if error.request_id.as_ref().is_some_and(|request_id| {
                            state
                                .pending
                                .as_ref()
                                .is_some_and(|pending| pending.reference.request_id == *request_id)
                        }) {
                            state.pending.take()
                        } else {
                            None
                        }
                    }) {
                        self.abort_coordinated(
                            pending,
                            PreflightVerdict::TimedOut {
                                connection_id: ConnectionId::new("broker"),
                            },
                        );
                    } else {
                        self.status = format!("Coordination: {}", error.message);
                    }
                    changed = true;
                }
                _ => {}
            }
        }
        let expired = self
            .coordination
            .as_ref()
            .and_then(|state| state.pending.as_ref())
            .is_some_and(|pending| Instant::now() >= pending.expires);
        if expired
            && let Some(pending) = self
                .coordination
                .as_mut()
                .and_then(|state| state.pending.take())
        {
            self.abort_coordinated(
                pending,
                PreflightVerdict::TimedOut {
                    connection_id: ConnectionId::new("broker"),
                },
            );
            changed = true;
        }
        let awaiting_expired = self
            .coordination
            .as_ref()
            .and_then(|state| state.awaiting_broker.as_ref())
            .is_some_and(|awaiting| Instant::now() >= awaiting.expires);
        if awaiting_expired
            && let Some(awaiting) = self
                .coordination
                .as_mut()
                .and_then(|state| state.awaiting_broker.take())
        {
            self.status = match self.execute_coordinated(awaiting.mutation, None) {
                Ok(()) => UNPROTECTED_WARNING.into(),
                Err(error) => format!("Operation failed: {error}; {UNPROTECTED_WARNING}"),
            };
            changed = true;
        }
        self.flush_coordination_outcomes();
        changed
    }
    fn finish_preflight(&mut self, mut pending: Pending, verdict: PreflightVerdict) {
        pending.reference.publish_paths = match verdict {
            PreflightVerdict::Safe | PreflightVerdict::NoParticipants => true,
            verdict if invoking_user_protection_unavailable(&verdict) => false,
            verdict => {
                self.abort_coordinated(pending, verdict);
                return;
            }
        };
        if let Err(error) = self.execute_coordinated(pending.mutation, Some(&pending.reference)) {
            self.status = self.status_after_unprotected_operation(
                format!("Operation failed: {error}"),
                Some(&pending.reference),
            );
        }
    }

    fn abort_coordinated(&mut self, pending: Pending, verdict: PreflightVerdict) {
        let unsafe_veto = matches!(&verdict, PreflightVerdict::Unsafe { .. });
        let (reason, visible) = match verdict {
            PreflightVerdict::Unsafe {
                connection_id,
                path,
                reason,
            } => (
                format!(
                    "peer {} reports {}: {reason}",
                    connection_id.0,
                    path.as_path().display()
                ),
                format!(
                    "{}: {reason} ({})",
                    connection_id.0,
                    path.as_path()
                        .file_name()
                        .unwrap_or(path.as_path().as_os_str())
                        .to_string_lossy()
                ),
            ),
            PreflightVerdict::UnableToCheck {
                connection_id,
                path,
                reason,
            } => (
                format!(
                    "peer {} cannot check {}: {reason}",
                    connection_id.0,
                    path.as_path().display()
                ),
                format!(
                    "{}: {reason} (cannot check {})",
                    connection_id.0,
                    path.as_path()
                        .file_name()
                        .unwrap_or(path.as_path().as_os_str())
                        .to_string_lossy()
                ),
            ),
            PreflightVerdict::TimedOut { connection_id } => (
                format!("safety check timed out for peer {}", connection_id.0),
                format!("Safety check timed out for peer {}", connection_id.0),
            ),
            PreflightVerdict::PeerDisconnected { connection_id } => (
                format!("peer {} disconnected", connection_id.0),
                format!("Peer {} disconnected", connection_id.0),
            ),
            PreflightVerdict::Safe | PreflightVerdict::NoParticipants => unreachable!(),
        };
        self.terminal(
            &pending.reference,
            TerminalStatus::Aborted,
            Some(reason.clone()),
        );
        let (cancelled, status_reason) = match pending.reference.operation {
            OperationKind::Move => ("Move", &visible),
            OperationKind::Trash => ("Trash", &visible),
            OperationKind::PermanentDelete => ("Delete", &visible),
            _ => ("Rename", &reason),
        };
        self.status = format!("{cancelled} cancelled: {status_reason}");
        match pending.mutation {
            PendingMutation::Rename { .. } => {
                if let Some(overlay) = self.file_operations.rename_overlay_mut() {
                    overlay.error = Some(visible);
                }
            }
            PendingMutation::BulkRename { editor: true, .. } => {
                if let Some(overlay) = self.file_operations.editor_rename_confirm_overlay_mut() {
                    overlay.error = Some(visible);
                }
            }
            PendingMutation::BulkRename { editor: false, .. } => {
                if let Some(overlay) = self.file_operations.bulk_rename_overlay_mut() {
                    let cursor = overlay.cursor_line;
                    if let Some(error) = overlay.line_errors.get_mut(cursor) {
                        *error = Some(visible);
                    }
                }
            }
            PendingMutation::Paste(request) => self.file_operations.abort_paste_preflight(&request),
            PendingMutation::Trash(overlay) => {
                if !unsafe_veto {
                    self.file_operations.restore_trash_overlay(overlay);
                }
            }
        }
    }

    fn restore_unstarted(&mut self, mutation: PendingMutation) {
        match mutation {
            PendingMutation::Paste(request) => self.file_operations.abort_paste_preflight(&request),
            PendingMutation::Trash(overlay) => self.file_operations.restore_trash_overlay(overlay),
            PendingMutation::Rename { .. } | PendingMutation::BulkRename { .. } => {}
        }
    }

    fn status_after_unprotected_operation(
        &self,
        status: String,
        reference: Option<&OperationRef>,
    ) -> String {
        if reference.is_some_and(|reference| !reference.publish_paths)
            || self.coordination.as_ref().is_some_and(|state| !state.ready)
        {
            format!("{status}; {UNPROTECTED_WARNING}")
        } else {
            status
        }
    }

    fn execute_coordinated(
        &mut self,
        mutation: PendingMutation,
        reference: Option<&OperationRef>,
    ) -> anyhow::Result<()> {
        match mutation {
            PendingMutation::Rename { plan, duplicate } => {
                self.apply_coordinated_rename(plan, duplicate, reference)
            }
            PendingMutation::BulkRename { plan, editor } => {
                self.apply_coordinated_bulk_rename(plan, editor, reference)
            }
            PendingMutation::Paste(request) => {
                let unprotected_move =
                    request.op == ClipOp::Cut
                        && request
                            .planned_destinations
                            .as_ref()
                            .is_some_and(|destinations| {
                                request.paths.iter().zip(destinations).any(
                                    |(source, destination)| {
                                        destination.as_ref().is_some_and(|path| path != source)
                                    },
                                )
                            });
                if self.job_scheduler.submit_paste(request.clone()) {
                    if let Some(state) = self.coordination.as_mut() {
                        if let Some(reference) = reference {
                            state.paste_jobs.insert(request.token, reference.clone());
                        } else if unprotected_move && !state.ready {
                            state.unprotected_paste_jobs.insert(request.token);
                        }
                    }
                } else {
                    self.file_operations.abort_paste_preflight(&request);
                    if let Some(reference) = reference {
                        self.terminal(
                            reference,
                            TerminalStatus::Failed,
                            Some("paste worker unavailable".into()),
                        );
                    }
                    self.status = "Paste worker unavailable".into();
                }
                Ok(())
            }
            PendingMutation::Trash(overlay) => self.apply_coordinated_trash(overlay, reference),
        }
    }

    fn apply_coordinated_trash(
        &mut self,
        overlay: TrashOverlay,
        reference: Option<&OperationRef>,
    ) -> anyhow::Result<()> {
        let target_paths = overlay
            .targets
            .iter()
            .map(|target| target.path.clone())
            .collect::<Vec<_>>();
        let source_cwd = match self.queue_directory_escape_for_paths(&target_paths) {
            Ok(path) => path,
            Err(error) => {
                self.file_operations.restore_trash_overlay(overlay);
                if let Some(reference) = reference {
                    self.terminal(reference, TerminalStatus::Failed, Some(error.to_string()));
                }
                return Err(error);
            }
        };
        let selected = self.file_browser.selected;
        let next_selection = self
            .file_browser
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !target_paths.contains(&entry.path))
            .find(|(index, _)| *index >= selected)
            .or_else(|| {
                self.file_browser
                    .entries
                    .iter()
                    .enumerate()
                    .rfind(|(_, entry)| !target_paths.contains(&entry.path))
            })
            .map(|(_, entry)| entry.path.clone());
        #[cfg(unix)]
        if !overlay.permanent && crate::file_operations::likely_cross_device_trash(&overlay.targets)
        {
            self.status = "Copying to trash…".into();
        }
        let saved_overlay = overlay.clone();
        let request = self.file_operations.start_trash(
            overlay,
            source_cwd,
            next_selection,
            self.duplicate_finder.session.is_some(),
        );
        if self.job_scheduler.submit_trash(request.clone()) {
            self.file_browser.selected_paths.clear();
            if let Some(state) = self.coordination.as_mut() {
                if let Some(reference) = reference {
                    state.trash_jobs.insert(request.token, reference.clone());
                } else if !state.ready {
                    state.unprotected_trash_jobs.insert(request.token);
                }
            }
        } else {
            self.file_operations.finish_trash_job(&[]);
            self.file_operations.restore_trash_overlay(saved_overlay);
            if let Some(reference) = reference {
                self.terminal(
                    reference,
                    TerminalStatus::Failed,
                    Some("trash worker unavailable".into()),
                );
            }
            self.status = "Trash worker unavailable".into();
        }
        Ok(())
    }

    fn apply_coordinated_rename(
        &mut self,
        plan: RenamePlan,
        duplicate: bool,
        reference: Option<&OperationRef>,
    ) -> anyhow::Result<()> {
        if !self.file_operations.rename_is_open() {
            if let Some(reference) = reference {
                self.terminal(
                    reference,
                    TerminalStatus::Aborted,
                    Some("rename cancelled".into()),
                );
            }
            self.status = "Rename cancelled".into();
            return Ok(());
        }
        let rechecked = self.file_operations.prepare_rename_plan(
            plan.destination.parent().unwrap_or_else(|| Path::new(".")),
            Some(plan.source.clone()),
        );
        if rechecked.as_ref() != Some(&plan) {
            let reason = self.file_operations.rename_error().map(str::to_owned);
            if let Some(reference) = reference {
                self.terminal(reference, TerminalStatus::Aborted, reason.clone());
            }
            self.status = self.status_after_unprotected_operation(
                reason.unwrap_or_else(|| "Rename changed; review and retry".into()),
                reference,
            );
            return Ok(());
        }
        let Some(completion) = self.file_operations.apply_rename_plan(&plan) else {
            let reason = self.file_operations.rename_error().map(str::to_owned);
            if let Some(reference) = reference {
                self.terminal(reference, TerminalStatus::Failed, reason.clone());
            }
            self.status = self.status_after_unprotected_operation(
                reason.unwrap_or_else(|| "Rename changed; review and retry".into()),
                reference,
            );
            return Ok(());
        };
        let duplicate_paths = duplicate.then(|| (plan.source.clone(), plan.destination.clone()));
        if let Some(reference) = reference {
            self.verified(
                reference,
                VerifiedItem::Rename {
                    source: NativePath::new(plan.source)?,
                    actual_destination: NativePath::new(plan.destination)?,
                    subtree: plan.affects_subtree,
                },
            );
            self.terminal(reference, TerminalStatus::Committed, None);
        }
        let status = self.status_after_unprotected_operation(completion.status, reference);
        if let Some((source, destination)) = duplicate_paths {
            self.apply_duplicate_rename_pairs(vec![(source, destination)]);
            self.status = status;
            return Ok(());
        }
        let cwd = self.file_browser.cwd.clone();
        self.queue_directory_load(PendingDirectoryLoad {
            token: 0,
            target_cwd: cwd.clone(),
            previous_cwd: cwd,
            previous_selected_path: None,
            previous_selection_name: None,
            reselect_path: Some(completion.new_path),
            history_mode: DirectoryHistoryMode::None,
            refresh_search: false,
            completion: DirectoryLoadCompletion::Status(status),
        })
    }

    fn apply_coordinated_bulk_rename(
        &mut self,
        plan: Vec<RenameOp>,
        editor: bool,
        reference: Option<&OperationRef>,
    ) -> anyhow::Result<()> {
        if (editor && !self.file_operations.editor_rename_confirm_is_open())
            || (!editor && !self.file_operations.bulk_rename_is_open())
        {
            if let Some(reference) = reference {
                self.terminal(
                    reference,
                    TerminalStatus::Aborted,
                    Some("rename cancelled".into()),
                );
            }
            self.status = "Rename cancelled".into();
            return Ok(());
        }
        let recheck_failure = if editor {
            match self.file_operations.prepare_editor_rename_plan() {
                Ok(Some(current)) if current == plan => None,
                Err(error) => Some(error),
                _ => Some("Rename changed during safety check; review and retry".into()),
            }
        } else {
            match self.file_operations.prepare_bulk_rename_plan() {
                Some(current) if current == plan => None,
                Some(_) => Some("Rename changed during safety check; review and retry".into()),
                None => Some(
                    self.file_operations
                        .bulk_rename_overlay_mut()
                        .and_then(|overlay| overlay.line_errors.get(overlay.cursor_line))
                        .and_then(Option::as_ref)
                        .cloned()
                        .unwrap_or_else(|| {
                            "Rename changed during safety check; review and retry".into()
                        }),
                ),
            }
        };
        if let Some(reason) = recheck_failure {
            if let Some(reference) = reference {
                self.terminal(reference, TerminalStatus::Aborted, Some(reason.clone()));
            }
            self.set_bulk_rename_error(editor, &reason);
            self.status = self.status_after_unprotected_operation(reason, reference);
            return Ok(());
        }
        let result = if editor {
            self.file_operations.apply_prepared_editor_rename(plan)
        } else {
            self.file_operations.apply_prepared_bulk_rename(plan)
        };
        match result {
            Ok(mut completion) => {
                if let Some(reference) = reference {
                    for op in &completion.settled_renames {
                        self.verified(
                            reference,
                            VerifiedItem::Rename {
                                source: NativePath::new(op.old_path.clone())?,
                                actual_destination: NativePath::new(op.new_path.clone())?,
                                subtree: op.affects_subtree,
                            },
                        );
                    }
                    self.terminal(reference, TerminalStatus::Committed, None);
                }
                completion.status =
                    self.status_after_unprotected_operation(completion.status, reference);
                self.apply_bulk_rename_completion(completion)
            }
            Err(failure) => {
                let uncertain = !failure.reconciliation_roots.is_empty();
                if let Some(reference) = reference {
                    if uncertain {
                        self.uncertain(reference, &failure.reconciliation_roots)?;
                    }
                    self.terminal(
                        reference,
                        if uncertain {
                            TerminalStatus::Uncertain
                        } else {
                            TerminalStatus::Failed
                        },
                        Some(failure.status.clone()),
                    );
                }
                self.set_bulk_rename_error(editor, &failure.status);
                self.status = self.status_after_unprotected_operation(failure.status, reference);
                Ok(())
            }
        }
    }
    fn set_bulk_rename_error(&mut self, editor: bool, status: &str) {
        if editor {
            if let Some(overlay) = self.file_operations.editor_rename_confirm_overlay_mut() {
                overlay.error = Some(status.to_owned());
            }
        } else if let Some(overlay) = self.file_operations.bulk_rename_overlay_mut() {
            let cursor = overlay.cursor_line;
            if let Some(line) = overlay.line_errors.get_mut(cursor) {
                *line = Some(status.to_owned());
            }
        }
    }

    pub(crate) fn coordinated_trash_result(
        &mut self,
        build: &TrashBuild,
    ) -> anyhow::Result<Option<String>> {
        let Some(state) = self.coordination.as_mut() else {
            return Ok(None);
        };
        let reference = if build.done {
            state.trash_jobs.remove(&build.token)
        } else {
            state.trash_jobs.get(&build.token).cloned()
        };
        let unprotected = build.done && state.unprotected_trash_jobs.remove(&build.token);
        let mut newly_committed = Vec::new();
        if reference.is_some() {
            let published = state.trash_published.entry(build.token).or_default();
            newly_committed.extend(
                build
                    .committed
                    .iter()
                    .filter(|committed| published.insert(committed.source.clone()))
                    .cloned(),
            );
        }
        if build.done {
            state.trash_published.remove(&build.token);
        }
        let Some(reference) = reference else {
            return Ok(unprotected.then(|| {
                format!(
                    "{}; {UNPROTECTED_WARNING}",
                    build.status.clone().unwrap_or_default()
                )
            }));
        };
        for committed in newly_committed {
            let source = NativePath::new(committed.source)?;
            let item = if reference.operation == OperationKind::PermanentDelete {
                VerifiedItem::PermanentDelete {
                    source,
                    subtree: committed.subtree,
                }
            } else {
                VerifiedItem::Trash {
                    source,
                    actual_destination: committed.destination.map(NativePath::new).transpose()?,
                    subtree: committed.subtree,
                }
            };
            self.verified(&reference, item);
        }
        if !build.done {
            return Ok(None);
        }
        if !build.uncertain_roots.is_empty() {
            self.uncertain(&reference, &build.uncertain_roots)?;
        }
        let status = completion_status(
            build.committed.len(),
            reference.target_count,
            !build.uncertain_roots.is_empty(),
            build.stopped_early,
        );
        let reason = (status != TerminalStatus::Committed)
            .then(|| build.status.clone())
            .flatten();
        self.terminal(&reference, status, reason);
        Ok((!reference.publish_paths
            || self.coordination.as_ref().is_some_and(|state| !state.ready))
        .then(|| {
            self.status_after_unprotected_operation(
                build.status.clone().unwrap_or_default(),
                Some(&reference),
            )
        }))
    }

    fn uncertain(&mut self, reference: &OperationRef, roots: &[PathBuf]) -> anyhow::Result<()> {
        if !reference.publish_paths {
            return Ok(());
        }
        let roots = roots
            .iter()
            .cloned()
            .map(NativePath::new)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if let Some(state) = self.coordination.as_mut()
            && !state
                .pending_reconciliation
                .iter()
                .any(|(id, _)| id == &reference.operation_id)
        {
            state
                .pending_reconciliation
                .push_back((reference.operation_id.clone(), roots));
        }
        Ok(())
    }

    pub(crate) fn coordinated_paste_result(&mut self, build: &PasteBuild) -> Option<String> {
        if !build.done {
            return None;
        }
        let (reference, unprotected) = self
            .coordination
            .as_mut()
            .map(|state| {
                (
                    state.paste_jobs.remove(&build.token),
                    state.unprotected_paste_jobs.remove(&build.token),
                )
            })
            .unwrap_or_default();
        let Some(reference) = reference else {
            return unprotected.then(|| {
                format!(
                    "{}; {UNPROTECTED_WARNING}",
                    build.status.clone().unwrap_or_default()
                )
            });
        };
        for committed in &build.committed {
            self.verified(
                &reference,
                VerifiedItem::Move {
                    source: NativePath::new(committed.source.clone()).expect("preflight source"),
                    actual_destination: NativePath::new(committed.destination.clone())
                        .expect("preflight destination"),
                    subtree: committed.subtree,
                },
            );
        }
        if !build.uncertain_roots.is_empty() {
            self.uncertain(&reference, &build.uncertain_roots)
                .expect("preflight roots");
        }
        self.terminal(
            &reference,
            completion_status(
                build.committed.len(),
                reference.target_count,
                !build.uncertain_roots.is_empty(),
                build.stopped_early,
            ),
            build.status.clone(),
        );
        (!reference.publish_paths || self.coordination.as_ref().is_some_and(|state| !state.ready))
            .then(|| {
                self.status_after_unprotected_operation(
                    build.status.clone().unwrap_or_default(),
                    Some(&reference),
                )
            })
    }

    fn terminal(
        &mut self,
        reference: &OperationRef,
        status: TerminalStatus,
        reason: Option<String>,
    ) {
        if let Some(state) = self.coordination.as_mut() {
            state.pending_terminals.push_back(terminal_outcome(
                state.origin_id.clone(),
                reference,
                status,
                reason,
            ));
        }
    }

    fn verified(&mut self, reference: &OperationRef, item: VerifiedItem) {
        if !reference.publish_paths {
            return;
        }
        if let Some(state) = self.coordination.as_mut() {
            state.sequence += 1;
            let event_id = EventId::new(format!("{}-{}", state.origin_id.0, state.sequence));
            if !state.client.send(WireMessage::VerifiedEvent(VerifiedEvent {
                origin_id: state.origin_id.clone(),
                operation_id: reference.operation_id.clone(),
                event_id,
                sequence: state.sequence,
                item,
            })) && !state
                .pending_reconciliation
                .iter()
                .any(|(id, _)| id == &reference.operation_id)
            {
                state
                    .pending_reconciliation
                    .push_back((reference.operation_id.clone(), Vec::new()));
            }
        }
    }

    fn flush_coordination_outcomes(&mut self) {
        let Some(state) = self.coordination.as_mut().filter(|state| state.ready) else {
            return;
        };
        while let Some((operation_id, roots)) = state.pending_reconciliation.front() {
            if !state
                .client
                .send(WireMessage::Reconciliation(Reconciliation {
                    reason: ReconciliationReason::UncertainOutcome {
                        origin_id: state.origin_id.clone(),
                        operation_id: operation_id.clone(),
                    },
                    roots: roots.clone(),
                }))
            {
                return;
            }
            state.pending_reconciliation.pop_front();
        }
        while let Some(outcome) = state.pending_terminals.front() {
            if !state
                .client
                .send(WireMessage::TerminalOutcome(outcome.clone()))
            {
                return;
            }
            state.pending_terminals.pop_front();
        }
    }

    fn apply_coordination_event(&mut self, event: VerifiedEvent) -> bool {
        let (duplicate, reconcile) = {
            let Some(state) = self.coordination.as_mut() else {
                return false;
            };
            if event.origin_id == state.origin_id {
                return false;
            }
            // ponytail: retain at most 1024 origins; rescan on eviction instead of durable replay.
            let overflow = state.seen.len() >= 1024 && !state.seen.contains_key(&event.origin_id);
            if overflow {
                state.seen.clear();
            }
            let previous = state.seen.get(&event.origin_id);
            let duplicate = previous
                .is_some_and(|(sequence, id)| *sequence == event.sequence && *id == event.event_id);
            let invalid = previous.is_some_and(|(sequence, id)| {
                !duplicate
                    && (event.sequence != sequence.saturating_add(1) || *id == event.event_id)
            });
            if !duplicate {
                state.seen.insert(
                    event.origin_id.clone(),
                    (event.sequence, event.event_id.clone()),
                );
            }
            (duplicate, overflow || invalid)
        };
        if duplicate {
            return false;
        }
        if reconcile {
            return self.begin_coordination_reconciliation(&[]);
        }
        let (source, destination, subtree, follow_destination) = match &event.item {
            VerifiedItem::Rename {
                source,
                actual_destination,
                subtree,
            }
            | VerifiedItem::Move {
                source,
                actual_destination,
                subtree,
            } => (
                source.as_path(),
                Some(actual_destination.as_path()),
                *subtree,
                true,
            ),
            VerifiedItem::Trash {
                source,
                actual_destination,
                subtree,
            } => (
                source.as_path(),
                actual_destination.as_ref().map(NativePath::as_path),
                *subtree,
                false,
            ),
            VerifiedItem::PermanentDelete { source, subtree } => {
                (source.as_path(), None, *subtree, false)
            }
        };
        let navigation_destination = if follow_destination {
            destination
        } else {
            None
        };
        let cwd = self.file_browser.cwd.clone();
        let reselect_path = self
            .file_browser
            .selected_entry()
            .map(|entry| entry.path.as_path())
            .filter(|path| *path == source || subtree && path.starts_with(source))
            .and_then(|path| {
                navigation_destination.map(|destination| {
                    destination.join(
                        path.strip_prefix(source)
                            .expect("matching event paths have the source prefix"),
                    )
                })
            });
        self.tabs
            .apply_coordination_change(source, navigation_destination, subtree);
        self.file_browser
            .apply_coordination_change(source, navigation_destination, subtree);
        if subtree && cwd.starts_with(source) {
            let target = navigation_destination
                .and_then(|path| {
                    cwd.strip_prefix(source)
                        .ok()
                        .map(|relative| path.join(relative))
                })
                .filter(|path| path.is_dir())
                .or_else(|| {
                    source
                        .ancestors()
                        .skip(1)
                        .find(|path| path.is_dir())
                        .map(Path::to_path_buf)
                });
            if let Some(target) = target {
                if navigation_destination.is_none() {
                    self.status = format!("Directory removed; moved to {}", target.display());
                }
                self.queue_coordination_navigation(target, reselect_path);
            }
        } else if source.parent() == Some(cwd.as_path())
            || destination.and_then(Path::parent) == Some(cwd.as_path())
        {
            let reloaded = self.queue_directory_reload(true).is_ok();
            if reloaded
                && let Some(path) = reselect_path
                && let Some(load) = self.file_browser.directory_runtime.pending_load.as_mut()
            {
                load.reselect_path = Some(path);
            }
        }
        false
    }

    fn begin_coordination_reconciliation(&mut self, roots: &[NativePath]) -> bool {
        self.reconcile_coordination(roots);
        let token = self
            .file_browser
            .directory_runtime
            .pending_load
            .as_ref()
            .map(|load| load.token);
        if let Some(state) = self.coordination.as_mut() {
            state.event_reconciliation_token = token;
        }
        token.is_some()
    }

    fn reconcile_coordination(&mut self, roots: &[NativePath]) {
        self.tabs.invalidate_coordination(
            &roots
                .iter()
                .map(|root| root.as_path().to_path_buf())
                .collect::<Vec<_>>(),
        );
        let cwd = &self.file_browser.cwd;
        if roots.is_empty()
            || roots.iter().any(|root| {
                let path = root.as_path();
                cwd.starts_with(path)
                    || path.starts_with(cwd)
                    || path.parent() == Some(cwd.as_path())
            })
        {
            if cwd.is_dir() {
                let _ = self.queue_directory_reload(true);
            } else if let Some(target) = cwd.ancestors().find(|path| path.is_dir()) {
                let target = target.to_path_buf();
                self.status = format!("Directory removed; moved to {}", target.display());
                self.queue_coordination_navigation(target, None);
            }
        }
    }

    fn queue_coordination_navigation(&mut self, target: PathBuf, reselect_path: Option<PathBuf>) {
        let cwd = self.file_browser.cwd.clone();
        let _ = self.queue_directory_load(PendingDirectoryLoad {
            token: 0,
            target_cwd: target,
            previous_cwd: cwd,
            previous_selected_path: None,
            previous_selection_name: None,
            reselect_path,
            history_mode: DirectoryHistoryMode::None,
            refresh_search: true,
            completion: DirectoryLoadCompletion::Keep,
        });
    }
}

fn completion_status(
    committed: usize,
    total: usize,
    uncertain: bool,
    stopped_early: bool,
) -> TerminalStatus {
    if uncertain {
        TerminalStatus::Uncertain
    } else if committed == 0 && stopped_early {
        TerminalStatus::Aborted
    } else if committed == total {
        TerminalStatus::Committed
    } else if committed > 0 {
        TerminalStatus::Partial
    } else {
        TerminalStatus::Failed
    }
}

#[cfg(unix)]
fn invoking_user_protection_unavailable(verdict: &PreflightVerdict) -> bool {
    crate::coordination::elevated::protection_unavailable(verdict)
}

#[cfg(not(unix))]
fn invoking_user_protection_unavailable(_: &PreflightVerdict) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    fn prepared_rename(label: &str) -> (PathBuf, App, RenamePlan) {
        let root = std::env::temp_dir().join(format!(
            "elio-coordination-{label}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("old");
        fs::write(&source, b"content").unwrap();
        let mut app = App::new_at(root.clone()).unwrap();
        app.file_operations
            .open_rename_prompt("old".to_string(), false);
        app.file_operations.rename_overlay_mut().unwrap().input = "new".to_string();
        let plan = app
            .file_operations
            .prepare_rename_plan(&root, Some(source))
            .unwrap();
        (root, app, plan)
    }

    fn pending(plan: RenamePlan) -> Pending {
        Pending {
            reference: OperationRef {
                operation_id: OperationId::new("operation"),
                request_id: RequestId::new("request"),
                operation: OperationKind::Rename,
                target_count: 1,
                publish_paths: true,
            },
            mutation: PendingMutation::Rename {
                plan,
                duplicate: true,
            },
            expires: Instant::now(),
        }
    }
    fn reference(operation: OperationKind, publish_paths: bool) -> OperationRef {
        OperationRef {
            operation_id: OperationId::new("operation"),
            request_id: RequestId::new("request"),
            operation,
            target_count: 1,
            publish_paths,
        }
    }

    #[test]
    fn completion_distinguishes_abort_partial_and_uncertain() {
        assert_eq!(
            completion_status(0, 2, false, true),
            TerminalStatus::Aborted
        );
        assert_eq!(
            completion_status(1, 2, false, false),
            TerminalStatus::Partial
        );
        assert_eq!(
            completion_status(1, 2, false, true),
            TerminalStatus::Partial
        );
        assert_eq!(
            completion_status(1, 2, true, false),
            TerminalStatus::Uncertain
        );
        assert_eq!(
            completion_status(0, 2, true, true),
            TerminalStatus::Uncertain
        );
    }
    #[test]
    fn single_rename_recheck_rejection_is_aborted() {
        let (root, mut app, plan) = prepared_rename("single-recheck");
        app.enable_coordination(Some("editor-instance".into()));
        assert_eq!(
            app.coordination.as_ref().unwrap().origin_id,
            OriginId::new("editor-instance")
        );
        app.file_operations.rename_overlay_mut().unwrap().input = "changed".into();
        let reference = reference(OperationKind::Rename, true);

        app.apply_coordinated_rename(plan, false, Some(&reference))
            .unwrap();

        assert_eq!(
            app.coordination
                .as_ref()
                .unwrap()
                .pending_terminals
                .back()
                .unwrap()
                .status,
            TerminalStatus::Aborted
        );
        assert!(root.join("old").exists());
        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bulk_rename_recheck_rejection_is_aborted() {
        let root = std::env::temp_dir().join(format!(
            "elio-coordination-bulk-recheck-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("old");
        fs::write(&source, b"content").unwrap();
        let mut app = App::new_at(root.clone()).unwrap();
        app.file_browser.selected_paths.insert(source.clone());
        app.open_bulk_rename_prompt();
        app.file_operations
            .bulk_rename_overlay_mut()
            .unwrap()
            .new_names[0] = "new".into();
        let plan = app.file_operations.prepare_bulk_rename_plan().unwrap();
        app.file_operations
            .bulk_rename_overlay_mut()
            .unwrap()
            .new_names[0] = "changed".into();
        app.enable_coordination(None);
        let reference = reference(OperationKind::Rename, true);

        app.apply_coordinated_bulk_rename(plan, false, Some(&reference))
            .unwrap();

        assert_eq!(
            app.coordination
                .as_ref()
                .unwrap()
                .pending_terminals
                .back()
                .unwrap()
                .status,
            TerminalStatus::Aborted
        );
        assert!(source.exists());
        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trash_commit_is_published_once_before_final_cleanup_status() {
        let (root, mut app, _) = prepared_rename("early-trash-event");
        app.enable_coordination(None);
        let token = 41;
        app.coordination
            .as_mut()
            .unwrap()
            .trash_jobs
            .insert(token, reference(OperationKind::PermanentDelete, true));
        let commit = crate::filesystem::TrashCommit {
            source: root.join("old"),
            destination: None,
            subtree: false,
        };

        app.coordinated_trash_result(&TrashBuild {
            token,
            completed: 1,
            done: false,
            stopped_early: false,
            status: None,
            committed: vec![commit.clone()],
            uncertain_roots: Vec::new(),
        })
        .unwrap();
        assert_eq!(app.coordination.as_ref().unwrap().sequence, 1);

        app.coordinated_trash_result(&TrashBuild {
            token,
            completed: 1,
            done: true,
            stopped_early: false,
            status: Some("Permanently deleted \"old\"; warning: cleanup failed".into()),
            committed: vec![commit],
            uncertain_roots: Vec::new(),
        })
        .unwrap();
        assert_eq!(app.coordination.as_ref().unwrap().sequence, 1);
        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn async_unprotected_results_keep_the_warning_after_reconnect() {
        let (root, mut app, _) = prepared_rename("async-warning");
        app.enable_coordination(None);
        let state = app.coordination.as_mut().unwrap();
        state.ready = true;
        state.unprotected_trash_jobs.insert(7);
        state
            .paste_jobs
            .insert(8, reference(OperationKind::Move, false));

        let trash_status = app
            .coordinated_trash_result(&TrashBuild {
                token: 7,
                completed: 1,
                done: true,
                stopped_early: false,
                status: Some("Permanently deleted \"old\"".into()),
                committed: Vec::new(),
                uncertain_roots: Vec::new(),
            })
            .unwrap()
            .unwrap();
        let paste_status = app
            .coordinated_paste_result(&PasteBuild {
                token: 8,
                completed: 1,
                done: true,
                stopped_early: false,
                status: Some("Moved 1 item".into()),
                destination_paths: Vec::new(),
                committed: Vec::new(),
                uncertain_roots: Vec::new(),
            })
            .unwrap();

        assert!(trash_status.contains(UNPROTECTED_WARNING));
        assert!(paste_status.contains(UNPROTECTED_WARNING));
        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn active_event_rebases_history_selection_and_reload_target() {
        let root = std::env::temp_dir().join(format!(
            "elio-coordination-active-event-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("old");
        let destination = root.join("new");
        fs::write(&source, b"content").unwrap();
        let mut app = App::new_at(root.clone()).unwrap();
        app.file_browser.selected = app
            .file_browser
            .entries
            .iter()
            .position(|entry| entry.path == source)
            .unwrap();
        app.file_browser.selected_paths.insert(source.clone());
        app.file_browser
            .directory_history
            .back
            .push(crate::file_browser::HistoryEntry {
                cwd: root.clone(),
                selected_path: Some(source.clone()),
            });
        fs::rename(&source, &destination).unwrap();
        app.enable_coordination(None);

        assert!(!app.apply_coordination_event(VerifiedEvent {
            origin_id: OriginId::new("remote"),
            operation_id: OperationId::new("rename"),
            event_id: EventId::new("event-1"),
            sequence: 1,
            item: VerifiedItem::Rename {
                source: NativePath::new(source).unwrap(),
                actual_destination: NativePath::new(destination.clone()).unwrap(),
                subtree: false,
            },
        }));

        assert!(app.file_browser.selected_paths.contains(&destination));
        assert_eq!(
            app.file_browser.directory_history.back[0].selected_path,
            Some(destination.clone())
        );
        assert_eq!(
            app.file_browser
                .directory_runtime
                .pending_load
                .as_ref()
                .and_then(|load| load.reselect_path.as_ref()),
            Some(&destination)
        );
        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sequence_gap_pauses_events_without_following_the_gap_event() {
        let root = std::env::temp_dir().join(format!(
            "elio-coordination-gap-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let mut app = App::new_at(root.clone()).unwrap();
        app.enable_coordination(None);
        let origin = OriginId::new("remote-gap");
        app.coordination
            .as_mut()
            .unwrap()
            .seen
            .insert(origin.clone(), (1, EventId::new("event-1")));

        assert!(app.apply_coordination_event(VerifiedEvent {
            origin_id: origin,
            operation_id: OperationId::new("rename"),
            event_id: EventId::new("event-3"),
            sequence: 3,
            item: VerifiedItem::Rename {
                source: NativePath::new(root.clone()).unwrap(),
                actual_destination: NativePath::new(root.join("fake-destination")).unwrap(),
                subtree: true,
            },
        }));

        assert_eq!(app.file_browser.cwd, root);
        app.coordination
            .as_mut()
            .unwrap()
            .buffered_events
            .push_back(VerifiedEvent {
                origin_id: OriginId::new("remote-gap"),
                operation_id: OperationId::new("rename"),
                event_id: EventId::new("event-4"),
                sequence: 4,
                item: VerifiedItem::Rename {
                    source: NativePath::new(root.clone()).unwrap(),
                    actual_destination: NativePath::new(root.join("later-fake")).unwrap(),
                    subtree: true,
                },
            });
        app.process_coordination_notifications();
        assert_eq!(app.coordination.as_ref().unwrap().buffered_events.len(), 1);

        assert!(
            app.coordination
                .as_ref()
                .unwrap()
                .event_reconciliation_token
                .is_some()
        );
        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn private_terminal_reason_never_reaches_broker_wire() {
        let private_path = "/root/private-elio-secret";
        let mut reference = OperationRef {
            operation_id: OperationId::new("private-operation"),
            request_id: RequestId::new("private-request"),
            operation: OperationKind::Rename,
            target_count: 1,
            publish_paths: false,
        };
        let outcome = terminal_outcome(
            OriginId::new("root-origin"),
            &reference,
            TerminalStatus::Failed,
            Some(format!("rename failed for {private_path}")),
        );
        let mut broker_wire = Vec::new();
        crate::coordination::protocol::write_json_line(
            &mut broker_wire,
            &WireMessage::TerminalOutcome(outcome),
        )
        .unwrap();
        assert!(
            !String::from_utf8(broker_wire)
                .unwrap()
                .contains(private_path)
        );

        reference.publish_paths = true;
        let normal = terminal_outcome(
            OriginId::new("normal-origin"),
            &reference,
            TerminalStatus::Failed,
            Some(private_path.to_string()),
        );
        assert_eq!(normal.reason.as_deref(), Some(private_path));
    }

    #[cfg(unix)]
    #[test]
    fn private_invoking_user_path_proceeds_unprotected_without_path_publication() {
        let (root, mut app, plan) = prepared_rename("private-path");
        app.finish_preflight(
            pending(plan),
            PreflightVerdict::UnableToCheck {
                connection_id: ConnectionId::new("elevated-relay"),
                path: NativePath::new(root.join("root-only")).unwrap(),
                reason: "invoking user cannot inspect an operation path".into(),
            },
        );

        assert!(!root.join("old").exists());
        assert!(root.join("new").exists());
        assert!(app.status.contains(UNPROTECTED_WARNING));

        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ordinary_unable_to_check_still_aborts() {
        let (root, mut app, plan) = prepared_rename("peer-unable");
        app.finish_preflight(
            pending(plan),
            PreflightVerdict::UnableToCheck {
                connection_id: ConnectionId::new("peer"),
                path: NativePath::new(root.join("old")).unwrap(),
                reason: "cannot inspect".into(),
            },
        );

        assert!(root.join("old").exists());
        assert!(!root.join("new").exists());
        assert!(!app.status.contains(UNPROTECTED_WARNING));

        drop(app);
        fs::remove_dir_all(root).unwrap();
    }
}
