//! First-party companion commands installed alongside pvisor.
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Companion {
    pub name: &'static str,
    pub description: &'static str,
}

const ROOT_COMMANDS: &[Companion] = &[
    Companion {
        name: "daemon",
        description: "Manage same-user shared services",
    },
    Companion {
        name: "replay",
        description: "Replay an agent-native trajectory",
    },
];

fn companion(name: &str) -> Option<&'static Companion> {
    ROOT_COMMANDS.iter().find(|command| command.name == name)
}

fn check_trust(metadata: &std::fs::Metadata) -> anyhow::Result<()> {
    anyhow::ensure!(
        (metadata.uid() == unsafe { libc::geteuid() } || metadata.uid() == 0)
            && metadata.mode() & 0o022 == 0,
        "command installation must be owned by the current user or root and not group/world writable"
    );
    Ok(())
}

fn installation_directory() -> anyhow::Result<PathBuf> {
    // macOS can report the Homebrew entry symlink rather than the installed binary.
    let executable = std::env::current_exe()?.canonicalize()?;
    let directory = executable
        .parent()
        .ok_or_else(|| anyhow::anyhow!("executable has no installation directory"))?
        .to_path_buf();
    check_trust(&std::fs::symlink_metadata(&directory)?)?;
    Ok(directory)
}

fn check_executable(path: &Path) -> anyhow::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    check_trust(&metadata)?;
    anyhow::ensure!(
        metadata.is_file() && metadata.mode() & 0o111 != 0,
        "command must be an executable regular file"
    );
    Ok(())
}

pub(crate) fn find(name: &str) -> anyhow::Result<Option<(PathBuf, Companion)>> {
    let Some(command) = companion(name) else {
        return Ok(None);
    };
    let path = installation_directory()?.join(format!("pvisor-{name}"));
    match check_executable(&path) {
        Ok(()) => Ok(Some((path, command.clone()))),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn discover() -> anyhow::Result<Vec<(PathBuf, Companion)>> {
    ROOT_COMMANDS
        .iter()
        .filter_map(|command| find(command.name).transpose())
        .collect()
}

pub(crate) fn core_executable() -> anyhow::Result<PathBuf> {
    let path = installation_directory()?.join("pvisor");
    check_executable(&path)?;
    Ok(path)
}

// An installed companion replaces this process. Otherwise leave parsing to clap.
pub(crate) fn dispatch_if_installed(args: &[OsString], has_features: bool) -> anyhow::Result<()> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(());
    };
    if first == "help" {
        let Some(target) = rest
            .first()
            .and_then(|arg| arg.to_str())
            .and_then(companion)
        else {
            return Ok(());
        };
        if rest.len() == 1 {
            return dispatch(target.name, &["--help".into()]);
        }
        if target.name == "daemon" {
            // Keep mutating subcommands in clap's help-only lookup.
            let mut path = vec![OsString::from("help")];
            path.extend_from_slice(&rest[1..]);
            return dispatch(target.name, &path);
        }
        return Ok(());
    }
    let Some(target) = first.to_str().and_then(companion) else {
        return Ok(());
    };
    anyhow::ensure!(
        !has_features
            || crate::help::options(rest)
                .iter()
                .any(|arg| arg == "--help" || arg == "-h"),
        "--feature enables apply to spawn, not extensions; use pvisor help COMMAND for help"
    );
    if let Some((path, _)) = find(target.name)? {
        return execute(path, rest);
    }
    Ok(())
}

fn dispatch(name: &str, args: &[OsString]) -> anyhow::Result<()> {
    let (path, _) =
        find(name)?.ok_or_else(|| anyhow::anyhow!("pvisor-{name} companion is not installed"))?;
    execute(path, args)
}

fn execute(path: PathBuf, args: &[OsString]) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    anyhow::ensure!(
        path.parent() == Some(installation_directory()?.as_path()),
        "companion is outside the installation"
    );
    check_executable(&path)?;
    let mut command = std::process::Command::new(&path);

    Err(command.args(args).exec().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn companions_require_trusted_regular_executables() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("pvisor-replay");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        check_executable(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(check_executable(&path).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(check_executable(&path).is_err());
        let link = temporary.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(check_executable(&link).is_err());
        assert!(find("../escape").unwrap().is_none());
        assert!(find("status").unwrap().is_none());
        for name in ["service", "cache", "memory-pool"] {
            assert!(find(name).unwrap().is_none(), "{name} is not a companion");
        }
    }
}
