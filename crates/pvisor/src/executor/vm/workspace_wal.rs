//! Generation-private WAL storage. Baseline and tip identify the guest delta,
//! not a user approval. Only the owner projects it into a private upper.
use super::launcher::Filesystem;
use crate::execution_inputs::ImageStorage;
use crate::image::oci::guest_index;
use anyhow::{Context, Result, ensure};
use pvisor_init::api::{GuestConfig, GuestValidation};
use pvisor_overlay_core::{OverlayCore, stage::lsm::LsmStage, sys};
use pvisor_vm::api::VmConfiguration;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::{ffi::OsStr, fs, io, path::PathBuf};

const STORE: &str = "workspace-wal";

pub(crate) fn check_source(
    path: &std::path::Path,
) -> Result<crate::session_service::WorkspaceScan> {
    let source = path.canonicalize()?;
    ensure!(
        source.is_dir() && source.parent().is_some(),
        "expected a non-root project directory"
    );
    let upper = tempfile::tempdir()?;
    let core = OverlayCore::open_existing(vec![source], upper.path().into(), None, vec![], None)?;
    let mut scan = crate::session_service::WorkspaceScan::default();
    let mut sizes = std::collections::BTreeMap::<String, u64>::new();
    scan.blocker = scan_tree(
        &core,
        |path, meta| {
            scan.entries += 1;
            if meta.is_file() {
                scan.files += 1;
                scan.bytes = scan.bytes.saturating_add(meta.len());
                if let Some(part) = path.iter().next() {
                    let bytes = sizes
                        .entry(part.to_string_lossy().into_owned())
                        .or_default();
                    *bytes = bytes.saturating_add(meta.len());
                }
            }
        },
        true,
    )?
    .map(String::from);
    scan.complete = scan.blocker.is_none() || scan.blocker.as_deref() == Some(SIZE_BLOCKER);
    scan.largest = sizes.into_iter().collect();
    scan.largest
        .sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    scan.largest.truncate(5);
    Ok(scan)
}

const SIZE_BLOCKER: &str = "workspace exceeds 64 MiB of regular files";

// Inspect names and sizes before hashing contents or creating any observations.
// Native binds retain live lookup and copy-up of inherited hard links.
fn tree_blocker(core: &OverlayCore) -> io::Result<Option<&'static str>> {
    scan_tree(core, |_, _| {}, false)
}

fn scan_tree(
    core: &OverlayCore,
    mut visit: impl FnMut(&std::path::Path, &fs::Metadata),
    count_oversize: bool,
) -> io::Result<Option<&'static str>> {
    let mut oversized = false;
    let mut pending = vec![PathBuf::new()];
    let mut remaining = 64_u64 << 20;
    let mut names = 1;
    while let Some(path) = pending.pop() {
        let entry = core.metadata_resolved(&path)?;
        let meta = &entry.metadata;
        visit(&path, meta);
        if path.to_str().is_none()
            || path.as_os_str().len() >= 4096
            || path.components().count() > 128
            || meta.mtime() < 0
            || meta.mode() & 0o4000 != 0
        {
            return Ok(Some("unsupported path, timestamp or setuid mode"));
        }
        for key in sys::list_xattrs(&entry.resolved.path)? {
            if !meta.is_file() || !key.starts_with(b"user.") {
                return Ok(Some("unsupported extended attributes"));
            }
            let value = sys::get_xattr(&entry.resolved.path, OsStr::from_bytes(&key))?;
            if !guest_index::stage_xattr_supported(&key, value.len()) {
                return Ok(Some("unsupported extended attributes"));
            }
        }
        if meta.is_dir() {
            let children = core.directory_candidates(&path)?;
            names += children.len();
            if names > 65_536 {
                return Ok(Some("workspace exceeds 65,536 entries"));
            }
            pending.extend(children.into_iter().map(|(name, _)| path.join(name)));
        } else if meta.is_file() {
            if meta.nlink() != 1 {
                return Ok(Some("workspace contains inherited hard links"));
            }
            if meta.len() > remaining {
                if !count_oversize {
                    return Ok(Some(SIZE_BLOCKER));
                }
                oversized = true;
            }
            if meta.mode() & 0o2000 != 0 {
                return Ok(Some("unsupported setgid file"));
            }
            remaining = remaining.saturating_sub(meta.len());
        } else if !meta.is_symlink() || fs::read_link(entry.resolved.path)?.to_str().is_none() {
            return Ok(Some("unsupported special file or symlink target"));
        }
    }
    Ok(oversized.then_some(SIZE_BLOCKER))
}

