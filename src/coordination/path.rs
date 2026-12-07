use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{
    fmt,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct NativePath(PathBuf);

impl NativePath {
    pub(crate) fn new(path: impl Into<PathBuf>) -> Result<Self, NativePathError> {
        let path = path.into();
        if !path.is_absolute() {
            return Err(NativePathError::Relative);
        }
        if native_path_contains_nul(&path) {
            return Err(NativePathError::Nul);
        }
        Ok(Self(path))
    }

    pub(crate) fn as_path(&self) -> &Path {
        &self.0
    }
}

impl TryFrom<PathBuf> for NativePath {
    type Error = NativePathError;

    fn try_from(path: PathBuf) -> Result<Self, Self::Error> {
        Self::new(path)
    }
}

impl Serialize for NativePath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        EncodedNativePath::from_native(self).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for NativePath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        EncodedNativePath::deserialize(deserializer)?
            .into_native()
            .map_err(de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum NativePathEncoding {
    UnixBytes,
    WindowsUtf16le,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EncodedNativePath {
    encoding: NativePathEncoding,
    data: String,
}

impl EncodedNativePath {
    fn from_native(path: &NativePath) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;

            Self {
                encoding: NativePathEncoding::UnixBytes,
                data: BASE64_STANDARD.encode(path.0.as_os_str().as_bytes()),
            }
        }

        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt as _;

            let bytes = path
                .0
                .as_os_str()
                .encode_wide()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>();
            Self {
                encoding: NativePathEncoding::WindowsUtf16le,
                data: BASE64_STANDARD.encode(bytes),
            }
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            unreachable!("elio coordination paths require a Unix or Windows host")
        }
    }

    fn into_native(self) -> Result<NativePath, NativePathError> {
        let bytes = BASE64_STANDARD
            .decode(self.data)
            .map_err(|_| NativePathError::InvalidBase64)?;

        match self.encoding {
            NativePathEncoding::UnixBytes => decode_unix_path(bytes),
            NativePathEncoding::WindowsUtf16le => decode_windows_path(bytes),
        }
    }
}

#[cfg(unix)]
fn decode_unix_path(bytes: Vec<u8>) -> Result<NativePath, NativePathError> {
    use std::os::unix::ffi::OsStringExt as _;

    NativePath::new(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

#[cfg(not(unix))]
fn decode_unix_path(_bytes: Vec<u8>) -> Result<NativePath, NativePathError> {
    Err(NativePathError::WrongPlatform)
}

#[cfg(windows)]
fn decode_windows_path(bytes: Vec<u8>) -> Result<NativePath, NativePathError> {
    use std::os::windows::ffi::OsStringExt as _;

    let chunks = bytes.chunks_exact(2);
    if !chunks.remainder().is_empty() {
        return Err(NativePathError::InvalidUtf16leFraming);
    }
    let units = chunks
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect::<Vec<_>>();
    NativePath::new(PathBuf::from(std::ffi::OsString::from_wide(&units)))
}

#[cfg(not(windows))]
fn decode_windows_path(bytes: Vec<u8>) -> Result<NativePath, NativePathError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(NativePathError::InvalidUtf16leFraming);
    }
    Err(NativePathError::WrongPlatform)
}

#[cfg(unix)]
fn native_path_contains_nul(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;

    path.as_os_str().as_bytes().contains(&0)
}

#[cfg(windows)]
fn native_path_contains_nul(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;

    path.as_os_str().encode_wide().any(|unit| unit == 0)
}

#[cfg(not(any(unix, windows)))]
fn native_path_contains_nul(_path: &Path) -> bool {
    false
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativePathError {
    InvalidBase64,
    InvalidUtf16leFraming,
    Nul,
    Relative,
    WrongPlatform,
}

impl fmt::Display for NativePathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidBase64 => "native path data is not valid base64",
            Self::InvalidUtf16leFraming => {
                "Windows native path data is not complete UTF-16LE code units"
            }
            Self::Nul => "native path contains a NUL code unit",
            Self::Relative => "native path must be absolute",
            Self::WrongPlatform => "native path encoding does not match this host",
        })
    }
}

impl std::error::Error for NativePathError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn unix_paths_round_trip_without_losing_bytes_or_components() {
        use std::os::unix::ffi::OsStringExt as _;

        let path = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/a/\xffb".to_vec()));
        let encoded = serde_json::to_string(&NativePath::new(path.clone()).unwrap()).unwrap();
        let decoded: NativePath = serde_json::from_str(&encoded).unwrap();

        assert_eq!(decoded.as_path(), path);
        assert_eq!(decoded.as_path().components().count(), 4);
    }

    #[cfg(unix)]
    #[test]
    fn malformed_relative_and_wrong_platform_paths_are_rejected() {
        let malformed = r#"{"encoding":"unix_bytes","data":"%%%"}"#;
        assert!(serde_json::from_str::<NativePath>(malformed).is_err());

        let relative = format!(
            r#"{{"encoding":"unix_bytes","data":"{}"}}"#,
            BASE64_STANDARD.encode(b"relative/path")
        );
        assert!(serde_json::from_str::<NativePath>(&relative).is_err());

        let windows = format!(
            r#"{{"encoding":"windows_utf16le","data":"{}"}}"#,
            BASE64_STANDARD.encode([b'C', 0, b':', 0, b'\\', 0, b'x', 0])
        );
        assert!(serde_json::from_str::<NativePath>(&windows).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_round_trip_unpaired_utf16_code_units() {
        use std::os::windows::ffi::OsStringExt as _;

        let units = [b'C' as u16, b':' as u16, b'\\' as u16, 0xd800];
        let path = PathBuf::from(std::ffi::OsString::from_wide(&units));
        let encoded = serde_json::to_string(&NativePath::new(path.clone()).unwrap()).unwrap();
        let decoded: NativePath = serde_json::from_str(&encoded).unwrap();

        assert_eq!(decoded.as_path(), path);
    }

    #[cfg(windows)]
    #[test]
    fn malformed_relative_and_wrong_platform_paths_are_rejected() {
        let malformed = r#"{"encoding":"windows_utf16le","data":"%%%"}"#;
        assert!(serde_json::from_str::<NativePath>(malformed).is_err());

        let odd_utf16 = format!(
            r#"{{"encoding":"windows_utf16le","data":"{}"}}"#,
            BASE64_STANDARD.encode([0_u8])
        );
        assert!(serde_json::from_str::<NativePath>(&odd_utf16).is_err());

        let relative_units = "relative\\path"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let relative = format!(
            r#"{{"encoding":"windows_utf16le","data":"{}"}}"#,
            BASE64_STANDARD.encode(relative_units)
        );
        assert!(serde_json::from_str::<NativePath>(&relative).is_err());

        let unix = format!(
            r#"{{"encoding":"unix_bytes","data":"{}"}}"#,
            BASE64_STANDARD.encode(b"/tmp/x")
        );
        assert!(serde_json::from_str::<NativePath>(&unix).is_err());
    }
}
