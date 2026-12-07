use super::FileBrowserState;
use std::path::{Path, PathBuf};

/// The number of simultaneously open browser tabs is deliberately bounded so
/// that every tab can keep its own directory view and watcher state.
pub(crate) const MAX_TABS: usize = 10;

/// Positional tab storage for the application-owned active browser.
///
/// `App` keeps the active `FileBrowserState` directly because the rest of the
/// application is intentionally written against the active browser. The
/// active slot is represented by `None`; switching tabs swaps that state with
/// the stored state. This keeps tab ordering independent from the active tab
/// and makes a close renumbering a simple vector removal.
pub(crate) struct BrowserTabs {
    tabs: Vec<Option<FileBrowserState>>,
    coordination_warnings: Vec<bool>,
    active: usize,
}

impl BrowserTabs {
    pub(crate) fn new() -> Self {
        Self {
            tabs: vec![None],
            coordination_warnings: vec![false],
            active: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.tabs.len()
    }

    pub(crate) fn active_index(&self) -> usize {
        self.active
    }

    pub(crate) fn is_active(&self, index: usize) -> bool {
        self.active == index
    }

    /// Returns the directory displayed by a tab, including the active tab
    /// whose browser state is owned by `App`.
    pub(crate) fn cwd_at<'a>(
        &'a self,
        active: &'a FileBrowserState,
        index: usize,
    ) -> Option<&'a Path> {
        if index == self.active {
            return Some(&active.cwd);
        }
        self.tabs
            .get(index)
            .and_then(Option::as_ref)
            .map(|browser| browser.cwd.as_path())
    }

    /// Returns whether a tab is at the Trash root rather than its physical
    /// storage directory.
    pub(crate) fn is_trash_at(&self, active: &FileBrowserState, index: usize) -> Option<bool> {
        if index == self.active {
            return Some(active.in_trash);
        }
        self.tabs
            .get(index)
            .and_then(Option::as_ref)
            .map(|browser| browser.in_trash)
    }

    pub(crate) fn can_open(&self) -> bool {
        self.len() < MAX_TABS
    }

    pub(crate) fn open_after_active(
        &mut self,
        active: &mut FileBrowserState,
        new: FileBrowserState,
    ) {
        debug_assert!(self.can_open());
        self.tabs[self.active] = Some(std::mem::replace(active, new));
        self.active += 1;
        self.tabs.insert(self.active, None);
        self.coordination_warnings.insert(self.active, false);
    }

    pub(crate) fn open_at_end(&mut self, active: &mut FileBrowserState, new: FileBrowserState) {
        debug_assert!(self.can_open());
        self.tabs[self.active] = Some(std::mem::replace(active, new));
        self.active = self.tabs.len();
        self.tabs.push(None);
        self.coordination_warnings.push(false);
    }

    pub(crate) fn activate(&mut self, active: &mut FileBrowserState, index: usize) -> bool {
        if index >= self.len() || index == self.active {
            return false;
        }
        let next = self.tabs[index]
            .take()
            .expect("inactive tab slots always contain browser state");
        self.tabs[self.active] = Some(std::mem::replace(active, next));
        self.active = index;
        true
    }

    pub(crate) fn take_active_coordination_warning(&mut self) -> bool {
        std::mem::take(&mut self.coordination_warnings[self.active])
    }

    /// Closes `index`, returning whether the active browser changed.
    pub(crate) fn close(&mut self, active: &mut FileBrowserState, index: usize) -> bool {
        if self.len() == 1 || index >= self.len() {
            return false;
        }

        if index != self.active {
            self.tabs.remove(index);
            self.coordination_warnings.remove(index);
            if index < self.active {
                self.active -= 1;
            }
            return false;
        }

        let replacement = if self.active > 0 { self.active - 1 } else { 1 };
        let next = self.tabs[replacement]
            .take()
            .expect("inactive replacement tab always contains browser state");
        self.tabs.remove(self.active);
        self.coordination_warnings.remove(self.active);
        self.active = if replacement < self.active {
            replacement
        } else {
            replacement - 1
        };
        *active = next;
        true
    }

    pub(crate) fn cycle(&mut self, active: &mut FileBrowserState, delta: isize) -> bool {
        let len = self.len();
        if len < 2 {
            return false;
        }
        let index = (self.active as isize + delta).rem_euclid(len as isize) as usize;
        self.activate(active, index)
    }
    pub(crate) fn apply_coordination_change(
        &mut self,
        source: &Path,
        destination: Option<&Path>,
        subtree: bool,
    ) {
        for (browser, warning) in self.tabs.iter_mut().zip(&mut self.coordination_warnings) {
            let Some(browser) = browser else {
                continue;
            };
            if destination.is_none()
                && subtree
                && path_matches(&browser.cwd, source, true)
                && let Some(parent) = source.parent().and_then(nearest_existing_directory)
            {
                browser.cwd = parent.to_path_buf();
                *warning = true;
            }
            browser.apply_coordination_change(source, destination, subtree);
        }
    }

    pub(crate) fn invalidate_coordination(&mut self, roots: &[PathBuf]) {
        if roots.is_empty() {
            for (browser, warning) in self.tabs.iter_mut().zip(&mut self.coordination_warnings) {
                let Some(browser) = browser else {
                    continue;
                };
                if !browser.cwd.is_dir()
                    && let Some(parent) = browser.cwd.parent().and_then(nearest_existing_directory)
                {
                    browser.cwd = parent.to_path_buf();
                    *warning = true;
                }
                discard_paths(browser, |path| !path.exists());
            }
            return;
        }

        for (browser, warning) in self.tabs.iter_mut().zip(&mut self.coordination_warnings) {
            let Some(browser) = browser else {
                continue;
            };
            if roots
                .iter()
                .any(|root| path_matches(&browser.cwd, root, true))
                && !browser.cwd.is_dir()
                && let Some(parent) = browser.cwd.parent().and_then(nearest_existing_directory)
            {
                browser.cwd = parent.to_path_buf();
                *warning = true;
            }
            discard_paths(browser, |path| {
                roots
                    .iter()
                    .any(|root| path_matches(path, root, true) && !path.exists())
            });
        }
    }
}

