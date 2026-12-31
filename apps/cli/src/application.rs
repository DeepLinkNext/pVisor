use crate::api::{Application, CommandLine};

impl CommandLine for Application {
    fn run() -> anyhow::Result<()> {
        crate::cli::main()
    }
}
