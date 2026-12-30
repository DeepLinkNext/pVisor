//! Session commands and shared selection and path rules.

macro_rules! run_log {
    ($($arg:tt)*) => {{
        pvisor::diagnostics::diagnostic(format_args!($($arg)*));
    }};
}

mod agent;
pub(crate) mod apply;
pub(crate) mod args;
pub(crate) mod checkpoint;
mod config;
pub(crate) mod exec;
pub(crate) mod execution;
pub(crate) mod export;
pub(crate) mod fork;
mod layout;
pub(crate) mod live_vm;
pub(crate) mod review;
mod safe;
pub(crate) mod spawn;
mod spec;
pub(crate) mod stage_source;
pub(crate) mod status;
mod trajectory;
mod values;

use pvisor::ExecutionRecord;
pub(crate) use pvisor::session_service::paths::canonical_candidate;
use pvisor::session_service::{ServiceContext, SessionSelection, SessionService};
use std::path::Path;

const DEFAULT_STORAGE: &str = ".pvisor/capture";

fn exit_code(state: pvisor_core::ExecutionState, code: Option<i32>) -> i32 {
    use pvisor_core::ExecutionState;
    match state {
        ExecutionState::Completed => code.unwrap_or(0),
        ExecutionState::Hibernated => 0,
        ExecutionState::Cancelled => 130,
        _ => code.filter(|code| *code != 0).unwrap_or(1),
    }
}

fn selected(
    context: &ServiceContext<'_>,
    selector: Option<&Path>,
    output_dir: &Path,
) -> anyhow::Result<ExecutionRecord> {
    SessionService::resolve(
        context,
        &SessionSelection {
            selector: selector.map(Path::to_owned),
            storage: output_dir.to_owned(),
        },
    )
}

#[cfg(test)]
mod test_support {
    use super::args::TaskArgs;
    use crate::cli::Cli;
    use clap::Parser;

    pub(super) fn preset_args(values: &[&str]) -> TaskArgs {
        let crate::cli::Command::Spawn(args) = Cli::try_parse_from(
            ["pvisor", "spawn"]
                .into_iter()
                .chain(values.iter().copied()),
        )
        .unwrap()
        .command
        else {
            unreachable!("expected spawn command")
        };
        *args
    }

    #[test]
    fn session_exit_codes_preserve_outcomes_and_supply_missing_codes() {
        use pvisor_core::ExecutionState::*;
        for (state, code, expected) in [
            (Completed, None, 0),
            (Completed, Some(17), 17),
            (Failed, None, 1),
            (Failed, Some(0), 1),
            (Failed, Some(42), 42),
            (Cancelled, Some(143), 130),
            (Hibernated, None, 0),
        ] {
            assert_eq!(super::exit_code(state, code), expected);
        }
    }
}
