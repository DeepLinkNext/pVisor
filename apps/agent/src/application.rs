use crate::api::{Application, CommandLine};

impl CommandLine for Application {
    #[cfg(unix)]
    fn run() -> anyhow::Result<i32> {
        use crate::cli::{Cli, Command, Delegate};
        use crate::installation::{check_executable, installation_directory};
        use clap::Parser;

        let cli = Cli::parse();
        let runtime = installation_directory()?.join("pvisor");
        check_executable(&runtime)?;
        match cli.command {
            Command::Codex { args } => crate::native::launch(&runtime, args),
            Command::Delegate(Delegate::Codex(args)) => crate::delegate::run(&runtime, args),
            Command::ProjectImage => crate::delegate::project_image(&runtime),
        }
    }

    #[cfg(not(unix))]
    fn run() -> anyhow::Result<i32> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "pvisor-agent is unsupported on this platform",
        )
        .into())
    }
}
