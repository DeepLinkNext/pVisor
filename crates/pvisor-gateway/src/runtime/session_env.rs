//! Session-scoped capture environment files.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::runtime::private_fs::{ensure_private_dir, write_private_file};

pub const ENV_SESSION_ID: &str = "PVISOR_CAPTURE_SESSION_ID";
pub use crate::injection::env::CAPTURE_PROXY_ENV_KEYS;

pub fn root_session_file(storage: &Path) -> PathBuf {
    storage.join(".capture").join("run_session")
}

pub fn write_root_session(storage: &Path, session_id: &str) -> Result<()> {
    let path = root_session_file(storage);
    ensure_private_capture_dir(storage)?;
    write_private_file(&path, session_id.trim().as_bytes()).context("write run_session")?;
    Ok(())
}

pub fn read_root_session(storage: &Path) -> Option<String> {
    let path = root_session_file(storage);
    let s = fs::read_to_string(&path).ok()?;
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

pub(crate) fn ensure_private_capture_dir(storage: &Path) -> Result<PathBuf> {
    let capture_dir = storage.join(".capture");
    ensure_private_dir(&capture_dir)?;
    Ok(capture_dir)
}

pub use crate::injection::env::{
    capture_openai_v1_base, client_gateway_config_args, proxy_environment,
};
