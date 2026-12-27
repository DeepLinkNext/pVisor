//! Host request state and dispatch shared by the frontend and its owner.
use crate::session::{checkpoint, fork, review, spawn, status};
pub(crate) use protocol::SessionCommand;
use pvisor::session_service::ServiceContext;
pub(crate) use pvisor::session_service::paths::reject_guest_exposure;
use std::time::Duration;

pub(crate) mod daemon;
mod executable;
pub(crate) mod frontend;
#[cfg(any(target_os = "macos", test))]
mod macho;
pub(crate) mod owner;
pub(crate) mod process;
mod protocol;
mod signals;

const INTERNAL: &str = "--pvisor-internal-owner";
const INTERNAL_FD: i32 = 3;
const GRACE: Duration = Duration::from_secs(2);
// Allow the owner to drain storage and RAM cleanup after workload exit.
const FINALIZATION_GRACE: Duration = Duration::from_secs(45);

fn uid() -> u32 {
    unsafe { libc::geteuid() }
}

pub(crate) fn check_owner_executable() -> anyhow::Result<()> {
    executable::verified_executable().map(drop)
}

fn execute(
    rt: &tokio::runtime::Runtime,
    context: &ServiceContext<'_>,
    command: SessionCommand,
) -> anyhow::Result<i32> {
    if let Some(check) = context.check_cancelled {
        check()?;
    }
    match command {
        SessionCommand::Run(args) => return rt.block_on(spawn::run(*args)),
        SessionCommand::Fork(args) => return rt.block_on(fork::fork(context, args)),
        SessionCommand::Resume(args) => return rt.block_on(checkpoint::resume(context, args)),
        SessionCommand::Inspect(args) => return status::inspect(context, args),
        SessionCommand::Status(args) => status::status(context, args)?,
        SessionCommand::Kill(args) => status::kill(context, args)?,
        SessionCommand::Drop(args) => status::drop_overlay(context, args)?,
        SessionCommand::Review(args) => review::review(context, args)?,
        SessionCommand::Suspend(args) => rt.block_on(checkpoint::suspend(context, args))?,
        SessionCommand::Checkpoint(args) => rt.block_on(checkpoint::run(context, args))?,
    }
    Ok(0)
}
