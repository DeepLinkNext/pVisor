//! Project artifact export parsing and rendering; runtime owns validation and leases.
use clap::{ArgGroup, Args};
use pvisor::session_service::{ExportRequest, SessionSelection, SessionService};
use std::path::PathBuf;

pub(crate) const EXPORT_LONG_ABOUT: &str = "Export a stopped container's merged rootfs as tar to stdout or -o/--output FILE. Attached volume contents are excluded; existing files are not replaced. Live/staged rootfs export and unsupported special files fail explicitly.\n\nNative project results: --path or --all explicitly selects retained project changes without consuming the stage or applying anything. SOURCE defaults to last in the current workspace. This capability is Linux only; --output must name a new directory with an existing parent. Regular contents go into DIR/files; manifest.json records inventory, logical modes and deletions. Deletions are informational only, not an applied patch or a complete environment.\n\nProject-result export requires validated completion evidence and a retained stage. Live, unknown, applied or dropped stages are refused. Symlinks, special files, type replacements and opaque dependencies are unsupported for project results. Inspect manifest.json and deletions before accepting results.";

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("selection").args(["paths", "all"])))]
pub(crate) struct ExportArgs {
    /// Container name/ID for rootfs tar; with --path or --all, a staged source (default: last).
    #[arg(value_name = "SOURCE", required_unless_present = "selection")]
    selector: Option<PathBuf>,
    /// New tar file, or a new project export directory with --path or --all.
    #[arg(long, short = 'o', value_name = "PATH")]
    output: Option<PathBuf>,
    /// Task lookup storage, independent of the export destination.
    #[arg(long = "store", value_name = "DIR", default_value_os_t = pvisor::default_session_home(), hide_default_value = true, requires = "selection")]
    storage: PathBuf,
    /// Export this project-relative file or subtree. Repeatable.
    #[arg(long = "path", value_name = "PROJECT_RELATIVE", requires = "output")]
    paths: Vec<PathBuf>,
    /// Copy the selected files as saved in VERSION, including unchanged files.
    #[arg(long, requires = "selection", value_name = "VERSION")]
    at: Option<String>,
    /// Explicitly select all retained project changes, not the whole rootfs.
    #[arg(long, requires = "output")]
    all: bool,
    /// Print the runtime export response as JSON, without human guidance.
    #[arg(long, requires = "selection")]
    json: bool,
}

pub(crate) fn container(selector: &str, output: Option<PathBuf>) -> anyhow::Result<()> {
    let store = pvisor::docker::Store::discover()?;
    if let Some(output) = output {
        // Spool before publishing: source/admission errors never leave an
        // empty destination. Existing files are never silently replaced.
        let mut spool = tempfile::tempfile()?;
        store.export_rootfs(selector, &mut spool)?;
        use std::io::Seek;
        spool.rewind()?;
        let mut destination = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    anyhow::anyhow!("export destination {output:?} already exists; nothing was replaced. Choose a new file with --output")
                } else {
                    error.into()
                }
            })?;
        std::io::copy(&mut spool, &mut destination)?;
    } else {
        store.export_rootfs(selector, &mut std::io::stdout())?;
    }
    Ok(())
}

pub(crate) fn export(mut args: ExportArgs) -> anyhow::Result<()> {
    super::stage_source::take_version(&mut args.selector, &mut args.at)?;
    if !args.all && args.paths.is_empty() {
        anyhow::ensure!(
            args.at.is_none(),
            "workspace version export requires --path or --all and --output"
        );
        let selector = args
            .selector
            .as_ref()
            .and_then(|path| path.to_str())
            .ok_or_else(|| anyhow::anyhow!("rootfs export requires a container name or ID"))?;
        return container(selector, args.output);
    }
    let source = super::stage_source::resolve(
        args.selector.as_deref(),
        &args.storage,
        None,
        super::stage_source::MountHint::Unsupported("export"),
    )?;
    let target = (&source.record).into();
    let context = pvisor::session_service::ServiceContext {
        expected_target: Some(&target),
        ..Default::default()
    };
    let request = ExportRequest {
        session: SessionSelection {
            selector: Some(source.record.stage_dir()),
            storage: args.storage,
        },
        output: args
            .output
            .ok_or_else(|| anyhow::anyhow!("project export requires --output"))?,
        paths: args.paths,
        all: args.all,
    };
    let response = match &args.at {
        Some(version) => SessionService::export_version(&context, request, version)?,
        None => SessionService::export(&context, request)?,
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        println!("id: {}", response.session_id);
        println!(
            "outcome: {:?}, exit code: {}",
            response.state,
            response
                .exit_code
                .map_or_else(|| "unknown".to_owned(), |code| code.to_string())
        );
        if response.partial_results {
            println!(
                "Warning: partial results may remain from a failed, cancelled or nonzero-exit task. Export success does not mean task success."
            );
        }
        println!("project export: {}", response.destination.display());
        println!("project: {}", response.project_root.display());
        println!(
            "inventory: {} entries, {} deletions (manifest only)",
            response.entries.len(),
            response.deletions.len()
        );
        if let Some(version) = response.workspace_version {
            println!("Copied {version} into files/. The stage and project are unchanged.");
            return Ok(());
        }
        println!(
            "Nothing was automatically applied. Exported paths remain staged; environment changes were not accepted. This is not a complete patch or a rootfs archive."
        );
        println!(
            "Next: inspect manifest.json, files/ and the deletions. Review the stage again before accepting any paths with apply."
        );
        if let Some(hint) = source.container {
            let name = hint.argument;
            println!(
                "Export is a copy. Plain rm will refuse pending changes. Review all paths: pvisor review {name} --files"
            );
            if let Ok(Some(container @ pvisor::docker::Container::Staged(_))) =
                pvisor::docker::Store::find_existing_container(&name)
                && container.id() == response.session_id
            {
                println!(
                    "Finished? Confirm discarding ALL remaining changes and releasing the name: pvisor rm -i {name}"
                );
            }
            println!(
                "Without a terminal, review with --details and use its guarded drop --reviewed command before rm."
            );
        }
    }
    Ok(())
}
