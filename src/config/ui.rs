use crate::filesystem::SortMode;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DateFormat {
    #[default]
    Relative,
    Absolute,
}

/// A metadata field shown next to entries in list and grid views.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MetadataField {
    /// File size, or item count for folders.
    Size,
    /// Last modification time, formatted according to `date_format`.
    Modified,
    /// `ls -l`-style type and permission bits (Unix only).
    Permissions,
}

impl MetadataField {
    const ALL: [Self; 3] = [Self::Size, Self::Modified, Self::Permissions];

    fn name(self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Modified => "modified",
            Self::Permissions => "permissions",
        }
    }
}

/// The ordered, duplicate-free list of metadata fields from `[ui] metadata`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(try_from = "Vec<MetadataField>")]
pub(crate) struct MetadataFields {
    fields: [MetadataField; MetadataField::ALL.len()],
    len: usize,
}

impl MetadataFields {
    pub(crate) fn new(fields: &[MetadataField]) -> Result<Self, String> {
        let mut result = Self {
            fields: MetadataField::ALL,
            len: 0,
        };
        for &field in fields {
            if result.as_slice().contains(&field) {
                return Err(format!("duplicate metadata field `{}`", field.name()));
            }
            result.fields[result.len] = field;
            result.len += 1;
        }
        Ok(result)
    }

    pub(crate) fn as_slice(&self) -> &[MetadataField] {
        &self.fields[..self.len]
    }
}

impl Default for MetadataFields {
    fn default() -> Self {
        Self::new(&[MetadataField::Size, MetadataField::Modified])
            .expect("default metadata fields are unique")
    }
}

impl TryFrom<Vec<MetadataField>> for MetadataFields {
    type Error = String;

    fn try_from(fields: Vec<MetadataField>) -> Result<Self, Self::Error> {
        Self::new(&fields)
    }
}

/// A field shown in the status bar summary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum StatusbarField {
    /// Position of the focused item, e.g. `12/340`.
    Position,
    /// Name of the focused item.
    Name,
    /// `ls -l`-style type and permission bits (Unix only).
    Permissions,
    /// `owner:group` of the focused item (Unix only).
    Owner,
    /// File size, or item count for folders, like the size column.
    Size,
    /// Last modification time, formatted according to `date_format`.
    Modified,
    /// Current Git branch, marked with ` *` when the worktree has changes.
    Git,
}

impl StatusbarField {
    const ALL: [Self; 7] = [
        Self::Position,
        Self::Name,
        Self::Permissions,
        Self::Owner,
        Self::Size,
        Self::Modified,
        Self::Git,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Position => "position",
            Self::Name => "name",
            Self::Permissions => "permissions",
            Self::Owner => "owner",
            Self::Size => "size",
            Self::Modified => "modified",
            Self::Git => "git",
        }
    }
}

/// The ordered, duplicate-free list of fields from `[ui] statusbar_metadata`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(try_from = "Vec<StatusbarField>")]
pub(crate) struct StatusbarFields {
    fields: [StatusbarField; StatusbarField::ALL.len()],
    len: usize,
}

impl StatusbarFields {
    pub(crate) fn new(fields: &[StatusbarField]) -> Result<Self, String> {
        let mut result = Self {
            fields: StatusbarField::ALL,
            len: 0,
        };
        for &field in fields {
            if result.as_slice().contains(&field) {
                return Err(format!(
                    "duplicate statusbar_metadata field `{}`",
                    field.name()
                ));
            }
            result.fields[result.len] = field;
            result.len += 1;
        }
        Ok(result)
    }

    pub(crate) fn as_slice(&self) -> &[StatusbarField] {
        &self.fields[..self.len]
    }
}

impl Default for StatusbarFields {
    fn default() -> Self {
        Self::new(&[
            StatusbarField::Position,
            StatusbarField::Name,
            StatusbarField::Git,
        ])
        .expect("default statusbar fields are unique")
    }
}

impl TryFrom<Vec<StatusbarField>> for StatusbarFields {
    type Error = String;

    fn try_from(fields: Vec<StatusbarField>) -> Result<Self, Self::Error> {
        Self::new(&fields)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct UiConfig {
    pub show_top_bar: bool,
    pub grid_zoom: u8,
    pub show_hidden: bool,
    pub folders_first: bool,
    pub default_sort: SortMode,
    pub date_format: DateFormat,
    pub metadata: MetadataFields,
    pub narrow_width: u16,
    pub narrow_metadata: Option<MetadataFields>,
    pub statusbar_metadata: StatusbarFields,
    pub start_in_grid: bool,
    /// Whether the select by pattern prompt opens set to replace the
    /// selection instead of adding to it. Tab switches it in the prompt.
    pub select_pattern_replace: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            show_top_bar: false,
            grid_zoom: 1,
            show_hidden: false,
            folders_first: true,
            default_sort: SortMode::Name,
            date_format: DateFormat::Relative,
            metadata: MetadataFields::default(),
            narrow_width: 0,
            narrow_metadata: None,
            statusbar_metadata: StatusbarFields::default(),
            start_in_grid: false,
            select_pattern_replace: false,
        }
    }
}

#[derive(Deserialize, Default)]
pub(super) struct UiConfigOverride {
    show_top_bar: Option<bool>,
    grid_zoom: Option<i64>,
    show_hidden: Option<bool>,
    folders_first: Option<bool>,
    default_sort: Option<SortMode>,
    date_format: Option<DateFormat>,
    metadata: Option<MetadataFields>,
    narrow_width: Option<u16>,
    narrow_metadata: Option<MetadataFields>,
    statusbar_metadata: Option<StatusbarFields>,
    start_in_grid: Option<bool>,
    select_pattern_replace: Option<bool>,
}

impl UiConfig {
    pub(super) fn apply_override(&mut self, overrides: UiConfigOverride) {
        if let Some(show_top_bar) = overrides.show_top_bar {
            self.show_top_bar = show_top_bar;
        }
        if let Some(zoom) = overrides.grid_zoom {
            self.grid_zoom = zoom.clamp(0, 2) as u8;
        }
        if let Some(show_hidden) = overrides.show_hidden {
            self.show_hidden = show_hidden;
        }
        if let Some(folders_first) = overrides.folders_first {
            self.folders_first = folders_first;
        }
        if let Some(default_sort) = overrides.default_sort {
            self.default_sort = default_sort;
        }
        if let Some(date_format) = overrides.date_format {
            self.date_format = date_format;
        }
        if let Some(metadata) = overrides.metadata {
            self.metadata = metadata;
        }
        if let Some(narrow_width) = overrides.narrow_width {
            self.narrow_width = narrow_width;
        }
        if let Some(narrow_metadata) = overrides.narrow_metadata {
            self.narrow_metadata = Some(narrow_metadata);
        }
        if let Some(statusbar_metadata) = overrides.statusbar_metadata {
            self.statusbar_metadata = statusbar_metadata;
        }
        if let Some(start_in_grid) = overrides.start_in_grid {
            self.start_in_grid = start_in_grid;
        }
        if let Some(select_pattern_replace) = overrides.select_pattern_replace {
            self.select_pattern_replace = select_pattern_replace;
        }
    }

    /// Returns the metadata fields for a list row of the given width: the
    /// `narrow_metadata` fields when the row is narrower than `narrow_width`,
    /// otherwise the regular `metadata` fields.
    pub(crate) fn list_metadata(&self, row_width: u16) -> MetadataFields {
        match self.narrow_metadata {
            Some(narrow) if row_width < self.narrow_width => narrow,
            _ => self.metadata,
        }
    }
}
