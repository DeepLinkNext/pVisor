use super::*;
use pvisor::docker::build::{self, ImageFormat};

/// Build from a Dockerfile with VM-isolated RUN steps.
#[derive(Debug, Args)]
pub(crate) struct Build {
    /// Local directory used as the build context.
    #[arg(value_name = "PATH")]
    context: PathBuf,
    /// Dockerfile path, or - for stdin (default: PATH/Dockerfile, then PATH/Containerfile).
    #[arg(short = 'f', long = "file")]
    file: Option<PathBuf>,
    /// Check local inputs and Dockerfile syntax without pulling, running or publishing.
    #[arg(long, conflicts_with_all = ["pull", "no_cache", "output", "iidfile"])]
    check: bool,
    /// Replace the context's default ignore rules with this file.
    #[arg(long)]
    ignorefile: Option<PathBuf>,
    /// Media types for the published image manifest.
    #[arg(long, default_value = "oci", value_parser = ["oci", "docker"])]
    format: String,
    /// Name and optionally tag the resulting image; repeatable.
    #[arg(short = 't', long = "tag", value_name = "NAME[:TAG]")]
    tags: Vec<String>,
    /// Explicit build-time variable; NAME forwards only that host variable.
    #[arg(long = "build-arg", value_name = "NAME[=VALUE]")]
    build_args: Vec<String>,
    /// Override a label on the final image (repeatable).
    #[arg(long = "label", value_name = "KEY[=VALUE]")]
    labels: Vec<String>,
    /// Grant a file to RUN --mount=type=secret (repeatable; never pass secret contents).
    #[arg(long = "secret", value_name = "id=NAME,src=FILE")]
    secrets: Vec<String>,
    /// Stop at this stage (name or zero-based index).
    #[arg(long, value_name = "STAGE")]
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
    /// Only print the image ID, or nothing on a successful --check.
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
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..))]
    cpus: u8,
    /// Total RAM per RUN VM, not a container cgroup limit.
    #[arg(short='m',long,default_value="512MiB",value_parser=memory)]
    memory: u32,
    /// Maximum seconds per RUN including VM startup.
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Plain step/log rendering; auto currently selects the same renderer.
    #[arg(long,default_value="auto",value_parser=["auto","plain"])]
    progress: String,
}

pub(super) fn arguments(values: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    for value in values {
        build::validate_arg_name(value.split_once('=').map_or(value.as_str(), |(key, _)| key))?;
    }
    let (args, _) = environment(values, &[])?;
    Ok(args)
}

fn secret_files(entries: &[String]) -> anyhow::Result<BTreeMap<String, PathBuf>> {
    let mut files = BTreeMap::new();
    for entry in entries {
        let mut id = None;
        let mut source = None;
        let mut file = false;
        for option in entry.split(',') {
            match option.split_once('=') {
                Some(("id", name)) if id.is_none() && !name.is_empty() => id = Some(name),
                Some(("src" | "source", path)) if source.is_none() && !path.is_empty() => {
                    source = Some(path)
                }
                Some(("type", "file")) if !file => file = true,
                _ => bail!("expected --secret id=NAME,src=FILE (file sources only)"),
            }
        }
        let id = id.context("--secret requires id=NAME")?;
        let source = source.context("--secret requires src=FILE")?;
        ensure!(
            files.insert(id.to_owned(), PathBuf::from(source)).is_none(),
            "duplicate build secret id"
        );
    }
    Ok(files)
}

pub(super) fn run(args: Build) -> anyhow::Result<i32> {
    let build_args = arguments(&args.build_args)?;
    let labels = query::labels(&args.labels)?;
    let secrets = secret_files(&args.secrets)?;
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
    let (file, inline) = match args.file {
        Some(file) if file == std::path::Path::new("-") => (
            PathBuf::from("<stdin>"),
            Some(build::read_definition(io::stdin().lock()).context("read Dockerfile from stdin")?),
        ),
        Some(file) => (file, None),
        None => (build::default_file(&args.context), None),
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
    if args.check {
        build::check_with_source(
            &options,
            args.ignorefile.as_deref(),
            inline.as_deref(),
            &secrets,
        )?;
        if !args.quiet {
            println!("{}: build check passed", options.file.display());
        }
        return Ok(0);
    }
    let format = match args.format.as_str() {
        "docker" => ImageFormat::Docker,
        _ => ImageFormat::Oci,
    };
    let image = build::build_with_source(
        &Store::discover()?,
        &options,
        format,
        args.ignorefile.as_deref(),
        inline.as_deref(),
        &labels,
        &secrets,
    )?;
    if let Some(path) = args.iidfile {
        std::fs::write(&path, format!("{}\n", image.id))
            .with_context(|| format!("built {}, but cannot write --iidfile {path:?}", image.id))?;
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
