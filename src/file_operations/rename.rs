use super::FileOperationsState;
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug)]
pub(crate) struct RenameOverlay {
    pub(crate) is_dir: bool,
    pub(crate) original_name: String,
    pub(crate) input: String,
    pub(crate) cursor_col: usize,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RenamePlan {
    pub(crate) source: PathBuf,
    pub(crate) destination: PathBuf,
    pub(crate) affects_subtree: bool,
    original_name: String,
    new_name: String,
}

pub(crate) struct RenameCompletion {
    pub(crate) new_path: PathBuf,
    pub(crate) status: String,
}

impl FileOperationsState {
    pub(crate) fn rename_overlay_mut(&mut self) -> Option<&mut RenameOverlay> {
        self.rename.as_mut()
    }

    pub(crate) fn dismiss_rename(&mut self) {
        self.rename = None;
    }

    pub(crate) fn open_duplicate_rename_prompt(&mut self, name: String, cursor_col: usize) {
        self.rename = Some(RenameOverlay {
            is_dir: false,
            original_name: name.clone(),
            input: name,
            cursor_col,
            error: None,
        });
    }

    pub(crate) fn open_rename_prompt(&mut self, name: String, is_dir: bool) {
        let cursor_col = cursor_before_extension(&name);
        self.create = None;
        self.trash = None;
        self.restore = None;
        self.rename = Some(RenameOverlay {
            is_dir,
            original_name: name.clone(),
            input: name,
            cursor_col,
            error: None,
        });
    }

    pub(crate) fn prepare_rename_names(&mut self) -> Option<(String, String)> {
        let rename = self.rename.as_ref()?;
        let original_name = rename.original_name.clone();
        let new_name = rename.input.trim().to_string();
        if new_name.is_empty() {
            if let Some(rename) = &mut self.rename {
                rename.error = Some("Name cannot be empty".to_string());
            }
            return None;
        }
        let mut components = Path::new(&new_name).components();
        if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
            if let Some(rename) = &mut self.rename {
                rename.error = Some("Name must be a single filename".to_string());
            }
            return None;
        }
        if new_name == original_name {
            self.rename = None;
            return None;
        }
        Some((original_name, new_name))
    }

    pub(crate) fn prepare_rename_plan(
        &mut self,
        cwd: &Path,
        old_path: Option<PathBuf>,
    ) -> Option<RenamePlan> {
        let (original_name, new_name) = self.prepare_rename_names()?;
        let Some(source) = old_path else {
            self.rename = None;
            return None;
        };
        let metadata = match fs::symlink_metadata(&source) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.set_rename_error(rename_error(&original_name, error));
                return None;
            }
        };
        let destination = cwd.join(&new_name);
        match fs::symlink_metadata(&destination) {
            Ok(_) => {
                self.set_rename_error(format!("\"{}\" already exists", new_name));
                return None;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                self.set_rename_error(format!("Could not rename: {error}"));
                return None;
            }
        }

        Some(RenamePlan {
            source,
            destination,
            affects_subtree: metadata.file_type().is_dir(),
            original_name,
            new_name,
        })
    }

    pub(crate) fn apply_rename_plan(&mut self, plan: &RenamePlan) -> Option<RenameCompletion> {
        if self.rename.as_ref().is_none_or(|overlay| {
            overlay.original_name != plan.original_name || overlay.input.trim() != plan.new_name
        }) {
            self.set_rename_error("Rename changed during safety check; review and retry".into());
            return None;
        }
        let metadata = match fs::symlink_metadata(&plan.source) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.set_rename_error(rename_error(&plan.original_name, error));
                return None;
            }
        };
        if metadata.file_type().is_dir() != plan.affects_subtree {
            self.set_rename_error(format!(
                "Could not rename \"{}\": source changed",
                plan.original_name
            ));
            return None;
        }
        match fs::symlink_metadata(&plan.destination) {
            Ok(_) => {
                self.set_rename_error(format!("\"{}\" already exists", plan.new_name));
                return None;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                self.set_rename_error(format!("Could not rename: {error}"));
                return None;
            }
        }
        if let Err(error) = fs::rename(&plan.source, &plan.destination) {
            self.set_rename_error(rename_error(&plan.original_name, error));
            return None;
        }

        self.rename = None;
        Some(RenameCompletion {
            new_path: plan.destination.clone(),
            status: format!("Renamed \"{}\" → \"{}\"", plan.original_name, plan.new_name),
        })
    }

    fn set_rename_error(&mut self, error: String) {
        if let Some(rename) = &mut self.rename {
            rename.error = Some(error);
        }
    }
}

fn rename_error(original_name: &str, error: std::io::Error) -> String {
    match error.kind() {
        ErrorKind::PermissionDenied => format!("Permission denied renaming \"{original_name}\""),
        _ => format!("Could not rename: {error}"),
    }
}

pub(super) fn cursor_before_extension(name: &str) -> usize {
    let total = name.chars().count();
    if let Some(dot_pos) = name.rfind('.') {
        let dot_char = name[..dot_pos].chars().count();
        if dot_char > 0 {
            return dot_char;
        }
    }
    total
}

impl FileOperationsState {
    pub fn rename_is_open(&self) -> bool {
        self.rename.is_some()
    }

    pub fn rename_input(&self) -> &str {
        self.rename.as_ref().map_or("", |r| &r.input)
    }

    pub fn rename_cursor_col(&self) -> usize {
        self.rename.as_ref().map_or(0, |r| r.cursor_col)
    }

    pub fn rename_original_name(&self) -> &str {
        self.rename.as_ref().map_or("", |r| &r.original_name)
    }

    pub fn rename_item_is_dir(&self) -> bool {
        self.rename.as_ref().is_some_and(|r| r.is_dir)
    }

    pub fn rename_error(&self) -> Option<&str> {
        self.rename.as_ref().and_then(|r| r.error.as_deref())
    }
}
