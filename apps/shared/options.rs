//! Option presentation and exit codes common to the installed commands.
use clap::error::{ContextKind, ContextValue, ErrorKind};

#[cfg(unix)]
pub(crate) fn init_output() {
    if std::env::var_os("RUST_LOG").is_some() {
        let _ = env_logger::try_init();
    }
    pvisor::cache::progress::init_output(None);
    pvisor::diagnostics::init(None);
}

pub(crate) fn sorted(command: clap::Command) -> clap::Command {
    let mut names: Vec<_> = command
        .get_arguments()
        .filter_map(|arg| arg.get_long().map(str::to_owned))
        .collect();
    names.sort_unstable();
    command.mut_args(|arg| {
        match arg
            .get_long()
            .and_then(|long| names.binary_search_by(|s| s.as_str().cmp(long)).ok())
        {
            Some(order) => arg.display_order(order),
            None => arg,
        }
    })
}

pub(crate) fn unknown_option(error: &clap::Error) -> bool {
    matches!(error.kind(), ErrorKind::UnknownArgument | ErrorKind::InvalidSubcommand)
        && [ContextKind::InvalidArg, ContextKind::InvalidSubcommand].iter().any(|key| {
            matches!(error.get(*key), Some(ContextValue::String(arg)) if arg.starts_with('-') && arg != "-")
        })
}

pub(crate) fn exit(error: clap::Error) -> ! {
    if unknown_option(&error) {
        let _ = error.print();
        std::process::exit(125);
    }
    error.exit()
}
