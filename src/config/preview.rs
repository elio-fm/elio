use serde::Deserialize;

#[derive(Clone, Copy)]
pub(crate) struct PreviewConfig {
    pub(crate) tab_width: u8,
    pub(crate) prepare_while_hidden: bool,
}

impl Default for PreviewConfig {
    fn default() -> Self {
        Self {
            tab_width: 4,
            prepare_while_hidden: true,
        }
    }
}

#[derive(Deserialize, Default)]
pub(super) struct PreviewConfigOverride {
    tab_width: Option<i64>,
    prepare_while_hidden: Option<bool>,
}

impl PreviewConfig {
    pub(super) fn apply_override(&mut self, overrides: PreviewConfigOverride) {
        if let Some(tab_width) = overrides.tab_width {
            self.tab_width = tab_width.clamp(1, 16) as u8;
        }
        if let Some(prepare_while_hidden) = overrides.prepare_while_hidden {
            self.prepare_while_hidden = prepare_while_hidden;
        }
    }
}
