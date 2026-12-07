#[allow(dead_code)]
pub mod coordination;
#[allow(dead_code)]
#[cfg(any(unix, windows))]
pub mod terminal;

use std::{
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT_TEMP_PATH: AtomicU64 = AtomicU64::new(0);

pub fn elio() -> Command {
    Command::new(env!("CARGO_BIN_EXE_elio"))
}

pub fn temp_path(label: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "elio-cli-{label}-{unique:x}-{}-{:x}",
        std::process::id(),
        NEXT_TEMP_PATH.fetch_add(1, Ordering::Relaxed)
    ))
}