impl FileBrowserState {
    pub(crate) fn apply_coordination_change(
        &mut self,
        source: &Path,
        destination: Option<&Path>,
        subtree: bool,
    ) {
        if let Some(destination) = destination {
            rebase_paths(self, source, destination, subtree);
        } else {
            discard_paths(self, |path| path_matches(path, source, subtree));
        }
    }
}

fn nearest_existing_directory(path: &Path) -> Option<&Path> {
    path.ancestors().find(|ancestor| ancestor.is_dir())
}

fn path_matches(path: &Path, source: &Path, subtree: bool) -> bool {
    path == source || subtree && path.starts_with(source)
}

fn rebase_path(path: PathBuf, source: &Path, destination: &Path, subtree: bool) -> PathBuf {
    if !path_matches(&path, source, subtree) {
        return path;
    }
    destination.join(
        path.strip_prefix(source)
            .expect("matching paths have the source prefix"),
    )
}

fn rebase_optional_path(
    path: &mut Option<PathBuf>,
    source: &Path,
    destination: &Path,
    subtree: bool,
) {
    if let Some(current) = path.take() {
        *path = Some(rebase_path(current, source, destination, subtree));
    }
}

fn rebase_paths(browser: &mut FileBrowserState, source: &Path, destination: &Path, subtree: bool) {
    browser.cwd = rebase_path(
        std::mem::take(&mut browser.cwd),
        source,
        destination,
        subtree,
    );
    for entry in browser
        .directory_history
        .back
        .iter_mut()
        .chain(&mut browser.directory_history.forward)
    {
        entry.cwd = rebase_path(std::mem::take(&mut entry.cwd), source, destination, subtree);
        rebase_optional_path(&mut entry.selected_path, source, destination, subtree);
    }

    if browser.directory_view_memory.iter().any(|(cwd, view)| {
        path_matches(cwd, source, subtree)
            || view
                .selected_path
                .as_deref()
                .is_some_and(|path| path_matches(path, source, subtree))
    }) {
        browser.directory_view_memory = std::mem::take(&mut browser.directory_view_memory)
            .into_iter()
            .map(|(cwd, mut view)| {
                rebase_optional_path(&mut view.selected_path, source, destination, subtree);
                (rebase_path(cwd, source, destination, subtree), view)
            })
            .collect();
    }

    if browser
        .selected_paths
        .iter()
        .any(|path| path_matches(path, source, subtree))
    {
        browser
            .selected_paths
            .remap(|path| Some(rebase_path(path, source, destination, subtree)));
    }
}

fn discard_paths(browser: &mut FileBrowserState, mut should_discard: impl FnMut(&Path) -> bool) {
    for history in [
        &mut browser.directory_history.back,
        &mut browser.directory_history.forward,
    ] {
        history.retain_mut(|entry| {
            if should_discard(&entry.cwd) {
                return false;
            }
            if entry
                .selected_path
                .as_deref()
                .is_some_and(&mut should_discard)
            {
                entry.selected_path = None;
            }
            true
        });
    }
    browser.directory_view_memory.retain(|cwd, view| {
        if should_discard(cwd) {
            return false;
        }
        if view
            .selected_path
            .as_deref()
            .is_some_and(&mut should_discard)
        {
            view.selected_path = None;
        }
        true
    });
    if browser
        .selected_paths
        .iter()
        .any(|path| should_discard(path))
    {
        browser
            .selected_paths
            .remap(|path| (!should_discard(&path)).then_some(path));
    }
}
