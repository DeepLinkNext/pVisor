//! OCI pulls and immutable image publications.
use super::*;

/// Publish a lazy image to a directory, S3 or GCS.
#[derive(Debug, Args)]
#[command(
    after_help = "The JSON receipt contains source, image_handle, digest and platform.\nPass source to pull --from. OCI registry push is unsupported."
)]
pub(crate) struct Publish {
    /// Local image name or ID.
    image: String,
    /// Required destination (file:///, s3:// or gs://).
    #[arg(long, value_name = "URI")]
    to: String,
}

/// Pull an OCI image or import a pinned lazy image.
#[derive(Debug, Args)]
#[command(
    after_help = "Lazy images\n  Set SOURCE to the source URL in the image publish receipt. Keep the publication\n  available for on-demand file reads. A failed refresh keeps the old image."
)]
pub(crate) struct Pull {
    /// OCI reference or local name for the imported image.
    pub(super) image: String,
    /// Select the OCI platform; lazy imports retain the publication's platform.
    #[arg(long, value_parser = ["linux/amd64", "linux/arm64", "linux/arm64/v8"], conflicts_with = "from")]
    pub(super) platform: Option<String>,
    /// OCI registry username for authenticated pulls.
    #[arg(long, conflicts_with = "from", requires = "password_stdin")]
    pub(super) username: Option<String>,
    /// Read the OCI registry password from stdin.
    #[arg(long, requires = "username")]
    pub(super) password_stdin: bool,
    /// Import a fixed file:///, s3://, gs:// or HTTP(S) publication.
    #[arg(long, value_name = "SOURCE")]
    from: Option<String>,
    /// Replace an existing name when using --from.
    #[arg(long)]
    refresh: bool,
}

pub(super) fn publish(args: Publish) -> anyhow::Result<i32> {
    Store::validate_image_destination(&args.to)?;
    let receipt = Store::discover()?.push_image(&args.image, &args.to)?;
    println!("{}", serde_json::to_string(&receipt)?);
    Ok(0)
}

pub(super) fn pull(args: Pull) -> anyhow::Result<i32> {
    ensure!(
        !args.refresh || args.from.is_some(),
        "--refresh requires --from"
    );
    if let Some(source) = &args.from {
        Store::validate_image_source(source)?;
    }
    let mut store = Store::discover()?;
    let image = if let Some(source) = args.from {
        store.pull_image_repository(&args.image, &source, args.refresh)?
    } else {
        if let Some(username) = args.username {
            let mut secret = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut secret)
                .context("read registry password from stdin")?;
            store.set_registry_credentials(pvisor::docker::RegistryCredentials {
                username,
                password: secret.trim_end_matches(['\r', '\n']).to_string(),
            });
        } else {
            store.use_docker_config_credentials(&args.image)?;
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
