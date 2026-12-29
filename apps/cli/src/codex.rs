use anyhow::Context;
use std::process::Command;

#[derive(Debug, clap::Args)]
#[command(
    about = "Run host Codex read-only with offline VM tasks. Requires Node.js 22.19+ and codex login.",
    after_help = "Example: pvisor codex \"Fix the failing tests\"\nUse pvisor codex --resume to continue a conversation or --review to inspect staged edits. The host may pull the image."
)]
pub(crate) struct Args {
    /// Task for Codex. Only your explicit confirmation writes changes back.
    #[arg(required_unless_present_any = ["review", "resume", "history"], conflicts_with_all = ["review", "resume", "history"])]
    task: Option<String>,
    /// Override the VM image inferred from project manifests.
    #[arg(long)]
    image: Option<String>,
    /// Review retained edits for this project, optionally by short task ID.
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    review: Option<String>,
    /// Continue a saved conversation, optionally by short conversation ID.
    #[arg(long, num_args = 0..=1, default_missing_value = "", conflicts_with_all = ["review", "history"])]
    resume: Option<String>,
    /// List retained revisions, including earlier versions of a task.
    #[arg(long, conflicts_with = "review")]
    history: bool,
}

pub(crate) fn run(args: Args) -> anyhow::Result<i32> {
    let dir = tempfile::Builder::new().prefix("pvisor-codex-").tempdir()?;
    // Ship the matching adapter with the CLI, independent of cwd and npm.
    macro_rules! unpack {
        ($($file:literal),+) => {
            $(std::fs::write(dir.path().join($file), include_bytes!(concat!("../../../plugins/", $file)))?;)+
        };
    }
    unpack!(
        "codex.mjs",
        "codex-session.mjs",
        "codex-review.mjs",
        "file-review.mjs",
        "mcp.mjs",
        "package.json",
        "backend.mjs",
        "tools.mjs",
        "execution.mjs",
        "runtime.mjs",
        "environment.mjs",
        "presentation.mjs",
        "review.mjs",
        "fanout.mjs"
    );
    let mut node = Command::new("node");
    node.arg(dir.path().join("codex.mjs")).env(
        "PVISOR_PLUGIN_BINARY",
        std::env::current_exe()?.canonicalize()?,
    );
    if let Some(image) = args.image {
        node.arg("--image").arg(image);
    }
    if let Some(id) = args.resume {
        node.arg("--resume").arg(id);
    } else if args.history {
        node.arg("--history");
    } else if let Some(id) = args.review {
        node.arg("--review").arg(id);
    } else if let Some(task) = args.task {
        node.arg("--").arg(task);
    }
    let status = node
        .status()
        .context("Cannot start Node.js. Install Node.js 22.19+ and sign in with codex login")?;
    Ok(status.code().unwrap_or(1))
}
