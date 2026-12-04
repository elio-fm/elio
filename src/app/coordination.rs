use super::App;
use crate::{
    background_jobs::job_results::PasteBuild,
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
    file_operations::{ClipOp, PasteRequest, RenameOp, RenamePlan},
};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const UNPROTECTED_WARNING: &str = "Coordination unavailable; other applications were not checked";

#[derive(Clone)]
struct OperationRef {
    operation_id: OperationId,
    request_id: RequestId,
    target_count: usize,
}

enum PendingMutation {
    Rename { plan: RenamePlan, duplicate: bool },
    BulkRename { plan: Vec<RenameOp>, editor: bool },
    Paste(PasteRequest),
}

struct Pending {
    reference: OperationRef,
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
    pending_reconciliation: VecDeque<(OperationId, Vec<NativePath>)>,
    paste_jobs: HashMap<u64, OperationRef>,
    pending_terminals: VecDeque<TerminalOutcome>,
}

impl App {
    pub(crate) fn enable_coordination(&mut self) {
        let origin_id = OriginId::new(format!(
            "elio-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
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
            pending_reconciliation: VecDeque::new(),
            paste_jobs: HashMap::new(),
            pending_terminals: VecDeque::new(),
        });
    }

    pub(crate) fn coordination_pending(&self) -> bool {
        self.coordination
            .as_ref()
            .is_some_and(|state| state.pending.is_some())
    }

