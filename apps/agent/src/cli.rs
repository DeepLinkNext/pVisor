use std::ffi::OsString;

#[derive(Debug, clap::Parser)]
#[command(
    name = "pvisor-agent",
    bin_name = "pvisor agent",
    version,
    about = "Run a native agent or delegate staged tasks to a host agent."
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Debug, clap::Subcommand)]
pub(crate) enum Command {
    /// Run the native Codex image with direct writes to the current project.
    #[command(
        after_help = "The VM mounts this project read-write and uses a separate login. Use -- before native options, including -- --help. For staged edits use pvisor agent delegate codex TASK."
    )]
    Codex {
        /// Arguments passed directly to Codex.
        #[arg(trailing_var_arg = true)]
        args: Vec<OsString>,
    },
    /// Use a host agent with staged VM operations and explicit writeback.
    #[command(subcommand)]
    Delegate(Delegate),
    /// Print the inferred demo image and cache location for pvisor onboard.
    #[command(hide = true)]
    ProjectImage,
}

#[derive(Debug, clap::Subcommand)]
pub(crate) enum Delegate {
    #[command(arg_required_else_help = true)]
    Codex(crate::delegate::Args),
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn host_codex_requires_a_staged_action() {
        let parse = |input: &str| {
            Cli::try_parse_from(
                ["pvisor-agent", "delegate", "codex"]
                    .into_iter()
                    .chain(input.split_whitespace()),
            )
        };
        for input in [
            "task",
            "--review",
            "--resume",
            "--history",
            "--image alpine task",
        ] {
            assert!(matches!(
                parse(input).unwrap().command,
                Command::Delegate(Delegate::Codex(_))
            ));
        }
        for input in ["", "--image alpine", "task --review", "--history --resume"] {
            assert!(parse(input).is_err(), "{input}");
        }
    }

    #[test]
    fn agent_entry_points_require_a_provider() {
        for input in [
            "codex task",
            "codex",
            "codex login --device-auth",
            "codex resume --last",
            "delegate codex --history",
        ] {
            Cli::try_parse_from(std::iter::once("pvisor-agent").chain(input.split_whitespace()))
                .unwrap();
        }
        for input in [
            "",
            "task",
            "unknown task",
            "--review",
            "--resume",
            "--history",
            "--image alpine codex task",
            "delegate",
        ] {
            assert!(
                Cli::try_parse_from(
                    std::iter::once("pvisor-agent").chain(input.split_whitespace())
                )
                .is_err(),
                "{input}"
            );
        }
    }
}
