use super::*;
use pvisor::docker::build::{self, ImageFormat};

/// Build from a Dockerfile with VM-isolated RUN steps.
#[derive(Debug, Args)]
pub(crate) struct Build {
    /// Local directory used as the build context.
    context: PathBuf,
    /// Build definition (default: PATH/Dockerfile, then PATH/Containerfile).
    #[arg(short = 'f', long = "file")]
    file: Option<PathBuf>,
    /// Replace the context's default ignore rules with this file.
    #[arg(long)]
    ignorefile: Option<PathBuf>,
    /// Media types for the published image manifest.
    #[arg(long, default_value = "oci", value_parser = ["oci", "docker"])]
    format: String,
    /// Name and optionally tag the resulting image; repeatable.
    #[arg(short = 't', long = "tag")]
    tags: Vec<String>,
    /// Explicit build-time variable; NAME forwards only that host variable.
    #[arg(long = "build-arg")]
    build_args: Vec<String>,
    /// Publish the specified stage.
    #[arg(long)]
    target: Option<String>,
    /// Native platform assertion; does not enable CPU emulation.
    #[arg(long)]
    platform: Option<String>,
    /// Always try to pull registry base images.
    #[arg(long)]
    pull: bool,
    /// Do not reuse RUN checkpoints; successful steps still refresh the cache.
    #[arg(long)]
    no_cache: bool,
    /// Only print the resulting image ID.
    #[arg(short = 'q', long)]
    quiet: bool,
    /// Export an OCI image-layout tar: type=oci,dest=PATH.
    #[arg(short = 'o', long)]
    output: Option<String>,
    /// Write the resulting configuration digest to this file.
    #[arg(long)]
    iidfile: Option<PathBuf>,
    /// RUN networking; default uses public IPv4 TCP/DNS, none omits the NIC.
    #[arg(long,default_value="default",value_parser=["default","none"])]
    network: String,
    /// Number of vCPUs per RUN VM.
    #[arg(long, default_value_t = 1)]
    cpus: u8,
    /// Total RAM per RUN VM, not a container cgroup limit.
    #[arg(short='m',long,default_value="512MiB",value_parser=memory)]
    memory: u32,
    /// Maximum seconds per RUN including VM startup.
    #[arg(long, default_value_t = 600)]
    timeout: u64,
    /// Plain step/log rendering; auto currently selects the same renderer.
    #[arg(long,default_value="auto",value_parser=["auto","plain"])]
    progress: String,
}

pub(super) fn run(args: Build) -> anyhow::Result<i32> {
    let (build_args, _) = environment(&args.build_args, &[])?;
    let output = args
        .output
        .map(|value| -> anyhow::Result<PathBuf> {
            let mut fields = BTreeMap::new();
            for item in value.split(',') {
                let (k, v) = item
                    .split_once('=')
                    .context("output requires type=oci,dest=PATH")?;
                ensure!(fields.insert(k, v).is_none(), "duplicate output option");
            }
            ensure!(
                fields.len() == 2 && fields.get("type") == Some(&"oci"),
                "only type=oci,dest=PATH output is supported"
            );
            Ok(fields
                .get("dest")
                .filter(|v| !v.is_empty())
                .context("missing output destination")?
                .into())
        })
        .transpose()?;
    let file = match args.file {
        Some(file) => file,
        None => {
            let dockerfile = args.context.join("Dockerfile");
            match dockerfile.symlink_metadata() {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    args.context.join("Containerfile")
                }
                _ => dockerfile,
            }
        }
    };
    let options = build::BuildOptions {
        file,
        context: args.context,
        tags: args.tags,
        build_args,
        target: args.target,
        platform: args.platform,
        pull: args.pull,
        no_cache: args.no_cache,
        cpus: args.cpus,
        memory_mib: args.memory,
        network: args.network != "none",
        timeout: Duration::from_secs(args.timeout),
        quiet: args.quiet,
        output,
    };
    let format = match args.format.as_str() {
        "docker" => ImageFormat::Docker,
        _ => ImageFormat::Oci,
    };
    let image = build::build_with_format(
        &Store::discover()?,
        &options,
        format,
        args.ignorefile.as_deref(),
    )?;
    if let Some(path) = args.iidfile {
        std::fs::write(path, format!("{}\n", image.id))?;
    }
    if args.quiet {
        println!("{}", image.id);
    } else {
        if format == ImageFormat::Docker {
            eprintln!("COMMIT {}", image.reference);
        }
        println!("Successfully built {}", image.id);
        for tag in options.tags {
            println!("Successfully tagged {tag}");
        }
    }
    Ok(0)
}
