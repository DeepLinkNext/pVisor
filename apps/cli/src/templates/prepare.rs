//! Operator-side preparation: publish a pinned compressed template, never pull
//! or unpack a registry image on the sandbox creation path.
use super::{DEFAULT_IMAGES, E2bTemplate, PreparedCatalog, PreparedImage};
use anyhow::ensure;
use clap::Args;
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

#[derive(Debug, Args)]
pub(crate) struct PrepareImage {
    /// Local image key used by OpenSandbox/E2B create requests (not a registry URI).
    #[arg(long)]
    name: String,
    /// Registry base image, preferably pinned by sha256 manifest digest.
    /// Private registries use `DOCKER_CONFIG` or `$HOME/.docker/config.json`.
    #[arg(long)]
    image: String,
    /// Prepare the native E2B profile instead of OpenSandbox.
    #[arg(long)]
    e2b: bool,
    /// E2B template CPU quota, charged to the whole native process tree.
    #[arg(long, default_value_t = 1000)]
    cpu_millis: u64,
    /// E2B template memory in MiB, including host overhead.
    #[arg(long, default_value_t = 512)]
    memory_mib: u64,
    /// Directory containing prepared manifests and the shared compressed store.
    #[arg(long, default_value = DEFAULT_IMAGES)]
    images_dir: PathBuf,
    /// Dynamic host firmware directory; omitted for the packaged static daemon.
    #[arg(long)]
    library_dir: Option<PathBuf>,
}
impl PrepareImage {
    pub(crate) fn run(self) -> anyhow::Result<()> {
        pvisor::docker::Store::validate_image_key(&self.name)?;
        ensure!(
            !self.image.contains(['\n', '\r', '\0']) && !self.image.contains(char::is_whitespace),
            "invalid base image reference"
        );
        let e2b = self.e2b.then(|| E2bTemplate {
            cpu_millis: self.cpu_millis,
            memory_bytes: self.memory_mib.checked_mul(1024 * 1024).unwrap_or(0),
            envd_version: "0.10.2".into(),
        });
        if let Some(profile) = &e2b {
            profile.validate()?;
        }
        PreparedCatalog::new(self.images_dir).prepare(&self.name, |store_root| {
            let mut store = pvisor::docker::Store::open(store_root.clone())?;
            store.use_docker_config_credentials(&self.image)?;
            let context = tempfile::tempdir()?;
            let dockerfile = context.path().join("Dockerfile");
            fs::write(
                &dockerfile,
                format!(
                    "FROM {}\nENTRYPOINT []\nCMD [\"/bin/sleep\",\"infinity\"]\n",
                    self.image
                ),
            )?;
            let image = pvisor::docker::build::build(
                &store,
                &pvisor::docker::build::BuildOptions {
                    context: context.path().into(),
                    file: dockerfile,
                    tags: vec![],
                    build_args: BTreeMap::new(),
                    target: None,
                    platform: Some("linux/amd64".into()),
                    pull: false,
                    no_cache: false,
                    cpus: 1,
                    memory_mib: 512,
                    network: false,
                    timeout: Duration::from_secs(300),
                    quiet: true,
                    output: None,
                },
            )?;
            // Prepared images are rooted by templates, not by the store's Docker
            // catalog. Remove build inputs and outputs so they cannot pin old
            // revisions or become dangling after maintenance.
            for entry in store.images()? {
                store.rmi(&entry.reference, true)?;
            }
            Ok(PreparedImage {
                rootfs: store_root,
                entrypoint: vec![],
                cmd: vec!["/bin/sleep".into(), "infinity".into()],
                env: image.env.clone(),
                library_dir: self.library_dir.map(|p| p.canonicalize()).transpose()?,
                e2b: e2b.clone(),
                pooled_image: image,
                native_opensandbox: false,
                native_e2b: false,
                native_guest: true,
            })
        })?;
        println!("{}", self.name);
        Ok(())
    }
}
