//! Both launch directions trust only executables in the resolved installation.
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

fn check_trust(metadata: &std::fs::Metadata) -> anyhow::Result<()> {
    anyhow::ensure!(
        (metadata.uid() == unsafe { libc::geteuid() } || metadata.uid() == 0)
            && metadata.mode() & 0o022 == 0,
        "command installation must be owned by the current user or root and not group/world writable"
    );
    Ok(())
}

pub(crate) fn installation_directory() -> anyhow::Result<PathBuf> {
    // macOS can report the Homebrew entry symlink rather than the installed binary.
    let executable = std::env::current_exe()?.canonicalize()?;
    let directory = executable
        .parent()
        .ok_or_else(|| anyhow::anyhow!("executable has no installation directory"))?
        .to_path_buf();
    check_trust(&std::fs::symlink_metadata(&directory)?)?;
    Ok(directory)
}

pub(crate) fn check_executable(path: &Path) -> anyhow::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    check_trust(&metadata)?;
    anyhow::ensure!(
        metadata.is_file() && metadata.mode() & 0o111 != 0,
        "command must be an executable regular file"
    );
    Ok(())
}
