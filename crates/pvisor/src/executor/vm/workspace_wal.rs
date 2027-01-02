//! Generation-private WAL storage. Only the owner projects a stopped writer's receipt.
use super::launcher::Filesystem;
use crate::image::oci::guest_index;
use anyhow::{Context, Result, ensure};
use pvisor_init::api::{GuestConfig, GuestValidation};
use pvisor_overlay_core::{OverlayCore, stage::lsm::LsmStage, sys};
use pvisor_vm::api::{RuntimeSupport, VmConfiguration, VmPlatform};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::{ffi::OsStr, fs, io, path::PathBuf};

const STORE: &str = "workspace-wal";

// Inspect names and sizes before hashing contents or creating any observations.
// Native binds retain live lookup and copy-up of inherited hard links.
fn eligible_tree(core: &OverlayCore) -> io::Result<bool> {
    let mut pending = vec![PathBuf::new()];
    let mut remaining = 64_u64 << 20;
    let mut names = 1;
    while let Some(path) = pending.pop() {
        let entry = core.metadata_resolved(&path)?;
        let meta = &entry.metadata;
        if path.to_str().is_none()
            || path.as_os_str().len() >= 4096
            || path.components().count() > 128
            || meta.mtime() < 0
            || meta.mode() & 0o4000 != 0
        {
            return Ok(false);
        }
        for key in sys::list_xattrs(&entry.resolved.path)? {
            if !meta.is_file() || !key.starts_with(b"user.") {
                return Ok(false);
            }
            let value = sys::get_xattr(&entry.resolved.path, OsStr::from_bytes(&key))?;
            if !guest_index::stage_xattr_supported(&key, value.len()) {
                return Ok(false);
            }
        }
        if meta.is_dir() {
            let children = core.directory_candidates(&path)?;
            names += children.len();
            if names > 65_536 {
                return Ok(false);
            }
            pending.extend(children.into_iter().map(|(name, _)| path.join(name)));
        } else if meta.is_file() {
            if meta.nlink() != 1 || meta.len() > remaining || meta.mode() & 0o2000 != 0 {
                return Ok(false);
            }
            remaining -= meta.len();
        } else if !meta.is_symlink() || fs::read_link(entry.resolved.path)?.to_str().is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn attach(
    vm: &mut impl VmConfiguration,
    root: &pvisor_vm::api::OverlayConfig,
    guest: &mut GuestConfig,
    filesystems: &[(String, Filesystem)],
) -> Result<Option<crate::StageRevision>> {
    let [(tag, Filesystem::Overlay(cfg))] = filesystems else {
        return Ok(None);
    };
    match crate::env::unicode(crate::env::runner::STAGE_BACKEND)?.as_deref() {
        None | Some("auto") => {}
        Some("native") => return Ok(None),
        Some(_) => anyhow::bail!("PVISOR_STAGE_BACKEND must be auto or native"),
    }
    if !VmPlatform::has_workspace_wal()
        || cfg.lower_dirs.len() != 1
        || cfg.apply_target.as_ref() != cfg.lower_dirs.first()
        || cfg.baseline_lower.is_some()
        || cfg.baseline_content_index.is_some()
        || !cfg.excluded_paths.is_empty()
        || !cfg.access_policy.same_rules(&Default::default())
        || crate::env::os("PVISOR_REQUIRE_ROOT_WAL").is_some_and(|v| v == "1")
        || crate::env::os("PVISOR_WAL_HANDOFF").is_some_and(|v| v == "1")
        || crate::env::os("PVISOR_DIAG_NATIVE_DIRECT_RING").is_some()
    {
        return Ok(None);
    }
    let mut next = guest.clone();
    let target = match (guest.workspace.as_ref(), guest.mounts.as_slice()) {
        (None, [mount])
            if tag == &mount.tag && !mount.read_only && !mount.initialize && !mount.source_file =>
        {
            next.mounts[0].tag = pvisor_init::api::WRITABLE_STAGE_TAG.into();
            &mount.target
        }
        (Some(target), []) if tag == super::supported::WORKSPACE_TAG => {
            next.mounts.push(pvisor_init::api::Mount {
                tag: pvisor_init::api::WRITABLE_STAGE_TAG.into(),
                target: target.clone(),
                read_only: false,
                initialize: false,
                source_file: false,
            });
            target
        }
        _ => return Ok(None),
    };
    if next.validate().is_err() {
        return Ok(None);
    }
    let image = OverlayCore::open_existing(
        root.lower_dirs.clone(),
        root.upper_dir.clone(),
        None,
        vec![],
        None,
    )?;
    for path in [
        target.strip_prefix("/")?,
        ".pvisor-lower".as_ref(),
        ".pvisor-wal".as_ref(),
    ] {
        if let Some(entry) = image.resolve_checked(path)?
            && (!fs::symlink_metadata(entry.path)?.is_dir()
                || !image.directory_candidates(path)?.is_empty())
        {
            return Ok(None);
        }
    }
    let work = cfg
        .work_dir
        .as_ref()
        .context("missing stage work directory")?;
    let journal = cfg.preimage_dir.as_ref().context("missing stage journal")?;
    if fs::read_dir(&cfg.upper_dir)?.next().is_some()
        || work.join(STORE).try_exists()?
        || pvisor_overlay_core::stage::policy(journal)?
            != pvisor_core::overlay::StageDurability::Checkpoint
        || pvisor_overlay_core::stage::recording(journal)?
            != pvisor_core::overlay::StageRecording::On
    {
        return Ok(None);
    }
    let core = OverlayCore::open_existing(
        cfg.lower_dirs.clone(),
        cfg.upper_dir.clone(),
        None,
        vec![],
        Some(journal.clone()),
    )?;
    match eligible_tree(&core) {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let scratch = tempfile::tempdir_in(work)?;
    let mut store = LsmStage::create_segmented(scratch.path())?;
    let genesis = store.head();
    let tree = match store.capture_tree(&core) {
        Ok(tree) => tree,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    let base = store.compact_range(genesis, tree)?;
    drop(store);
    core.sync_preimages()?;
    let directory = work.join(STORE);
    fs::rename(scratch.path(), &directory)?;
    fs::File::open(work)?.sync_all()?;
    let receipt = directory.join("receipt");
    let (pack, commit) = guest_index::writable_stage(&directory, base, base, move |tip| {
        pvisor_core::persistence::Persistence::atomic_write(
            &receipt,
            &serde_json::to_vec(&(base, tip))?,
            0o600,
        )
        .map_err(std::io::Error::other)
    })?;
    guest_index::install_stage(vm, pack, work, Some(commit))?;
    // A receipt is only a checkpoint. Require independent evidence that PID 1
    // drained the workspace before treating the latest checkpoint as final.
    let reported = directory.join("reported");
    vm.on_reported_exit(Box::new(move || {
        if let Err(error) = fs::File::create_new(reported) {
            log::error!("record workspace exit: {error}");
        }
    }))?;
    *guest = next;
    Ok(Some(base))
}

pub(crate) fn finish(
    record: &crate::ExecutionRecord,
    expected: crate::StageRevision,
) -> Result<()> {
    let overlay = record.overlay.as_ref().context("missing stage overlay")?;
    let directory = overlay.upper.work_dir.join(STORE);
    let (base, tip): (crate::StageRevision, _) = serde_json::from_slice(
        &fs::read(directory.join("receipt")).context("missing workspace WAL receipt")?,
    )?;
    ensure!(
        base == expected,
        "workspace baseline differs from boot receipt"
    );
    ensure!(
        directory
            .join("reported")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file()),
        "workspace final writeback was not confirmed"
    );
    let store = LsmStage::open(&directory, tip)?;
    ensure!(store.latest() == tip, "unacknowledged workspace revision");
    let pack = crate::StagePack::open(&directory, tip)?;
    let core = OverlayCore::open_existing(
        record.overlay_lowers.clone(),
        overlay.upper.upper_dir.clone(),
        None,
        vec![],
        Some(overlay.stage_dir.join("preimages")),
    )?;
    pack.project_upper(base, &core)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[rstest::rstest]
    #[case::ordinary("file", true)]
    #[case::inherited_alias("hardlink", false)]
    #[case::oversized("large", false)]
    #[case::binary_filename("bytes", false)]
    #[case::live_socket("socket", false)]
    fn bind_selection_preserves_native_cases(
        #[case] kind: &str,
        #[case] expected: bool,
    ) -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let lower = dir.path().join("lower");
        fs::create_dir(&lower)?;
        let path = lower.join("file");
        fs::write(&path, "a")?;
        match kind {
            "hardlink" => fs::hard_link(&path, lower.join("alias"))?,
            "large" => fs::File::create_new(lower.join("large"))?.set_len(64 << 20)?,
            "bytes" => fs::rename(&path, lower.join(std::ffi::OsStr::from_bytes(b"\xff")))?,
            "socket" => drop(std::os::unix::net::UnixListener::bind(
                lower.join("endpoint"),
            )?),
            "file" => {}
            _ => unreachable!(),
        }
        let core = OverlayCore::new(vec![lower], dir.path().join("upper"), None)?;
        assert_eq!(eligible_tree(&core)?, expected);
        Ok(())
    }
}
