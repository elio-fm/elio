use super::super::*;
use crate::{
    config::{
        DateFormat,
        MetadataField::{self, Modified, Permissions, Size},
    },
    filesystem::SortMode,
};

#[test]
fn config_default_sort_defaults_and_valid_values() {
    assert_eq!(Config::default_config().ui.default_sort, SortMode::Name);
    for source in ["", "[ui]"] {
        assert_eq!(
            Config::from_str(source).unwrap().ui.default_sort,
            SortMode::Name
        );
    }
    for (value, expected) in [
        ("name", SortMode::Name),
        ("modified", SortMode::Modified),
        ("size", SortMode::Size),
    ] {
        let config = Config::from_str(&format!("[ui]\ndefault_sort = {value:?}")).unwrap();
        assert_eq!(config.ui.default_sort, expected);
    }
}

#[test]
fn config_default_sort_rejects_invalid_values() {
    for value in ["\"date\"", "\"Name\"", "\"\"", "1", "true", "[]", "{}"] {
        assert!(Config::from_str(&format!("[ui]\ndefault_sort = {value}")).is_err());
    }
}

#[test]
fn config_date_format_defaults_to_relative_and_accepts_absolute() {
    assert_eq!(
        Config::default_config().ui.date_format,
        DateFormat::Relative
    );
    for source in ["", "[ui]", "[ui]\ndate_format = \"relative\""] {
        assert_eq!(
            Config::from_str(source).unwrap().ui.date_format,
            DateFormat::Relative
        );
    }
    assert_eq!(
        Config::from_str("[ui]\ndate_format = \"absolute\"")
            .unwrap()
            .ui
            .date_format,
        DateFormat::Absolute
    );
}

#[test]
fn config_date_format_rejects_invalid_values() {
    for value in ["\"ago\"", "\"Relative\"", "\"\"", "1", "true", "[]", "{}"] {
        assert!(Config::from_str(&format!("[ui]\ndate_format = {value}")).is_err());
    }
}

#[test]
fn config_folders_first_defaults_to_true_and_accepts_false() {
    assert!(Config::default_config().ui.folders_first);
    for source in ["", "[ui]", "[ui]\nfolders_first = true"] {
        assert!(Config::from_str(source).unwrap().ui.folders_first);
    }
    assert!(
        !Config::from_str("[ui]\nfolders_first = false")
            .unwrap()
            .ui
            .folders_first
    );
    for value in ["1", "\"false\"", "[]"] {
        assert!(Config::from_str(&format!("[ui]\nfolders_first = {value}")).is_err());
    }
}

#[test]
fn config_defaults_hide_top_bar() {
    let config = Config::default_config();
    assert!(!config.ui.show_top_bar);
}

#[test]
fn config_default_hides_hidden_files() {
    let config = Config::default_config();
    assert!(!config.ui.show_hidden);
}

#[test]
fn config_default_starts_in_list_view() {
    let config = Config::default_config();
    assert!(!config.ui.start_in_grid);
}

#[test]
fn config_default_grid_zoom_is_1() {
    let config = Config::default_config();
    assert_eq!(config.ui.grid_zoom, 1);
}

#[test]
fn config_can_enable_show_hidden() {
    let config = Config::from_str("[ui]\nshow_hidden = true").expect("config should parse");
    assert!(config.ui.show_hidden);
}

#[test]
fn config_can_enable_start_in_grid() {
    let config = Config::from_str("[ui]\nstart_in_grid = true").expect("config should parse");
    assert!(config.ui.start_in_grid);
}

#[test]
fn config_can_set_grid_zoom() {
    let config = Config::from_str("[ui]\ngrid_zoom = 0").expect("config should parse");
    assert_eq!(config.ui.grid_zoom, 0);

    let config = Config::from_str("[ui]\ngrid_zoom = 2").expect("config should parse");
    assert_eq!(config.ui.grid_zoom, 2);
}

#[test]
fn config_grid_zoom_clamps_out_of_range() {
    let config = Config::from_str("[ui]\ngrid_zoom = -3").expect("config should parse");
    assert_eq!(config.ui.grid_zoom, 0);

    let config = Config::from_str("[ui]\ngrid_zoom = 4").expect("config should parse");
    assert_eq!(config.ui.grid_zoom, 2);
}

#[test]
fn config_can_enable_top_bar() {
    let config = Config::from_str(
        r#"
[ui]
show_top_bar = true
"#,
    )
    .expect("config should parse");

    assert!(config.ui.show_top_bar);
}

fn metadata_from(source: &str) -> Vec<MetadataField> {
    Config::from_str(source)
        .expect("config should parse")
        .ui
        .metadata
        .as_slice()
        .to_vec()
}

#[test]
fn config_metadata_defaults_to_size_and_modified() {
    assert_eq!(
        Config::default_config().ui.metadata.as_slice(),
        &[Size, Modified]
    );
    for source in ["", "[ui]"] {
        assert_eq!(metadata_from(source), vec![Size, Modified]);
    }
}

