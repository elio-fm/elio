//! Graphical previews for office documents.
//!
//! LibreOffice converts the whole document to a cached PDF once; the regular
//! PDF preview pipeline then pages through it. Without `soffice` the built-in
//! metadata preview stays in place.

use crate::terminal_images::command_exists;
use std::{
    collections::hash_map::DefaultHasher,
    env, fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime},
};

const OFFICE_EXTENSIONS: &[&str] = &[
    "doc", "docx", "docm", "odt", "rtf", "xls", "xlsx", "xlsm", "ods", "ppt", "pptx", "pptm", "odp",
];
const CONVERSION_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) fn office_preview_tools_available() -> bool {
    command_exists("soffice")
}

pub(crate) fn is_office_document(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            OFFICE_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
        })
}

/// Returns the cached PDF for this exact file version, converting it first
/// when needed. Runs `soffice`, so call it from a worker thread.
pub(crate) fn convert_office_to_pdf(
    path: &Path,
    size: u64,
    modified: Option<SystemTime>,
) -> Result<PathBuf, String> {
    let cache_dir = env::temp_dir().join("elio-office-preview");
    let cached = cache_dir.join(cache_file_name(path, size, modified));
    if cached.is_file() {
        return Ok(cached);
    }

    let work_dir = cache_dir.join(format!("work-{}", std::process::id()));
    fs::create_dir_all(&work_dir).map_err(|error| error.to_string())?;
    let result = run_soffice(path, &cache_dir.join("profile"), &work_dir).and_then(|()| {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let produced = work_dir.join(format!("{stem}.pdf"));
        if !produced.is_file() {
            return Err("LibreOffice produced no PDF".to_string());
        }
        fs::rename(&produced, &cached).map_err(|error| error.to_string())
    });
    let _ = fs::remove_dir_all(&work_dir);
    result.map(|()| cached)
}

fn run_soffice(source: &Path, profile: &Path, out_dir: &Path) -> Result<(), String> {
    let mut child = Command::new("soffice")
        .arg("--headless")
        .arg("--norestore")
        .arg(format!("-env:UserInstallation={}", file_url(profile)))
        .args(["--convert-to", "pdf", "--outdir"])
        .arg(out_dir)
        .arg(source)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("failed to start soffice: {error}"))?;

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("soffice exited with {status}")),
            Ok(None) if started.elapsed() >= CONVERSION_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("soffice timed out".to_string());
            }
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(error) => return Err(error.to_string()),
        }
    }
}

fn cache_file_name(path: &Path, size: u64, modified: Option<SystemTime>) -> String {
    let mut hasher = DefaultHasher::new();
    (path, size, modified).hash(&mut hasher);
    format!("doc-{:016x}.pdf", hasher.finish())
}

/// `path` as the `file://` URL that `-env:UserInstallation` expects.
fn file_url(path: &Path) -> String {
    file_url_for(&path.to_string_lossy(), cfg!(windows))
}

/// Builds the URL from the path as text, so the Windows rules can be tested
/// on every platform: `C:\dir` becomes `file:///C:/dir` and
/// `\\server\share` becomes `file://server/share`, also from their `\\?\` forms.
fn file_url_for(path: &str, windows: bool) -> String {
    if !windows {
        return format!("file://{}", encode_url_path(path));
    }
    let mut path = path.replace('\\', "/");
    if let Some(unc) = path.strip_prefix("//?/UNC/") {
        path = format!("//{unc}");
    } else if let Some(local) = path.strip_prefix("//?/") {
        path = local.to_string();
    }
    match path.strip_prefix("//") {
        Some(unc) => format!("file://{}", encode_url_path(unc)),
        None => format!("file:///{}", encode_url_path(&path)),
    }
}

fn encode_url_path(path: &str) -> String {
    let mut encoded = String::new();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~:".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_documents_are_recognized_case_insensitively() {
        for name in [
            "a.docx", "b.DOC", "c.Xlsx", "d.ppt", "e.odt", "f.rtf", "g.ods",
        ] {
            assert!(is_office_document(Path::new(name)), "{name}");
        }
        for name in ["a.pdf", "b.txt", "docx", "c.epub"] {
            assert!(!is_office_document(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn cache_name_changes_with_the_file_version() {
        let path = Path::new("/tmp/report.docx");
        let first = cache_file_name(path, 10, None);
        assert_eq!(first, cache_file_name(path, 10, None));
        assert_ne!(first, cache_file_name(path, 11, None));
        assert_ne!(
            first,
            cache_file_name(path, 10, Some(SystemTime::UNIX_EPOCH))
        );
    }

    #[test]
    fn profile_url_escapes_unsafe_characters() {
        assert_eq!(
            file_url_for("/tmp/my dir/é", false),
            "file:///tmp/my%20dir/%C3%A9"
        );
    }

    #[test]
    fn profile_url_is_a_valid_windows_file_url() {
        assert_eq!(
            file_url_for(
                r"C:\Users\Jane Doe\AppData\Local\Temp\elio-office-preview\profile",
                true
            ),
            "file:///C:/Users/Jane%20Doe/AppData/Local/Temp/elio-office-preview/profile"
        );
        assert_eq!(
            file_url_for(r"\\?\C:\Temp\elio-office-preview\profile", true),
            "file:///C:/Temp/elio-office-preview/profile"
        );
        assert_eq!(
            file_url_for(r"\\server\share\temp\profile", true),
            "file://server/share/temp/profile"
        );
        assert_eq!(
            file_url_for(r"\\?\UNC\server\share\temp\profile", true),
            "file://server/share/temp/profile"
        );
    }
}
