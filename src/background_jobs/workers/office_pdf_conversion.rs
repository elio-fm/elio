//! One `soffice` at a time, always for the newest selection.

use super::*;
use crate::preview::documents::office_pdf;
use std::{
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

/// Wait this long after a request so fast scrolling does not start soffice
/// for every document it passes.
const SETTLE_DELAY: Duration = Duration::from_millis(150);

pub(in crate::background_jobs) struct OfficePdfPool {
    shared: Arc<OfficePdfShared>,
    worker: Option<thread::JoinHandle<()>>,
}

struct OfficePdfShared {
    state: Mutex<OfficePdfState>,
    available: Condvar,
}

#[derive(Default)]
struct OfficePdfState {
    pending: Option<OfficePdfRequest>,
    active: Option<OfficePdfRequest>,
    closed: bool,
}

impl OfficePdfPool {
    pub(in crate::background_jobs) fn new(result_tx: mpsc::Sender<JobResult>) -> Self {
        let shared = Arc::new(OfficePdfShared {
            state: Mutex::new(OfficePdfState::default()),
            available: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::spawn(move || {
            while let Some(request) = OfficePdfShared::pop(&worker_shared) {
                let result = office_pdf::convert_office_to_pdf(
                    &request.path,
                    request.size,
                    request.modified,
                );
                lock_unpoison(&worker_shared.state).active = None;
                if result_tx
                    .send(JobResult::OfficePdf(OfficePdfBuild {
                        path: request.path,
                        size: request.size,
                        modified: request.modified,
                        result,
                    }))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            shared,
            worker: Some(worker),
        }
    }

    /// Queues `request`, replacing any older request still waiting.
    pub(in crate::background_jobs) fn submit(&self, request: OfficePdfRequest) -> bool {
        let mut state = lock_unpoison(&self.shared.state);
        if state.closed {
            return false;
        }
        if state.active.as_ref() != Some(&request) {
            state.pending = Some(request);
            self.shared.available.notify_one();
        }
        true
    }

    pub(in crate::background_jobs) fn has_pending_work(&self) -> bool {
        let state = lock_unpoison(&self.shared.state);
        state.pending.is_some() || state.active.is_some()
    }
}

impl Drop for OfficePdfPool {
    fn drop(&mut self) {
        {
            let mut state = lock_unpoison(&self.shared.state);
            state.closed = true;
            state.pending = None;
        }
        self.shared.available.notify_all();
        // Not joined: a running conversion must not delay quitting.
        drop(self.worker.take());
    }
}

impl OfficePdfShared {
    fn pop(shared: &Arc<Self>) -> Option<OfficePdfRequest> {
        let mut state = lock_unpoison(&shared.state);
        loop {
            if state.closed {
                return None;
            }
            if state.pending.is_some() {
                let deadline = Instant::now() + SETTLE_DELAY;
                while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                    state = shared
                        .available
                        .wait_timeout(state, remaining)
                        .map(|(guard, _)| guard)
                        .unwrap_or_else(|poison| poison.into_inner().0);
                    if state.closed {
                        return None;
                    }
                }
                let request = state.pending.take()?;
                state.active = Some(request.clone());
                return Some(request);
            }
            state = wait_unpoison(&shared.available, state);
        }
    }
}