#[test]
fn config_metadata_accepts_any_order_subset_or_empty_list() {
    for (value, expected) in [
        (
            r#"["permissions", "size", "modified"]"#,
            vec![Permissions, Size, Modified],
        ),
        (r#"["modified", "size"]"#, vec![Modified, Size]),
        (r#"["modified"]"#, vec![Modified]),
        ("[]", vec![]),
    ] {
        assert_eq!(
            metadata_from(&format!("[ui]\nmetadata = {value}")),
            expected
        );
    }
}

#[test]
fn config_metadata_rejects_unknown_duplicate_or_malformed_values() {
    for value in [
        r#"["owner"]"#,
        r#"["Size"]"#,
        r#"["size", "size"]"#,
        r#""size""#,
        "true",
        "{}",
    ] {
        assert!(
            Config::from_str(&format!("[ui]\nmetadata = {value}")).is_err(),
            "expected {value} to be rejected"
        );
    }
}

fn list_metadata_at(source: &str, row_width: u16) -> Vec<MetadataField> {
    Config::from_str(source)
        .expect("config should parse")
        .ui
        .list_metadata(row_width)
        .as_slice()
        .to_vec()
}

#[test]
fn config_narrow_metadata_is_disabled_by_default() {
    let ui = Config::default_config().ui;
    assert_eq!(ui.narrow_width, 0);
    assert_eq!(ui.narrow_metadata, None);
    for row_width in [0, 1, 40, u16::MAX] {
        assert_eq!(list_metadata_at("", row_width), vec![Size, Modified]);
    }
}

#[test]
fn config_narrow_metadata_replaces_metadata_below_narrow_width() {
    let source = r#"
[ui]
metadata = ["size", "modified", "permissions"]
narrow_width = 60
narrow_metadata = ["modified"]
"#;
    assert_eq!(list_metadata_at(source, 59), vec![Modified]);
    assert_eq!(list_metadata_at(source, 1), vec![Modified]);
    assert_eq!(
        list_metadata_at(source, 60),
        vec![Size, Modified, Permissions]
    );
    assert_eq!(
        list_metadata_at(source, 120),
        vec![Size, Modified, Permissions]
    );

    let names_only = "[ui]\nnarrow_width = 60\nnarrow_metadata = []";
    assert_eq!(list_metadata_at(names_only, 59), vec![]);
    assert_eq!(list_metadata_at(names_only, 60), vec![Size, Modified]);
}

#[test]
fn config_narrow_metadata_needs_both_settings() {
    assert_eq!(
        list_metadata_at("[ui]\nnarrow_width = 60", 40),
        vec![Size, Modified]
    );
    assert_eq!(
        list_metadata_at("[ui]\nnarrow_metadata = []", 40),
        vec![Size, Modified]
    );
}

#[test]
fn config_narrow_settings_reject_invalid_values() {
    for value in ["-1", "65536", "\"60\"", "true", "[]"] {
        assert!(
            Config::from_str(&format!("[ui]\nnarrow_width = {value}")).is_err(),
            "expected narrow_width = {value} to be rejected"
        );
    }
    for value in [r#"["owner"]"#, r#"["size", "size"]"#, r#""size""#, "true"] {
        assert!(
            Config::from_str(&format!("[ui]\nnarrow_metadata = {value}")).is_err(),
            "expected narrow_metadata = {value} to be rejected"
        );
    }
}

// `[ui] statusbar_metadata`.
fn statusbar_fields(source: &str) -> Vec<crate::config::StatusbarField> {
    Config::from_str(source)
        .expect("config should parse")
        .ui
        .statusbar_metadata
        .as_slice()
        .to_vec()
}

#[test]
fn config_statusbar_metadata_defaults_to_stock_summary() {
    use crate::config::StatusbarField::{Git, Name, Position};
    for source in ["", "[ui]"] {
        assert_eq!(statusbar_fields(source), vec![Position, Name, Git]);
    }
}

#[test]
fn config_statusbar_metadata_accepts_all_fields_in_any_order() {
    use crate::config::StatusbarField::*;
    let source = r#"
[ui]
statusbar_metadata = ["git", "modified", "size", "owner", "permissions", "name", "position"]
"#;
    assert_eq!(
        statusbar_fields(source),
        vec![Git, Modified, Size, Owner, Permissions, Name, Position]
    );
    assert_eq!(statusbar_fields("[ui]\nstatusbar_metadata = []"), vec![]);
}

#[test]
fn config_statusbar_metadata_rejects_invalid_values() {
    for value in [r#"["date"]"#, r#"["name", "name"]"#, r#""name""#, "true"] {
        assert!(
            Config::from_str(&format!("[ui]\nstatusbar_metadata = {value}")).is_err(),
            "expected statusbar_metadata = {value} to be rejected"
        );
    }
}

#[test]
fn config_can_hide_preview_on_startup() {
    assert!(
        Config::from_str("")
            .expect("config should parse")
            .ui
            .show_preview
    );
    let config = Config::from_str("[ui]\nshow_preview = false").expect("config should parse");
    assert!(!config.ui.show_preview);
}
