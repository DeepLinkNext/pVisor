//! First-party companion commands installed alongside pvisor.
use crate::installation::{check_executable, installation_directory};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Companion {
    pub name: &'static str,
    pub description: &'static str,
}

const ROOT_COMMANDS: &[Companion] = &[
    Companion {
        name: "agent",
        description: "Run a native coding agent or delegate staged tasks",
    },
    Companion {
        name: "replay",
        description: "Replay an agent-native trajectory",
    },
];

fn companion(name: &str) -> Option<&'static Companion> {
    ROOT_COMMANDS.iter().find(|command| command.name == name)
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

// Nested help must remain a help request, never a provider invocation.
pub(crate) fn dispatch_if_installed(args: &[OsString]) -> anyhow::Result<()> {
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
        if target.name == "agent" {
            let mut help = vec!["help".into()];
            help.extend_from_slice(&rest[1..]);
            return dispatch(target.name, &help);
        }
        return Ok(());
    }
    let Some(target) = first.to_str().and_then(companion) else {
        return Ok(());
    };
    if target.name == "agent" {
        return dispatch(target.name, rest);
    }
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
        for name in ["cache", "memory-pool"] {
            assert!(find(name).unwrap().is_none(), "{name} is not a companion");
        }
    }
}
