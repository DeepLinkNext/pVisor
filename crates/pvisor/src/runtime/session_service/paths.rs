use anyhow::Context;
use std::path::{Path, PathBuf};

pub(super) fn paths_overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

/// Prefer Run home unless it would overlap one of the selected lower layers.
/// Resolves no leases or files. The ID must be a single ordinary path component.
pub fn default_storage(lower_dirs: &[PathBuf], session_id: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        Path::new(session_id).file_name() == Some(session_id.as_ref()),
        "invalid child Run ID"
    );
    let home = crate::default_session_home();
    let preferred = if home.is_absolute() {
        home
    } else {
        std::env::current_dir()?.join(home)
    }
    .join(session_id);
    if lower_dirs
        .iter()
        .any(|layer| paths_overlap(layer, &preferred))
    {
        Ok(std::env::temp_dir().join("pvisor-runs").join(session_id))
    } else {
        Ok(preferred)
    }
}

/// Branch destinations follow the same rules as other candidate paths.
pub use canonical_candidate as fork_stage_candidate;

/// Canonicalize an existing prefix without creating a requested destination.
/// Missing suffixes must be ordinary names. Existing symlinks must resolve,
/// including the final component; a dangling link is not a missing directory.
pub fn canonical_candidate(path: &Path) -> anyhow::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    // A trailing slash makes lstat follow the last link. Strip it and `.`
    // without collapsing `..` across an unresolved component.
    let absolute: PathBuf = absolute.components().collect();
    let mut prefix = absolute.as_path();
    let mut suffix = Vec::new();
    loop {
        match std::fs::symlink_metadata(prefix) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                suffix.push(
                    prefix
                        .file_name()
                        .context("destination has no existing ancestor")?
                        .to_owned(),
                );
                prefix = prefix
                    .parent()
                    .context("destination has no existing ancestor")?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let mut resolved = prefix.canonicalize()?;
    for name in suffix.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// Reject guest sources containing or contained by private host authority.
/// Resolves existing ancestors without creating directories or sockets.
pub fn reject_guest_exposure(paths: impl IntoIterator<Item = PathBuf>) -> anyhow::Result<()> {
    let directory =
        std::fs::canonicalize("/tmp")?.join(format!("pvisor-host-{}", unsafe { libc::geteuid() }));
    for path in paths {
        let path = canonical_candidate(&path)?;
        anyhow::ensure!(
            !directory.starts_with(&path) && !path.starts_with(&directory),
            "guest filesystem source {} exposes private host authority",
            path.display()
        );
    }
    Ok(())
}
