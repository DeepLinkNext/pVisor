use pvisor_agent::api::{Application, CommandLine};

fn main() -> anyhow::Result<()> {
    std::process::exit(Application::run()?)
}