pub(super) fn attach(
    vm: &mut impl VmConfiguration,
    root: &pvisor_vm::api::OverlayConfig,
    guest: &mut GuestConfig,
    filesystems: &[(String, Filesystem)],
    seeded: bool,
) -> Result<ImageStorage> {
    let native = |reason: &str| Ok(ImageStorage::NativeReason(reason.to_owned()));
    let [(tag, Filesystem::Overlay(cfg))] = filesystems else {
        return native("workspace WAL requires a single staged directory");
    };
    match crate::env::unicode(crate::env::runner::STAGE_BACKEND)?.as_deref() {
        None | Some("auto") => {}
        Some("native") => return native("PVISOR_STAGE_BACKEND=native"),
        Some(_) => anyhow::bail!("PVISOR_STAGE_BACKEND must be auto or native"),
    }
    if !vm.can_attach_workspace_wal() {
        return native("kernel or VM device profile does not support workspace WAL");
    }
    if cfg.lower_dirs.len() != 1
        || cfg.apply_target.as_ref() != cfg.lower_dirs.first()
        || cfg.baseline_lower.is_some()
        || cfg.baseline_content_index.is_some()
        || !cfg.excluded_paths.is_empty()
        || !cfg.access_policy.same_rules(&Default::default())
    {
        return native("unsupported lower layout, baseline, exclusions or access policy");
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
        _ => return native("unsupported workspace mount layout"),
    };
    if next.validate().is_err() {
        return native("guest mount configuration is incompatible with workspace WAL");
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
            return native("workspace mountpoint or reserved WAL path is occupied");
        }
    }
    let work = cfg
        .work_dir
        .as_ref()
        .context("missing stage work directory")?;
    let journal = cfg.preimage_dir.as_ref().context("missing stage journal")?;
    if fs::read_dir(&cfg.upper_dir)?.next().is_some()
        || (!seeded && work.join(STORE).try_exists()?)
        || pvisor_overlay_core::stage::policy(journal)?
            != pvisor_core::overlay::StageDurability::Checkpoint
        || pvisor_overlay_core::stage::recording(journal)?
            != pvisor_core::overlay::StageRecording::On
    {
        return native("workspace WAL requires an empty stage with checkpoint recording");
    }
    let directory = work.join(STORE);
    let base = if seeded {
        let seed = crate::runtime::completion::read_file(&directory.join("base"))?;
        serde_json::from_slice(&seed)?
    } else {
        let core = OverlayCore::open_existing(
            cfg.lower_dirs.clone(),
            cfg.upper_dir.clone(),
            None,
            vec![],
            Some(journal.clone()),
        )?;
        match tree_blocker(&core) {
            Ok(None) => {}
            Ok(Some(reason)) => return native(reason),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                return native("workspace scan denied");
            }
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
                return native("workspace capture unsupported or denied");
            }
            Err(e) => return Err(e.into()),
        };
        let base = store.compact_range(genesis, tree)?;
        drop(store);
        core.sync_preimages()?;
        fs::rename(scratch.path(), &directory)?;
        fs::File::open(work)?.sync_all()?;
        base
    };
    if guest.workspace.is_none() {
        pvisor_overlay_core::stage::freeze_observations(
            journal,
            &directory.join("launch-observations"),
        )?;
    }
    next.env.insert(
        "PVISOR_SAVE_MOUNT".into(),
        target.to_str().context("invalid workspace path")?.into(),
    );
    guest_saves(vm, &directory, base)?;
    let receipt = directory.join("receipt");
    // Publications share a fixed parent. Only successful receipt writes belong
    // to this execution's timeline, not every commit recovered from the WAL.
    let published = std::sync::Arc::new(std::sync::Mutex::new(vec![base]));
    let timeline = published.clone();
    let (pack, commit) = guest_index::writable_stage(&directory, base, base, move |tip| {
        pvisor_core::persistence::Persistence::atomic_write(
            &receipt,
            &serde_json::to_vec(&(base, tip))?,
            0o600,
        )
        .map_err(std::io::Error::other)?;
        timeline.lock().unwrap().push(tip);
        Ok(())
    })?;
    guest_index::install_stage(vm, pack, work, Some(commit))?;
    // A checkpoint can precede the last write. Require the VMM's confirmed
    // guest report independently of the workload's numeric exit code.
    let reported = directory.join("reported");
    vm.on_reported_exit(Box::new(move || {
        if let Err(error) = pvisor_core::persistence::Persistence::atomic_write(
            &reported,
            &serde_json::to_vec(&*published.lock().unwrap()).unwrap(),
            0o600,
        ) {
            log::error!("record workspace exit: {error}");
        }
    }))?;
    *guest = next;
    Ok(ImageStorage::WorkspaceWal(base))
}

