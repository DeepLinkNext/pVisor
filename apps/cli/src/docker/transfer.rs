//! Ordinary image distribution and explicit compatibility transfers.
use super::*;
use crate::legacy_images::LegacyCatalog;

#[derive(Debug, Args)]
pub(crate) struct Publish {
    /// Local image name or ID.
    image: String,
    /// Required destination (file:///, s3:// or gs://).
    #[arg(long, value_name = "URI")]
    to: String,
}

impl From<Publish> for Push {
    fn from(value: Publish) -> Self {
        Self {
            image: value.image,
            to: Some(value.to),
            images_dir: None,
        }
    }
}

/// OCI push unsupported; --to opts into lazy image publication.
#[derive(Debug, Args)]
#[command(
    after_help = "The JSON receipt contains source, image_handle, digest and platform.\nPass source to pull --from. OCI registry push is unsupported."
)]
pub(crate) struct Push {
    /// Local image name, ID or prepared template name.
    image: String,
    /// Required destination (file:///, s3:// or gs://).
    #[arg(long, value_name = "URI")]
    to: Option<String>,
    /// Compatibility: export an existing legacy record rather than an ordinary image.
    #[arg(long)]
    images_dir: Option<PathBuf>,
}

/// Pull an OCI image or import a pinned lazy image.
#[derive(Debug, Args)]
#[command(
    after_help = "Lazy images\n  Set SOURCE to the source URL in the push receipt. Keep the publication\n  available for on-demand file reads. A failed refresh keeps the old image."
)]
pub(crate) struct Pull {
    /// OCI reference or local name for the imported image.
    pub(super) image: String,
    /// Select the OCI platform; lazy imports retain the publication's platform.
    #[arg(long, value_parser = ["linux/amd64", "linux/arm64", "linux/arm64/v8"], conflicts_with_all = ["from", "images_dir"])]
    pub(super) platform: Option<String>,
    /// OCI registry username for authenticated pulls.
    #[arg(long, conflicts_with_all = ["from", "images_dir"])]
    pub(super) username: Option<String>,
    /// OCI registry password. Prefer --password-stdin to keep it out of argv.
    #[arg(long, requires = "username")]
    password: Option<String>,
    /// Read the OCI registry password from stdin.
    #[arg(long, requires = "username", conflicts_with = "password")]
    pub(super) password_stdin: bool,
    /// Import a fixed file:///, s3://, gs:// or HTTP(S) publication.
    #[arg(long, value_name = "SOURCE")]
    from: Option<String>,
    /// Replace an existing name when using --from or --images-dir.
    #[arg(long)]
    refresh: bool,
    /// Compatibility: import a legacy record; without --from use its configured sources.
    #[arg(long)]
    images_dir: Option<PathBuf>,
}

pub(super) fn publish(args: Push) -> anyhow::Result<i32> {
    let destination = args
        .to
        .context("OCI registry push is not implemented; lazy images require pvisor image publish IMAGE --to URI")?;
    Store::validate_image_destination(&destination)?;
    let receipt = if let Some(images) = args.images_dir {
        LegacyCatalog::new(images).push(&args.image, &destination)?
    } else {
        Store::discover()?.push_image(&args.image, &destination)?
    };
    println!("{}", serde_json::to_string(&receipt)?);
    Ok(0)
}

pub(super) fn pull(args: Pull) -> anyhow::Result<i32> {
    ensure!(
        !args.refresh || args.from.is_some() || args.images_dir.is_some(),
        "--refresh requires --from or --images-dir"
    );
    if let Some(source) = &args.from {
        Store::validate_image_source(source)?;
    }
    if let Some(images) = args.images_dir {
        let image =
            LegacyCatalog::new(images).pull(&args.image, args.from.as_deref(), args.refresh)?;
        println!(
            "{}",
            serde_json::json!({
                "image": args.image, "source": image.cache.repository, "mirrors": image.cache.mirrors,
            })
        );
        return Ok(0);
    }
    let mut store = Store::discover()?;
    let image = if let Some(source) = args.from {
        store.pull_image_repository(&args.image, &source, args.refresh)?
    } else {
        if args.username.is_none() {
            store.use_docker_config_credentials(&args.image)?;
        }
        if let Some(username) = args.username {
            let password = if args.password_stdin {
                let mut secret = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut secret)
                    .context("read registry password from stdin")?;
                secret.trim_end_matches(['\r', '\n']).to_string()
            } else {
                args.password
                    .context("registry --username needs --password or --password-stdin")?
            };
            store.set_registry_credentials(pvisor::docker::RegistryCredentials {
                username,
                password,
            });
        }
        let mut display = progress::PullDisplay::new(&args.image);
        let mut progress = |event| display.update(event);
        match args.platform {
            Some(platform) => {
                store.pull_for_platform_with_progress(&args.image, &platform, &mut progress)?
            }
            None => store.pull_with_progress(&args.image, &mut progress)?,
        }
    };
    println!("Digest: {}\n{}", image.digest, image.reference);
    Ok(0)
}
