use super::SymlinkInfo;
use chrono::{Datelike, Local};
use std::{io, path::Path, time::SystemTime};

const SIZE_UNITS: [&str; 7] = ["B", "kB", "MB", "GB", "TB", "PB", "EB"];

pub(crate) fn display_path(path: &Path) -> String {
    strip_windows_verbatim_prefix(&path.display().to_string())
}

fn strip_windows_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

pub(crate) fn format_size(size: u64) -> String {
    let (quantity, unit) = format_size_parts(size);
    format!("{quantity} {unit}")
}

pub(crate) fn format_size_parts(size: u64) -> (String, &'static str) {
    if size < 1000 {
        return (format_with_grouping(size), SIZE_UNITS[0]);
    }

    let mut value = size as f64;
    let mut unit = 0usize;
    while value >= 1000.0 && unit < SIZE_UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }

    let precision = if value < 10.0 {
        2
    } else if value < 100.0 {
        1
    } else {
        0
    };
    (format_decimal(value, precision), SIZE_UNITS[unit])
}

pub(crate) fn format_item_count(count: usize) -> String {
    match count {
        1 => "1 item".to_string(),
        _ => format!("{} items", format_with_grouping(count as u64)),
    }
}

pub(crate) fn format_time_ago(time: SystemTime) -> String {
    let Ok(age) = SystemTime::now().duration_since(time) else {
        return "just now".to_string();
    };
    let seconds = age.as_secs();
    match seconds {
        0..=59 => format!("{seconds}s ago"),
        60..=3599 => format!("{}m ago", seconds / 60),
        3600..=86_399 => format!("{}h ago", seconds / 3600),
        86_400..=2_592_000 => format!("{}d ago", seconds / 86_400),
        _ => {
            let months = seconds / 2_592_000;
            if months >= 24 {
                format!("{}y ago", months / 12)
            } else {
                format!("{months}mo ago")
            }
        }
    }
}

pub(crate) fn format_time_absolute(time: SystemTime) -> String {
    let time = chrono::DateTime::<Local>::from(time);
    if time.year() == Local::now().year() {
        time.format("%b %d %H:%M").to_string()
    } else {
        time.format("%b %e  %Y").to_string()
    }
}

pub(crate) fn describe_io_error(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "Permission denied",
        io::ErrorKind::NotFound => "Not found",
        io::ErrorKind::Unsupported => "Unsupported location",
        _ => "Read error",
    }
}

pub(crate) fn sanitize_terminal_text(text: &str) -> String {
    let mut sanitized = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => sanitized.push_str("    "),
            '\u{0000}'..='\u{001f}' => {
                sanitized.push('^');
                sanitized.push((b'@' + ch as u8) as char);
            }
            '\u{007f}' => sanitized.push_str("^?"),
            ch if ch.is_control() => sanitized.push_str(&format!("\\u{{{:x}}}", ch as u32)),
            ch => sanitized.push(ch),
        }
    }
    sanitized
}

pub(crate) fn symlink_target_display_label(symlink: &SymlinkInfo) -> String {
    symlink
        .target
        .as_ref()
        .map(|path| sanitize_terminal_text(&path.display().to_string()))
        .unwrap_or_else(|| "unreadable target".to_string())
}

fn format_with_grouping(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped
}

fn format_decimal(value: f64, precision: usize) -> String {
    let mut formatted = format!("{value:.precision$}");
    if precision == 0 {
        return formatted;
    }

    while formatted.ends_with('0') {
        formatted.pop();
    }
    if formatted.ends_with('.') {
        formatted.pop();
    }
    formatted
}

/// Formats an entry's type and permission bits like `ls -l`, for example
/// `drwxr-xr-x`, `-rw-r--r--`, or `lrwxrwxrwx`, including setuid, setgid, and
/// sticky bits.
///
/// Symbolic links are not followed, so a link reports its own mode rather than
/// its target's. Returns `None` when the metadata cannot be read.
#[cfg(unix)]
pub(crate) fn format_ls_permissions(path: &Path) -> Option<String> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let metadata = std::fs::symlink_metadata(path).ok()?;
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        'l'
    } else if file_type.is_dir() {
        'd'
    } else if file_type.is_char_device() {
        'c'
    } else if file_type.is_block_device() {
        'b'
    } else if file_type.is_fifo() {
        'p'
    } else if file_type.is_socket() {
        's'
    } else {
        '-'
    };
    Some(format_unix_mode(kind, metadata.permissions().mode()))
}

