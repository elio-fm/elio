use super::NamePattern;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default)]
pub(crate) struct SelectedPaths {
    inner: HashSet<PathBuf>,
    order: Vec<PathBuf>,
    ancestor_counts: HashMap<PathBuf, usize>,
}

/// The outcome of selecting by pattern.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PatternSelection {
    /// How many shown entries matched the pattern.
    pub(crate) matched: usize,
    /// Whether some of them were skipped because of a nesting conflict.
    pub(crate) blocked: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectionChange {
    Inserted,
    Removed,
    NestingConflict,
}

impl SelectedPaths {
    pub(crate) fn len(&self) -> usize {
        self.inner.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.inner.contains(path)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &PathBuf> {
        self.inner.iter()
    }

    pub(crate) fn ordered(&self) -> impl Iterator<Item = &PathBuf> {
        self.order.iter()
    }

    pub(crate) fn clear(&mut self) {
        self.inner.clear();
        self.order.clear();
        self.ancestor_counts.clear();
    }

    pub(crate) fn insert(&mut self, path: PathBuf) -> bool {
        if self.has_nesting_conflict(&path) {
            return false;
        }
        if !self.inner.insert(path.clone()) {
            return false;
        }
        self.order.push(path.clone());
        self.add_ancestors(&path);
        true
    }

    pub(crate) fn remove(&mut self, path: &Path) -> bool {
        if !self.inner.remove(path) {
            return false;
        }
        self.order.retain(|selected| selected != path);
        self.remove_ancestors(path);
        true
    }

    pub(crate) fn has_nesting_conflict(&self, path: &Path) -> bool {
        self.ancestor_counts.contains_key(path)
            || path
                .ancestors()
                .skip(1)
                .any(|ancestor| self.inner.contains(ancestor))
    }

    fn add_ancestors(&mut self, path: &Path) {
        for ancestor in path.ancestors().skip(1) {
            *self
                .ancestor_counts
                .entry(ancestor.to_path_buf())
                .or_default() += 1;
        }
    }

    fn remove_ancestors(&mut self, path: &Path) {
        for ancestor in path.ancestors().skip(1) {
            let Some(count) = self.ancestor_counts.get_mut(ancestor) else {
                continue;
            };
            *count -= 1;
            if *count == 0 {
                self.ancestor_counts.remove(ancestor);
            }
        }
    }
}

impl super::FileBrowserState {
    pub(crate) fn is_selected(&self, path: &Path) -> bool {
        self.selected_paths.contains(path)
    }

    pub(crate) fn selection_count(&self) -> usize {
        self.selected_paths.len()
    }

    pub(crate) fn selected_paths_sorted(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self.selected_paths.iter().cloned().collect();
        paths.sort();
        paths
    }

    /// Orders a captured path list by the browser's current display order.
    /// Paths outside the loaded directory keep their caller-provided order.
    pub(crate) fn paths_in_browser_order(&self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut remaining: HashSet<PathBuf> = paths.iter().cloned().collect();
        let mut ordered = Vec::with_capacity(paths.len());

        // Visible entries come first; filtered entries follow in active sort order.
        for entry in self.entries.iter().chain(&self.unfiltered_entries) {
            if remaining.remove(&entry.path) {
                ordered.push(entry.path.clone());
            }
        }

        // Explicit targets can come from outside this directory (for
        // example, another view). Preserve their original order.
        for path in paths {
            if remaining.remove(&path) {
                ordered.push(path);
            }
        }

        ordered
    }

    pub(crate) fn selected_or_focused_paths_sorted(&self) -> Vec<PathBuf> {
        if !self.selected_paths.is_empty() {
            return self.selected_paths_sorted();
        }
        self.selected_entry()
            .map(|entry| vec![entry.path.clone()])
            .unwrap_or_default()
    }

    pub(crate) fn selected_paths_in_selection_order(&self) -> Vec<PathBuf> {
        self.selected_paths.ordered().cloned().collect()
    }

    pub(crate) fn toggle_selected_path(&mut self, path: PathBuf) -> SelectionChange {
        if self.selected_paths.remove(&path) {
            return SelectionChange::Removed;
        }
        if self.selected_paths.has_nesting_conflict(&path) {
            return SelectionChange::NestingConflict;
        }
        self.selected_paths.insert(path);
        SelectionChange::Inserted
    }

    pub(crate) fn select_all_visible(&mut self) -> bool {
        let mut blocked = false;
        for path in self.entries.iter().map(|entry| entry.path.clone()) {
            if self.selected_paths.has_nesting_conflict(&path) {
                blocked = true;
                continue;
            }
            self.selected_paths.insert(path);
        }
        blocked
    }

    /// The shown entries whose names match `pattern`, in display order.
    pub(crate) fn matching_entries<'a>(
        &'a self,
        pattern: &NamePattern,
    ) -> impl Iterator<Item = &'a crate::filesystem::Entry> {
        self.entries
            .iter()
            .filter(|entry| pattern.matches_key(&entry.name_key))
    }

    /// Selects the shown entries matching `pattern`. With `replace`, they take
    /// the place of the current selection, otherwise they are added to it.
    /// Without a match the selection is kept either way. Like select all, an
    /// entry nested in or around an already selected item is skipped.
    pub(crate) fn select_matching(
        &mut self,
        pattern: &NamePattern,
        replace: bool,
    ) -> PatternSelection {
        let matching: Vec<PathBuf> = self
            .matching_entries(pattern)
            .map(|entry| entry.path.clone())
            .collect();
        if replace && !matching.is_empty() {
            self.selected_paths.clear();
        }
        let mut result = PatternSelection {
            matched: matching.len(),
            blocked: false,
        };
        for path in matching {
            if self.selected_paths.has_nesting_conflict(&path) {
                result.blocked = true;
                continue;
            }
            self.selected_paths.insert(path);
        }
        result
    }

    pub(crate) fn clear_selection(&mut self) -> bool {
        if self.selected_paths.is_empty() {
            return false;
        }
        self.selected_paths.clear();
        true
    }
}
