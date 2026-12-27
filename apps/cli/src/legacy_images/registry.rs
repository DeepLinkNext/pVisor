//! Command-line adapter for prepared-catalog registry configuration.
use super::{LegacyCatalog, catalog::RegistryUpdate};
use clap::{Args, Subcommand};
use pvisor::docker::ImageRegistry;
use std::path::PathBuf;

#[derive(Debug, Args)]
pub(crate) struct Registry {
    /// Explicit legacy catalog to migrate; ordinary images do not use this configuration.
    #[arg(long, global = true)]
    images_dir: Option<PathBuf>,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Debug, Subcommand)]
#[command(
    next_display_order = None,
    subcommand_help_heading = "Available Commands",
    help_template = crate::cli::COMMAND_HELP
)]
enum Action {
    /// Append a trusted registry. Earlier entries have higher priority.
    Add {
        name: String,
        location: String,
        /// Supply immutable bytes only; never resolve mutable names through this CDN.
        #[arg(long)]
        download_only: bool,
    },
    /// Print ordered configuration without starting any service.
    List,
    /// Remove a registry from future resolutions; existing images remain pinned.
    Remove { name: String },
    /// Move a registry to a one-based priority position.
    Move { name: String, position: usize },
}

impl Registry {
    pub(crate) fn run(self) -> anyhow::Result<()> {
        let catalog = LegacyCatalog::new(self.images_dir.ok_or_else(|| anyhow::anyhow!(
            "image registry is only for legacy transfers; specify --images-dir DIR or use pvisor image pull IMAGE --from SOURCE"
        ))?);
        let registries = match self.action.unwrap_or(Action::List) {
            Action::List => catalog.registries()?,
            Action::Add {
                name,
                location,
                download_only,
            } => catalog.update_registries(RegistryUpdate::Add(ImageRegistry {
                name,
                location,
                resolve: !download_only,
            }))?,
            Action::Remove { name } => catalog.update_registries(RegistryUpdate::Remove(name))?,
            Action::Move { name, position } => {
                catalog.update_registries(RegistryUpdate::Move { name, position })?
            }
        };
        println!(
            "{}",
            serde_json::json!({"version": 1, "registries": registries})
        );
        Ok(())
    }
}
