//! One fact journal shared by Run and Gateway producers.
use anyhow::{Context, ensure};
use pvisor::{GatewayMode, OverlayNetMode, SessionConfig};
use pvisor_journal::api::{Journal, JournalStore};
use std::path::Path;

pub(super) fn open(config: &SessionConfig, storage: &Path) -> anyhow::Result<Journal> {
    let destination = match &config.record.destination {
        Some(path) => {
            ensure!(
                !path.to_string_lossy().contains("://"),
                "--record-destination only accepts a local path; remote URIs are unsupported"
            );
            path.clone()
        }
        None if config.gateway.mode == GatewayMode::Capture
            || config.overlaynet.mode == OverlayNetMode::Proxy =>
        {
            storage.join(".capture")
        }
        None => return Ok(Journal::memory()),
    };
    let path = if destination.extension().is_some() {
        destination
    } else {
        destination.join("events.trace.jsonl")
    };
    Journal::open(&path)
        .with_context(|| format!("open trace journal destination {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_selection_and_destination_shape() {
        let root = tempfile::tempdir().unwrap();
        let mut config = SessionConfig::default();
        drop(open(&config, root.path()).unwrap());
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
        config.overlaynet.mode = OverlayNetMode::Proxy;
        drop(open(&config, root.path()).unwrap());
        assert!(root.path().join(".capture/events.trace.jsonl").is_file());
        config.record.destination = Some(root.path().join("explicit.jsonl"));
        drop(open(&config, root.path()).unwrap());
        assert!(root.path().join("explicit.jsonl").is_file());
        config.record.destination = Some("https://invalid.example/trace".into());
        assert!(open(&config, root.path()).is_err());
    }
}