fn guest_saves(
    vm: &mut impl VmConfiguration,
    directory: &std::path::Path,
    base: crate::StageRevision,
) -> Result<()> {
    use std::io::{Read, Write};
    use std::os::{fd::AsRawFd, unix::net::UnixListener};
    use std::time::Duration;
    let directory = directory.to_owned();
    let root = fs::File::open(&directory)?;
    // Generation paths exceed sockaddr_un. Keep the directory descriptor pinned.
    let socket = PathBuf::from(format!("/proc/self/fd/{}/save.sock", root.as_raw_fd()));
    let listener = UnixListener::bind(&socket)?;
    vm.vsock_port(pvisor_init::api::WORKSPACE_SAVE_PORT, socket, false)?;
    std::thread::Builder::new()
        .name("workspace-save".into())
        .spawn(move || {
            let _root = root;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let result = (|| -> Result<()> {
                    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
                    let mut len = [0];
                    stream.read_exact(&mut len)?;
                    ensure!((1..=58).contains(&len[0]), "invalid label length");
                    let mut label = vec![0; len[0] as usize];
                    stream.read_exact(&mut label)?;
                    let name = format!("guest-{}", std::str::from_utf8(&label)?);
                    let (initial, tip): (crate::StageRevision, _) = serde_json::from_slice(
                        &crate::runtime::completion::read_file(&directory.join("receipt"))?,
                    )?;
                    ensure!(initial == base, "workspace changed");
                    crate::session_service::versions::name_revision(&directory, &name, tip)
                })();
                let _ = stream.write_all(&[u8::from(result.is_ok())]);
                // Closing the host relay before the guest consumes its reply resets vsock.
                let _ = stream.read(&mut [0]);
            }
        })?;
    Ok(())
}

pub(crate) fn finish(
    record: &mut crate::ExecutionRecord,
    expected: crate::StageRevision,
) -> Result<()> {
    let overlay = record.overlay.as_ref().context("missing stage overlay")?;
    let directory = overlay.upper.work_dir.join(STORE);
    let (base, tip): (crate::StageRevision, _) = serde_json::from_slice(
        &crate::runtime::completion::read_file(&directory.join("receipt"))
            .context("missing workspace WAL receipt")?,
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
    let origin = crate::StagePack::open(&directory, base)?
        .delta_base()
        .unwrap_or(base);
    pack.project_upper(origin, &core)?;
    crate::session_service::versions::seal(record, &store, base, tip)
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
        assert_eq!(tree_blocker(&core)?.is_none(), expected);
        Ok(())
    }
}
