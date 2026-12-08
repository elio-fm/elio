use super::*;
use chrono::{Datelike, Local, TimeZone};
use std::path::PathBuf;

#[test]
fn size_format_is_human_readable() {
    assert_eq!(format_size(512), "512 B");
    assert_eq!(format_size(2_048), "2.05 kB");
    assert_eq!(format_size(5_488), "5.49 kB");
    assert_eq!(format_size(12_345_678), "12.3 MB");
    assert_eq!(format_size(1_000_000_000_000_000), "1 PB");
    assert_eq!(format_size(u64::MAX), "18.4 EB");
}

#[test]
fn item_count_format_uses_singular_and_grouping() {
    assert_eq!(format_item_count(1), "1 item");
    assert_eq!(format_item_count(24), "24 items");
    assert_eq!(format_item_count(1_234), "1,234 items");
}

#[test]
fn absolute_time_format_uses_a_twelve_column_ls_layout() {
    let current_year = Local::now().year();
    let current = Local
        .with_ymd_and_hms(current_year, 11, 1, 17, 11, 0)
        .single()
        .unwrap()
        .into();
    let prior = Local
        .with_ymd_and_hms(current_year - 1, 8, 23, 0, 0, 0)
        .single()
        .unwrap()
        .into();

    let current_display = format_time_absolute(current);
    let prior_display = format_time_absolute(prior);
    assert_eq!(current_display, "Nov 01 17:11");
    assert_eq!(
        prior_display,
        format!("Aug 23  {year}", year = current_year - 1)
    );
    assert_eq!(current_display.len(), 12);
    assert_eq!(prior_display.len(), 12);
}

#[test]
fn terminal_text_is_sanitized_before_rendering() {
    assert_eq!(
        sanitize_terminal_text("bad\rname\t\u{1b}"),
        "bad^Mname    ^["
    );
}

#[test]
fn symlink_target_label_is_sanitized_before_rendering() {
    let symlink = SymlinkInfo {
        target: Some(PathBuf::from("bad\rname\u{1b}")),
        target_kind: None,
    };

    assert_eq!(symlink_target_display_label(&symlink), "bad^Mname^[");
}

#[test]
fn removes_windows_drive_verbatim_prefix() {
    assert_eq!(
        strip_windows_verbatim_prefix(r"\\?\C:\Users\migue\AppData\Roaming"),
        r"C:\Users\migue\AppData\Roaming"
    );
}

#[test]
fn removes_windows_unc_verbatim_prefix() {
    assert_eq!(
        strip_windows_verbatim_prefix(r"\\?\UNC\server\share\folder"),
        r"\\server\share\folder"
    );
}

#[test]
fn leaves_regular_paths_unchanged() {
    assert_eq!(
        strip_windows_verbatim_prefix("/home/user/project"),
        "/home/user/project"
    );
    assert_eq!(
        strip_windows_verbatim_prefix(r"C:\Users\migue"),
        r"C:\Users\migue"
    );
}

#[cfg(unix)]
#[test]
fn unix_mode_format_matches_ls_layout() {
    assert_eq!(format_unix_mode('-', 0o644), "-rw-r--r--");
    assert_eq!(format_unix_mode('d', 0o755), "drwxr-xr-x");
    assert_eq!(format_unix_mode('l', 0o777), "lrwxrwxrwx");
    assert_eq!(format_unix_mode('-', 0o000), "----------");
}

#[cfg(unix)]
#[test]
fn unix_mode_format_shows_special_bits() {
    assert_eq!(format_unix_mode('-', 0o4755), "-rwsr-xr-x");
    assert_eq!(format_unix_mode('-', 0o4644), "-rwSr--r--");
    assert_eq!(format_unix_mode('-', 0o2755), "-rwxr-sr-x");
    assert_eq!(format_unix_mode('-', 0o2745), "-rwxr-Sr-x");
    assert_eq!(format_unix_mode('d', 0o1777), "drwxrwxrwt");
    assert_eq!(format_unix_mode('d', 0o1776), "drwxrwxrwT");
}

#[cfg(unix)]
#[test]
fn ls_permissions_read_the_entry_without_following_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time should be after unix epoch")
        .as_nanos();
    let root = std::env::temp_dir().join(format!("elio-ls-permissions-{unique}"));
    std::fs::create_dir_all(&root).expect("failed to create temp root");
    let file = root.join("script.sh");
    std::fs::write(&file, "#!/bin/sh\n").expect("failed to write file");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o750))
        .expect("failed to set file permissions");
    let link = root.join("script-link");
    symlink(&file, &link).expect("failed to create symlink");

    assert_eq!(format_ls_permissions(&file).as_deref(), Some("-rwxr-x---"));
    assert_eq!(
        format_ls_permissions(&link).map(|mode| mode.chars().next()),
        Some(Some('l'))
    );
    assert_eq!(format_ls_permissions(&root.join("missing")), None);

    std::fs::remove_dir_all(root).expect("failed to remove temp root");
}
