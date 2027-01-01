//! Native agent images share the container runtime, not the host adapter.
use anyhow::{Context, ensure};
use std::{
    ffi::OsString,
    io::IsTerminal,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

#[derive(Debug, clap::Subcommand)]
pub(crate) enum Provider {
    /// Run the native Codex image with direct writes to the current project.
    #[command(
        after_help = "The VM mounts this project read-write and uses a separate login. Use -- before native options, including -- --help. For staged edits use pvisor codex TASK."
    )]
    Codex {
        /// Arguments passed directly to Codex.
        #[arg(trailing_var_arg = true)]
        args: Vec<OsString>,
    },
}

const IMAGE: &str = "pvisor-codex:0.164.0-1";
const DOCKERFILE: &str = r#"FROM node:22-alpine
RUN npm install -g --no-audit --no-fund @openai/codex@0.164.0 && codex --version
RUN apk add --no-cache git python3 bash ripgrep
ENTRYPOINT ["codex"]
"#;

fn prepare(exe: &Path) -> anyhow::Result<()> {
    if Command::new(exe)
        .args(["image", "inspect", IMAGE])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success()
    {
        return Ok(());
    }
    eprintln!("Building {IMAGE} for first use…");
    let context = tempfile::tempdir()?;
    std::fs::write(context.path().join("Dockerfile"), DOCKERFILE)?;
    let status = Command::new(exe)
        .args(["build", "-m", "1g", "-t", IMAGE])
        .arg(context.path())
        .stdout(std::io::stderr())
        .status()?;
    ensure!(status.success(), "Could not build {IMAGE}");
    Ok(())
}

pub(crate) fn launch(provider: Provider) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let cwd = std::env::current_dir()?;
    ensure!(
        std::env::home_dir().as_ref() != Some(&cwd),
        "Open a project directory instead of mounting your entire home"
    );
    let project = cwd.to_str().context("Use a UTF-8 project path")?;
    ensure!(
        project != "/" && !project.contains(':'),
        "Use a project directory without ':'"
    );
    let mut run = Command::new(&exe);
    run.args(["run", "--rm", "-i", "-m", "1g"]);
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        run.args(["-t", "-e", "TERM"]);
    }
    let workspace = format!("/workspace{project}");
    run.args(["-v", &format!("{project}:{workspace}:rw"), "-w", &workspace]);
    match provider {
        Provider::Codex { args } => {
            prepare(&exe)?;
            eprintln!("{IMAGE} · current directory mounted read-write · separate Codex login");
            run.args(["-v", "pvisor-codex-home:/root/.codex", IMAGE])
                .args(args);
        }
    }
    Err(run.exec()).context("Cannot launch the agent container")
}

#[cfg(test)]
mod tests {
    use crate::cli::{Cli, Command};
    use clap::Parser;

    #[test]
    fn native_codex_receives_literal_arguments() {
        for args in [
            vec![],
            vec!["--", "--version"],
            vec!["--", "--help"],
            vec!["exec", "--json", "a b", "--", "-h"],
            vec!["resume", "--last"],
        ] {
            let cli = Cli::try_parse_from(
                ["pvisor", "agent", "codex"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap();
            let Command::Agent(super::Provider::Codex { args: actual }) = cli.command else {
                panic!("expected native Codex");
            };
            assert_eq!(actual, args.strip_prefix(&["--"]).unwrap_or(&args));
        }
    }
}