/// Permission columns are not shown on platforms without Unix mode bits.
#[cfg(not(unix))]
pub(crate) fn format_ls_permissions(_path: &Path) -> Option<String> {
    None
}

/// Formats the entry's owner as `user:group`, like the owner/group columns of
/// `ls -l`. Reads the entry itself, not a symlink target. Names are resolved
/// through NSS and cached per id; unknown ids fall back to the number.
/// Returns `None` when the metadata cannot be read or on non-Unix.
#[cfg(unix)]
pub(crate) fn format_owner_group(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some(format!(
        "{}:{}",
        owner_name(metadata.uid()),
        group_name(metadata.gid())
    ))
}

#[cfg(not(unix))]
pub(crate) fn format_owner_group(_path: &Path) -> Option<String> {
    None
}

#[cfg(unix)]
thread_local! {
    // The footer is redrawn every frame; NSS lookups can be slow (LDAP/SSSD),
    // so remember every id we have already resolved.
    static OWNER_NAMES: std::cell::RefCell<std::collections::HashMap<u32, String>> =
        std::cell::RefCell::default();
    static GROUP_NAMES: std::cell::RefCell<std::collections::HashMap<u32, String>> =
        std::cell::RefCell::default();
}

#[cfg(unix)]
fn owner_name(uid: u32) -> String {
    OWNER_NAMES.with(|cache| {
        cache
            .borrow_mut()
            .entry(uid)
            .or_insert_with(|| lookup_owner_name(uid).unwrap_or_else(|| uid.to_string()))
            .clone()
    })
}

#[cfg(unix)]
fn group_name(gid: u32) -> String {
    GROUP_NAMES.with(|cache| {
        cache
            .borrow_mut()
            .entry(gid)
            .or_insert_with(|| lookup_group_name(gid).unwrap_or_else(|| gid.to_string()))
            .clone()
    })
}

#[cfg(unix)]
fn lookup_owner_name(uid: u32) -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 1024];
    loop {
        let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                &mut passwd,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 || result.is_null() || passwd.pw_name.is_null() {
            return None;
        }
        let name = unsafe { std::ffi::CStr::from_ptr(passwd.pw_name) };
        return Some(sanitize_terminal_text(&name.to_string_lossy()));
    }
}

#[cfg(unix)]
fn lookup_group_name(gid: u32) -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 1024];
    loop {
        let mut group: libc::group = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::group = std::ptr::null_mut();
        let status = unsafe {
            libc::getgrgid_r(
                gid,
                &mut group,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 || result.is_null() || group.gr_name.is_null() {
            return None;
        }
        let name = unsafe { std::ffi::CStr::from_ptr(group.gr_name) };
        return Some(sanitize_terminal_text(&name.to_string_lossy()));
    }
}

/// Renders a type character and Unix mode bits as the ten-column `ls -l` string.
#[cfg(unix)]
fn format_unix_mode(kind: char, mode: u32) -> String {
    let bit = |mask: u32, ch: char| if mode & mask != 0 { ch } else { '-' };
    let special = |exec_mask: u32, special_mask: u32, set: char, unset: char| match (
        mode & exec_mask != 0,
        mode & special_mask != 0,
    ) {
        (true, true) => set,
        (false, true) => unset,
        (true, false) => 'x',
        (false, false) => '-',
    };
    [
        kind,
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        special(0o100, 0o4000, 's', 'S'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        special(0o010, 0o2000, 's', 'S'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        special(0o001, 0o1000, 't', 'T'),
    ]
    .iter()
    .collect()
}

#[cfg(test)]
#[path = "tests/item_display.rs"]
mod tests;
