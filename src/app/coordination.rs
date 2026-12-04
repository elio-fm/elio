use super::App;
use crate::{
    coordination::{
        client::{Client, Notice},
        path::NativePath,
        protocol::{Capability, EventId, Hello, OriginId, VerifiedEvent, VerifiedItem},
    },
    file_browser::{DirectoryHistoryMode, DirectoryLoadCompletion, PendingDirectoryLoad},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct CoordinationState {
    client: Client,
    origin_id: OriginId,
    seen: HashMap<OriginId, (u64, EventId)>,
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
        });
    }

    pub(crate) fn process_coordination_notifications(&mut self) -> bool {
        let mut changed = false;
        while let Some(notice) = self
            .coordination
            .as_ref()
            .and_then(|state| state.client.try_recv())
        {
            match notice {
                Notice::Ready(ready) if ready.reconciliation_required => {
                    self.reconcile_coordination(&[]);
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
                    self.reconcile_coordination(&[]);
                    changed = true;
                }
                Notice::Error(error) => {
                    self.status = format!("Coordination: {}", error.message);
                    changed = true;
                }
                _ => {}
            }
        }
        changed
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
