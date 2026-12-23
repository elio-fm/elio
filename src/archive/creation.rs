use super::extraction::ArchivePassword;
use crate::byte_progress::{ByteMeter, ProgressUpdate};
use anyhow::{Context, Result, anyhow, bail};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

#[cfg(test)]
use sevenz_rust2::Password as SevenZipPassword;
#[cfg(test)]
use std::fs::File;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CreateArchiveFormat {
    Zip,
    SevenZip,
    Tar,
    TarGzip,
    TarXz,
    TarBzip2,
}

impl CreateArchiveFormat {
    pub(crate) fn supports_encryption(self) -> bool {
        match self {
            Self::Zip | Self::SevenZip => true,
            Self::Tar | Self::TarGzip | Self::TarXz | Self::TarBzip2 => false,
        }
    }

    fn detect_from_name(name: &str) -> Option<Self> {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            Some(Self::TarGzip)
        } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
            Some(Self::TarXz)
        } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") || lower.ends_with(".tbz")
        {
            Some(Self::TarBzip2)
        } else if lower.ends_with(".tar") {
            Some(Self::Tar)
        } else if lower.ends_with(".zip") {
            Some(Self::Zip)
        } else if lower.ends_with(".7z") {
            Some(Self::SevenZip)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ArchiveEncryption {
    None,
    Password(ArchivePassword),
}

impl ArchiveEncryption {
    pub(crate) fn is_password_set(&self) -> bool {
        matches!(self, Self::Password(_))
    }

    pub(super) fn password(&self) -> Option<&ArchivePassword> {
        match self {
            Self::None => None,
            Self::Password(password) => Some(password),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CreateArchiveOptions {
    pub(crate) selection: ArchiveSelection,
    pub(crate) format: CreateArchiveFormat,
    pub(crate) encryption: ArchiveEncryption,
}

impl Default for CreateArchiveOptions {
    fn default() -> Self {
        Self {
            selection: ArchiveSelection::default(),
            format: CreateArchiveFormat::Zip,
            encryption: ArchiveEncryption::None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CreateArchivePlan {
    pub(crate) sources: Vec<PathBuf>,
    pub(crate) output_path: PathBuf,
    pub(crate) options: CreateArchiveOptions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CreateArchiveProgress {
    pub(crate) completed: usize,
    pub(crate) total: usize,
    /// Filled in by the byte meter.
    pub(crate) percent: Option<u8>,
}

impl ProgressUpdate for CreateArchiveProgress {
    fn with_percent(self, percent: Option<u8>) -> Self {
        Self { percent, ..self }
    }
}

pub(super) type CreateMeter<'a> = ByteMeter<'a, CreateArchiveProgress>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CreateArchiveSummary {
    pub(crate) output_path: PathBuf,
    pub(crate) completed: usize,
}

pub(crate) fn normalize_archive_output_name(input: &str) -> Result<(String, CreateArchiveFormat)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("Name cannot be empty");
    }
    let path = Path::new(trimmed);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        bail!("Use a filename, not a path");
    }

    if let Some(format) = CreateArchiveFormat::detect_from_name(trimmed) {
        Ok((trimmed.to_string(), format))
    } else if path.extension().is_none() {
        Ok((format!("{trimmed}.zip"), CreateArchiveFormat::Zip))
    } else {
        bail!("Supported: ZIP, 7Z, TAR, TAR.GZ, TAR.XZ, and TAR.BZ2");
    }
}

#[cfg(test)]
pub(crate) fn plan_create_zip_archive(
    cwd: &Path,
    sources: Vec<PathBuf>,
    output_name: &str,
) -> Result<CreateArchivePlan> {
    plan_create_archive(cwd, sources, output_name, CreateArchiveOptions::default())
}

pub(crate) fn plan_create_archive(
    cwd: &Path,
    mut sources: Vec<PathBuf>,
    output_name: &str,
    mut options: CreateArchiveOptions,
) -> Result<CreateArchivePlan> {
    sources.retain(|p| options.selection.includes(p));
    if sources.is_empty() {
        bail!("Select items to archive");
    }
    let (output_name, format) = normalize_archive_output_name(output_name)?;
    options.format = format;
    if options.encryption.is_password_set() && !options.format.supports_encryption() {
        bail!("Password not supported for this format");
    }
    let output_path = cwd.join(output_name);
    if fs::symlink_metadata(&output_path).is_ok() {
        let name = output_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("archive.zip");
        bail!("{name} already exists");
    }

    sources.sort_unstable_by(|a, b| archive_name(a).cmp(archive_name(b)));
    let mut previous_name = None;
    for source in &sources {
        let root_name = archive_name(source);
        if previous_name == Some(root_name) {
            bail!("Archive would contain duplicate {root_name}");
        }
        previous_name = Some(root_name);
        let metadata = match fs::symlink_metadata(source) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bail!("{root_name} no longer exists")
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Could not inspect {}", source.display()));
            }
        };
        if metadata.is_dir() && output_path.starts_with(source) {
            bail!("Output is inside selected folder");
        }
    }

    Ok(CreateArchivePlan {
        sources,
        output_path,
        options,
    })
}

pub(crate) fn create_archive<F, C>(
    plan: &CreateArchivePlan,
    mut progress: F,
    mut cancelled: C,
) -> Result<CreateArchiveSummary>
where
    F: FnMut(CreateArchiveProgress),
    C: Fn() -> bool,
{
    let initial = CreateArchiveProgress {
        completed: 0,
        total: 0,
        percent: None,
    };
    let meter = CreateMeter::new(initial, &mut progress, &mut cancelled);
    let result = create_with_meter(plan, &meter);
    if result.is_err() && meter.stopped() {
        bail!("Archive creation cancelled");
    }
    result
}

fn create_with_meter(
    plan: &CreateArchivePlan,
    meter: &CreateMeter<'_>,
) -> Result<CreateArchiveSummary> {
    let progress = |update| meter.report(update);
    let cancelled = || meter.is_cancelled();
    match plan.options.format {
        CreateArchiveFormat::Zip => super::zip::create(plan, meter, progress, cancelled),
        CreateArchiveFormat::SevenZip => super::seven_zip::create(plan, meter, progress, cancelled),
        CreateArchiveFormat::Tar => super::tar::create(
            plan,
            super::tar::Compression::None,
            meter,
            progress,
            cancelled,
        ),
        CreateArchiveFormat::TarGzip => super::tar::create(
            plan,
            super::tar::Compression::Gzip,
            meter,
            progress,
            cancelled,
        ),
        CreateArchiveFormat::TarXz => super::tar::create(
            plan,
            super::tar::Compression::Xz,
            meter,
            progress,
            cancelled,
        ),
        CreateArchiveFormat::TarBzip2 => super::tar::create(
            plan,
            super::tar::Compression::Bzip2,
            meter,
            progress,
            cancelled,
        ),
    }
}

pub(super) fn archived_symlink_target(
    archive_path: &Path,
    root_source: &Path,
    root_archive_path: &Path,
    target: &Path,
) -> PathBuf {
    if !target.is_absolute() {
        return target.to_path_buf();
    }
    let Ok(internal_target) = target.strip_prefix(root_source) else {
        return target.to_path_buf();
    };
    let archived_target = root_archive_path.join(internal_target);
    let archive_parent = archive_path.parent().unwrap_or_else(|| Path::new(""));
    relative_archive_path(archive_parent, &archived_target).unwrap_or_else(|| target.to_path_buf())
}

fn relative_archive_path(from_dir: &Path, to_path: &Path) -> Option<PathBuf> {
    let from = from_dir.components().collect::<Vec<_>>();
    let to = to_path.components().collect::<Vec<_>>();
    if from
        .iter()
        .any(|component| !matches!(component, Component::Normal(_)))
        || to
            .iter()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..from.len() {
        relative.push("..");
    }
    for component in &to[common..] {
        relative.push(component.as_os_str());
    }
    if relative.as_os_str().is_empty() {
        Some(PathBuf::from("."))
    } else {
        Some(relative)
    }
}

pub(super) fn archive_entry_name(path: &Path, is_dir: bool) -> Result<String> {
    let mut out = String::new();
    for component in path.components() {
        let Component::Normal(part) = component else {
            bail!("Archive entry contains unsafe path");
        };
        if !out.is_empty() {
            out.push('/');
        }
        let part = part
            .to_str()
            .ok_or_else(|| anyhow!("Archive entry name is not valid UTF-8"))?;
        if part.is_empty() || part == "." || part == ".." {
            bail!("Archive entry contains unsafe path");
        }
        out.push_str(part);
    }
    if out.is_empty() {
        bail!("Archive entry name cannot be empty");
    }
    if is_dir && !out.ends_with('/') {
        out.push('/');
    }
    Ok(out)
}

pub(super) fn archive_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("item")
}

// Each rule replaces the inherited selection for an entire subtree.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ArchiveSelection {
    cleared: bool,
    rules: BTreeMap<PathBuf, bool>,
}

impl ArchiveSelection {
    pub(crate) fn set_all(&mut self, selected: bool) {
        self.rules.clear();
        self.cleared = !selected;
    }

    fn selected(&self, path: &Path) -> bool {
        if self.rules.is_empty() {
            return !self.cleared;
        }
        path.ancestors()
            .find_map(|p| self.rules.get(p).copied())
            .unwrap_or(!self.cleared)
    }

    fn partial(&self, path: &Path) -> bool {
        use std::ops::Bound::{Excluded, Unbounded};
        // Path ordering compares components, so descendants immediately follow their parent.
        self.rules
            .range::<Path, _>((Excluded(path), Unbounded))
            .next()
            .is_some_and(|(candidate, _)| candidate.starts_with(path))
    }

    pub(crate) fn includes(&self, path: &Path) -> bool {
        self.selected(path) || self.partial(path)
    }

    pub(crate) fn toggle(&mut self, path: &Path) {
        let selected = !self.selected(path);
        self.rules.retain(|p, _| !p.starts_with(path));
        if self.selected(path) != selected {
            self.rules.insert(path.to_owned(), selected);
        }
    }

    pub(super) fn children(&self, path: &Path) -> Result<Vec<fs::DirEntry>> {
        let mut children = fs::read_dir(path)
            .with_context(|| format!("Could not read {}", path.display()))?
            .collect::<std::io::Result<Vec<_>>>()?;
        if self.cleared || !self.rules.is_empty() {
            children.retain(|entry| self.includes(&entry.path()));
        }
        children.sort_by_key(|entry| entry.file_name());
        Ok(children)
    }
}

/// Bytes read from an entry while archiving it: only files have content.
pub(super) fn content_bytes(metadata: &fs::Metadata) -> u64 {
    if metadata.is_file() {
        metadata.len()
    } else {
        0
    }
}

/// Counts the entries to archive and sums `entry_bytes` over them.
pub(super) fn count_archive_items(
    plan: &CreateArchivePlan,
    entry_bytes: fn(&fs::Metadata) -> u64,
) -> Result<(usize, u64)> {
    let mut total = 0usize;
    let mut bytes = 0u64;
    for source in &plan.sources {
        total += count_path_items(source, &plan.options.selection, entry_bytes, &mut bytes)?;
    }
    Ok((total.max(1), bytes))
}

fn count_path_items(
    path: &Path,
    selection: &ArchiveSelection,
    entry_bytes: fn(&fs::Metadata) -> u64,
    bytes: &mut u64,
) -> Result<usize> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("Could not inspect {}", path.display()))?;
    *bytes = bytes.saturating_add(entry_bytes(&metadata));
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        let mut total = 1usize;
        for child in
            fs::read_dir(path).with_context(|| format!("Could not read {}", path.display()))?
        {
            let child = child?.path();
            if selection.includes(&child) {
                total += count_path_items(&child, selection, entry_bytes, bytes)?;
            }
        }
        Ok(total)
    } else {
        Ok(1)
    }
}

pub(super) fn unique_staging_path(output_path: &Path) -> Result<PathBuf> {
    let parent = output_path
        .parent()
        .ok_or_else(|| anyhow!("Cannot determine archive parent directory"))?;
    let name = output_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("Archive name is not valid UTF-8"))?;
    let pid = std::process::id();
    for attempt in 0u32..1000 {
        let candidate = parent.join(format!(".{name}.elio-creating-{pid}-{attempt}"));
        if fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    bail!("Could not create unique archive staging file")
}

#[cfg(test)]
#[path = "tests/creation.rs"]
mod tests;