    pub(crate) fn begin_coordinated_rename(
        &mut self,
        plan: RenamePlan,
        duplicate: bool,
    ) -> anyhow::Result<()> {
        let targets = vec![ProposalTarget {
            source: NativePath::new(plan.source.clone())?,
            proposed_destination: Some(NativePath::new(plan.destination.clone())?),
            subtree: plan.affects_subtree,
        }];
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
                Ok(ProposalTarget {
                    source: NativePath::new(op.old_path.clone())?,
                    proposed_destination: Some(NativePath::new(op.new_path.clone())?),
                    subtree: op.affects_subtree,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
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
            let (Ok(source_path), Ok(destination_path)) = (
                NativePath::new(source.clone()),
                NativePath::new(destination.clone()),
            ) else {
                self.file_operations.abort_paste_preflight(&request);
                self.status = "Move cancelled: coordination requires absolute native paths".into();
                return Ok(());
            };
            targets.push(ProposalTarget {
                source: source_path,
                proposed_destination: Some(destination_path),
                subtree,
            });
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

    fn begin_coordinated(
        &mut self,
        operation: OperationKind,
        targets: Vec<ProposalTarget>,
        mutation: PendingMutation,
    ) -> anyhow::Result<()> {
        let Some(state) = self.coordination.as_mut() else {
            return self.execute_coordinated(mutation, None);
        };
        if state.pending.is_some() {
            if let PendingMutation::Paste(request) = &mutation {
                self.file_operations.abort_paste_preflight(request);
            }
            self.status = "Waiting for another application's safety check".into();
            return Ok(());
        }
        if !state.ready {
            self.execute_coordinated(mutation, None)?;
            self.status = UNPROTECTED_WARNING.into();
            return Ok(());
        }
        state.next_id += 1;
        let id = format!("{}-{}", state.origin_id.0, state.next_id);
        let reference = OperationRef {
            operation_id: OperationId::new(id.clone()),
            request_id: RequestId::new(id),
            target_count: targets.len(),
        };
        let timeout = crate::config::preflight_timeout();
        let proposal = Proposal {
            origin_id: state.origin_id.clone(),
            operation_id: reference.operation_id.clone(),
            request_id: reference.request_id.clone(),
            deadline_ms: timeout.as_millis() as u64,
            operation,
            targets,
        };
        if !state.client.send(WireMessage::Proposal(proposal)) {
            state.ready = false;
            if let PendingMutation::Paste(request) = &mutation {
                self.file_operations.abort_paste_preflight(request);
            }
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
        let mut changed = false;
        while let Some(notice) = self
            .coordination
            .as_ref()
            .and_then(|state| state.client.try_recv())
        {
            match notice {
                Notice::Ready(ready) => {
                    if let Some(state) = self.coordination.as_mut() {
                        state.ready = true;
                    }
                    if ready.reconciliation_required {
                        self.reconcile_coordination(&[]);
                    }
                    changed = true;
                }
                Notice::PreflightResult(result) => {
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
                        match result.verdict {
                            PreflightVerdict::Safe | PreflightVerdict::NoParticipants => {
                                if let Err(error) = self
                                    .execute_coordinated(pending.mutation, Some(&pending.reference))
                                {
                                    self.status = format!("Rename failed: {error}");
                                }
                            }
                            verdict => self.abort_coordinated(pending, verdict),
                        }
                    }
                    changed = true;
                }
                Notice::VerifiedEvent(event) => {
                    self.apply_coordination_event(event);
                    changed = true;
                }
                Notice::Reconciliation(reconciliation) => {
                    self.reconcile_coordination(&reconciliation.roots);
                    changed = true;
                }
                Notice::Disconnected(_) => {
                    if let Some(state) = self.coordination.as_mut() {
                        state.ready = false;
                        state.pending_terminals.clear();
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
                    self.reconcile_coordination(&[]);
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
        self.flush_coordination_outcomes();
        changed
    }
    fn abort_coordinated(&mut self, pending: Pending, verdict: PreflightVerdict) {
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
        self.status = if matches!(pending.mutation, PendingMutation::Paste(_)) {
            format!("Move cancelled: {visible}")
        } else {
            format!("Rename cancelled: {reason}")
        };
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
                if self.job_scheduler.submit_paste(request.clone()) {
                    if let Some(reference) = reference {
                        self.coordination
                            .as_mut()
                            .expect("preflight state exists")
                            .paste_jobs
                            .insert(request.token, reference.clone());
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
        }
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
        let Some(completion) = self.file_operations.apply_rename_plan(&plan) else {
            let reason = self.file_operations.rename_error().map(str::to_owned);
            if let Some(reference) = reference {
                self.terminal(reference, TerminalStatus::Failed, reason.clone());
            }
            self.status = reason.unwrap_or_else(|| "Rename changed; review and retry".into());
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
        let status = if self.coordination.as_ref().is_some_and(|state| !state.ready) {
            format!("{}; {UNPROTECTED_WARNING}", completion.status)
        } else {
            completion.status
        };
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
                if self.coordination.as_ref().is_some_and(|state| !state.ready) {
                    completion.status = format!("{}; {UNPROTECTED_WARNING}", completion.status);
                }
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
                if editor {
                    if let Some(overlay) = self.file_operations.editor_rename_confirm_overlay_mut()
                    {
                        overlay.error = Some(failure.status.clone());
                    }
                } else if let Some(overlay) = self.file_operations.bulk_rename_overlay_mut() {
                    let cursor = overlay.cursor_line;
                    if let Some(line) = overlay.line_errors.get_mut(cursor) {
                        *line = Some(failure.status.clone());
                    }
                }
                self.status = failure.status;
                Ok(())
            }
        }
    }

    fn uncertain(&mut self, reference: &OperationRef, roots: &[PathBuf]) -> anyhow::Result<()> {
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

    pub(crate) fn coordinated_paste_result(&mut self, build: &PasteBuild) {
        if !build.done {
            return;
        }
        let reference = self
            .coordination
            .as_mut()
            .and_then(|state| state.paste_jobs.remove(&build.token));
        let Some(reference) = reference else {
            return;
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
    }

    fn terminal(
        &mut self,
        reference: &OperationRef,
        status: TerminalStatus,
        reason: Option<String>,
    ) {
        if let Some(state) = self.coordination.as_mut() {
            state.pending_terminals.push_back(TerminalOutcome {
                origin_id: state.origin_id.clone(),
                operation_id: reference.operation_id.clone(),
                request_id: reference.request_id.clone(),
                status,
                reason,
            });
        }
    }

    fn verified(&mut self, reference: &OperationRef, item: VerifiedItem) {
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

    fn apply_coordination_event(&mut self, event: VerifiedEvent) {
        let (duplicate, reconcile) = {
            let Some(state) = self.coordination.as_mut() else {
                return;
            };
            if event.origin_id == state.origin_id {
                return;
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
            return;
        }
        if reconcile {
            self.reconcile_coordination(&[]);
            return;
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
        self.tabs
            .apply_coordination_change(source, navigation_destination, subtree);
        let cwd = self.file_browser.cwd.clone();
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
                self.queue_coordination_navigation(target);
            }
        } else if source.parent() == Some(cwd.as_path())
            || destination.and_then(Path::parent) == Some(cwd.as_path())
        {
            let _ = self.queue_directory_reload(true);
        }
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
                self.queue_coordination_navigation(target);
            }
        }
    }

    fn queue_coordination_navigation(&mut self, target: PathBuf) {
        let cwd = self.file_browser.cwd.clone();
        let _ = self.queue_directory_load(PendingDirectoryLoad {
            token: 0,
            target_cwd: target,
            previous_cwd: cwd,
            previous_selected_path: None,
            previous_selection_name: None,
            reselect_path: None,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_and_uncertain_move_results_do_not_claim_full_commit() {
        assert_eq!(
            completion_status(1, 2, false, false),
            TerminalStatus::Partial
        );
        assert_eq!(
            completion_status(1, 2, true, false),
            TerminalStatus::Uncertain
        );
        assert_eq!(
            completion_status(0, 2, false, true),
            TerminalStatus::Aborted
        );
    }
}
