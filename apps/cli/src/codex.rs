use anyhow::Context;
use std::process::Command;

#[derive(Debug, clap::Args)]
#[command(
    about = "Open native Codex in a VM, or give host Codex a staged task.",
    after_help = "No arguments: same as pvisor agent codex. Direct project writes and separate login.\nWith a task or review options: staged edits via host Codex and Node.js 22.19+."
)]
pub(crate) struct Args {
    /// Task for Codex. Only your explicit confirmation writes changes back.
    #[arg(group = "action")]
    task: Option<String>,
    /// Override the VM image inferred from project manifests.
    #[arg(long, requires = "action")]
    image: Option<String>,
    /// Review retained edits for this project, optionally by short task ID.
    #[arg(long, group = "action", num_args = 0..=1, default_missing_value = "")]
    review: Option<String>,
    /// Continue a saved conversation, optionally by short conversation ID.
    #[arg(long, group = "action", num_args = 0..=1, default_missing_value = "")]
    resume: Option<String>,
    /// List retained revisions, including earlier versions of a task.
    #[arg(long, group = "action")]
    history: bool,
}

impl Args {
    pub(crate) fn interactive(&self) -> bool {
        self.task.is_none() && self.review.is_none() && self.resume.is_none() && !self.history
    }
}

fn adapter() -> anyhow::Result<(tempfile::TempDir, Command)> {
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
        "paths.mjs",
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
    Ok((dir, node))
}

#[derive(serde::Deserialize)]
pub(crate) struct DemoImage {
    pub(crate) image: String,
    pub(crate) store: Option<std::path::PathBuf>,
}

pub(crate) fn project_image() -> anyhow::Result<Option<DemoImage>> {
    let (_dir, mut node) = adapter()?;
    let result = match node
        .arg("--onboard")
        .stderr(std::process::Stdio::inherit())
        .output()
    {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("Node.js not found. Using the standalone Alpine demo.");
            return Ok(None);
        }
        result => result?,
    };
    anyhow::ensure!(
        result.status.success(),
        "Project setup failed. Try pvisor onboard --demo for the standalone demo."
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

pub(crate) fn run(args: Args) -> anyhow::Result<i32> {
    let (_dir, mut node) = adapter()?;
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
