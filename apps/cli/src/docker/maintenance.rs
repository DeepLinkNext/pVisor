//! Local image pool usage, reclamation and verification commands.
use super::*;
use pvisor::docker::PoolPruneOptions;

#[derive(Debug, Args)]
pub(crate) struct ImageOwners {
    /// Declare every legacy owner, including this home. Repeat for each absolute path.
    #[arg(long, value_name = "HOME", conflicts_with = "retire")]
    migrate: Vec<PathBuf>,
    /// Unregister an empty home using its listed device:inode identity.
    #[arg(long, value_name = "DEVICE:INODE")]
    retire: Option<String>,
    /// Attest the missing identity is permanently retired. Future GC can delete its data.
    #[arg(long, requires = "retire")]
    confirm_lost: bool,
    /// Apply the exact preview after stopping writers and checking all owners.
    #[arg(long, value_name = "TOKEN")]
    approve: Option<String>,
}

pub(super) fn owners(args: ImageOwners) -> anyhow::Result<i32> {
    let action = if let Some(identity) = args.retire {
        docker::PoolOwners::Retire {
            identity,
            confirm_lost: args.confirm_lost,
        }
    } else if !args.migrate.is_empty() {
        docker::PoolOwners::Migrate(args.migrate)
    } else {
        docker::PoolOwners::List
    };
    let plan = Store::discover()?.image_owners(action, args.approve.as_deref())?;
    writeln!(
        io::stdout().lock(),
        "{}",
        serde_json::to_string_pretty(&plan)?
    )?;
    Ok(0)
}

#[derive(Debug, Args)]
pub(crate) struct PruneImages {
    /// Delete all unreferenced revisions regardless of age. Requires quiescence.
    #[arg(long)]
    pub(super) all: bool,
    /// Keep unreferenced data younger than this duration, e.g. 24h.
    #[arg(long, value_name = "DURATION")]
    pub(super) until: Option<String>,
    /// Keep at most this much pool data, e.g. 20GB. Referenced data is never removed.
    #[arg(long, value_parser = builder::storage, value_name = "SIZE")]
    pub(super) keep_storage: Option<u64>,
    /// Report candidates without deleting anything.
    #[arg(long)]
    pub(super) dry_run: bool,
    /// Emit a machine-readable report.
    #[arg(long)]
    pub(super) json: bool,
    /// Do not prompt for confirmation.
    #[arg(short, long)]
    pub(super) force: bool,
}

#[derive(Debug, Args)]
pub(crate) struct DfImages {
    /// Emit a machine-readable report.
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct VerifyImages {
    /// Emit a machine-readable report.
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct StatsImages {
    /// Query this cache endpoint instead of reporting the local image store.
    #[arg(long, value_name = "ENDPOINT")]
    pub(super) endpoint: Option<String>,
    /// Emit the raw JSON snapshot.
    #[arg(long)]
    pub(super) json: bool,
}

fn confirm(action: &str) -> anyhow::Result<bool> {
    use std::io::IsTerminal;
    ensure!(
        io::stdin().is_terminal(),
        "{action} requires --force without an interactive terminal"
    );
    eprintln!("WARNING! This removes unreferenced local image data, imports and projections.");
    eprint!("Are you sure you want to continue? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

pub(super) fn prune(args: PruneImages) -> anyhow::Result<i32> {
    let until = args.until.as_deref().map(builder::age).transpose()?;
    if !args.dry_run && !args.force && !confirm("image prune")? {
        return Ok(0);
    }
    let report = Store::discover()?.prune_images(&PoolPruneOptions {
        all: args.all,
        until,
        keep_storage: args.keep_storage,
        dry_run: args.dry_run,
    })?;
    if args.json {
        println!("{}", serde_json::to_string(&report)?);
    } else if args.dry_run {
        println!(
            "Would reclaim from image pool: {}B\nSelected revisions: {}\nSelected objects: {}\nSelected heads: {}\nInterrupted imports and stale projections are not estimated.",
            report.bytes_removed,
            report.removed_revisions,
            report.removed_objects,
            report.removed_heads
        );
    } else {
        println!(
            "Reclaimed: {}B\nRemoved revisions: {}\nRemoved objects: {}\nRemoved heads: {}\nInterrupted imports: {}\nStale projections: {}",
            report.bytes_removed,
            report.removed_revisions,
            report.removed_objects,
            report.removed_heads,
            report.removed_staging,
            report.removed_projections
        );
    }
    if !args.json && report.over_quota {
        println!("Image pool exceeds --keep-storage after accounting for protected data.");
    }
    Ok(0)
}

pub(super) fn df(args: DfImages) -> anyhow::Result<i32> {
    let usage = Store::discover()?.pool_usage()?;
    if args.json {
        println!("{}", serde_json::to_string(&usage)?);
    } else {
        println!(
            "Format: {}\nRevisions: {}\nHeads: {}\nObjects: {}\nMetadata: {}B\nContent: {}B\nTotal: {}B\nProjection files: {}\nProjection bytes: {}B\nRoots: {}",
            usage.format.as_deref().unwrap_or("uninitialized"),
            usage.revisions,
            usage.heads,
            usage.objects,
            usage.metadata_bytes,
            usage.data_bytes,
            usage.total_bytes,
            usage.projection_files,
            usage.projection_bytes,
            usage.roots
        );
        if let Some(reason) = usage.roots_warning {
            eprintln!("Warning: incomplete image root count: {reason}");
        }
    }
    Ok(0)
}

pub(super) fn verify(args: VerifyImages) -> anyhow::Result<i32> {
    let report = Store::discover()?.verify_images()?;
    if args.json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!(
            "Verified revisions: {}\nVerified objects: {}\nVerified bytes: {}",
            report.revisions, report.objects, report.bytes
        );
    }
    Ok(0)
}

pub(super) fn stats(args: StatsImages) -> anyhow::Result<i32> {
    if let Some(endpoint) = args.endpoint {
        let token = std::env::var("PVISOR_CACHE_TOKEN").ok();
        let (response, _) = pvisor::cache::CacheClient::new(endpoint, token)?
            .request(pvisor::cache::Request::Stats)?;
        let pvisor::cache::Response::Stats { stats } = response else {
            anyhow::bail!("cache endpoint returned an unexpected response");
        };
        if args.json {
            println!("{stats}");
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::from_str::<serde_json::Value>(&stats)?)?
            );
        }
        return Ok(0);
    }
    // Server counters are process-local; without an endpoint report the local
    // store's durable usage, which is the useful fallback for daemonless runs.
    df(DfImages { json: args.json })
}
