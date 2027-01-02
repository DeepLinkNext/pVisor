//! One-way handoff from a stopped workspace WAL writer to native review.
use super::{Delta, Revision, StagePack, Storage, invalid, key};
use crate::{OPAQUE_NAME, OVERRIDE_STAT_XATTR, OverlayCore, ROOT_METADATA_NAME, sys};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::{ffi::OsStrExt, fs::symlink};
use std::path::Path;

impl StagePack {
    /// Project the complete WAL upper over `base` into the empty, exclusively
    /// leased native stage that recorded the base observations. Call only after
    /// stopping all writers. This neither seals the stage nor applies changes.
    /// On error the partial stage must not be sealed or reused.
    pub fn project_upper(&self, base: Revision, core: &OverlayCore) -> io::Result<()> {
        let (baseline, uppers) = self
            .layers
            .split_last()
            .ok_or_else(|| invalid("missing workspace baseline"))?;
        if uppers.last().and_then(|layer| layer.base) != Some(base)
            || fs::read_dir(core.upper())?.next().is_some()
        {
            return Err(invalid("expected a fresh stage and its workspace delta"));
        }
        let mut delta = Delta::default();
        // A historical execution inherits a saved upper. Project its net
        // effects, including whiteouts, against the original project.
        for layer in uppers.iter().rev() {
            layer.merge(&mut delta)?;
        }
        delta.prune();
        let mut dirs = BTreeSet::new();
        let mut links = BTreeMap::new();
        let mut times = Vec::new();
        for (name, extent) in &delta.entries {
            let rel = Path::new(OsStr::from_bytes(name));
            super::super::namespace::lookup_key(rel)?;
            let meta = extent
                .metadata
                .as_ref()
                .ok_or_else(|| invalid("untyped upper"))?;
            let path = core.upper_path(rel);
            let inherited = baseline.get(name)?;
            if let Some(parent) = rel.parent() {
                if !dirs.contains(parent) {
                    return Err(invalid("upper parent is not a directory"));
                }
                if inherited.is_none() {
                    // A host file created since launch is a conflict, not the baseline.
                    core.observe_absence(rel)?;
                }
            } else if !meta.is_dir() {
                return Err(invalid("invalid workspace root"));
            }
            let kind = meta.mode & libc::S_IFMT;
            if meta.is_dir() {
                dirs.insert(rel);
                if !name.is_empty() {
                    fs::create_dir(&path)?;
                }
                if delta.cuts.contains(name) {
                    File::create_new(path.join(OPAQUE_NAME))?;
                }
                if inherited
                    .as_ref()
                    .and_then(|e| e.metadata.as_ref())
                    .is_some_and(|old| {
                        (old.mode, old.uid, old.gid) != (meta.mode, meta.uid, meta.gid)
                    })
                {
                    File::create_new(path.join(ROOT_METADATA_NAME))?;
                }
            } else if let Some(target) = &meta.target {
                symlink(OsStr::from_bytes(target), &path)?;
            } else if matches!(kind, libc::S_IFIFO | libc::S_IFSOCK) {
                // Inert review entries only. Never open endpoints or create devices.
                sys::mknod(&path, kind | 0o600, 0)?;
            } else if let Some(previous) = meta.link_group.and_then(|id| links.get(&id)) {
                fs::hard_link(previous, &path)?;
                continue;
            } else {
                extent.require_file()?;
                File::create_new(&path)?.write_all(&Storage::read_data(&self.data, extent)?)?;
                if let Some(group) = meta.link_group {
                    links.insert(group, path.clone());
                }
            }
            if matches!(kind, libc::S_IFREG | libc::S_IFDIR) {
                let identity = format!("{}:{}:{:o}", meta.uid, meta.gid, meta.mode);
                sys::set_xattr(
                    &path,
                    OsStr::new(OVERRIDE_STAT_XATTR),
                    identity.as_bytes(),
                    0,
                )?;
                for (key, value) in &meta.xattrs {
                    if !key.starts_with(b"user.")
                        || crate::stored_overlay_xattr_name(OsStr::from_bytes(key)).is_some()
                    {
                        return Err(invalid("unsupported projected attribute"));
                    }
                    sys::set_xattr(&path, OsStr::from_bytes(key), value, 0)?;
                }
            }
            times.push((path, sys::unix_time(meta.mtime, meta.nanos.into())));
        }
        if !dirs.contains(Path::new("")) {
            return Err(invalid("missing workspace root"));
        }
        for name in &delta.cuts {
            if delta.entries.contains_key(name) {
                continue;
            }
            let rel = Path::new(OsStr::from_bytes(name));
            key(rel)?;
            if !rel.parent().is_some_and(|p| dirs.contains(p)) {
                return Err(invalid("whiteout outside upper directory"));
            }
            if baseline.get(name)?.is_some() {
                let leaf = rel
                    .file_name()
                    .ok_or_else(|| invalid("missing whiteout name"))?;
                let mut marker = std::ffi::OsString::from(crate::WHITEOUT_PREFIX);
                marker.push(leaf);
                File::create_new(core.upper_path(rel).with_file_name(marker))?;
            }
        }
        for (path, time) in times.into_iter().rev() {
            sys::set_times(&path, None, Some(time), true)?;
        }
        core.sync_preimages()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::lsm::{LsmStage, UpperEntry};
    use std::os::unix::fs::FileTypeExt;

    #[rstest::rstest]
    #[case::clean(false)]
    #[case::host_created_after_capture(true)]
    fn project_only_the_committed_upper(#[case] concurrent: bool) -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let lower = dir.path().join("source");
        let upper = dir.path().join("upper");
        let journal = dir.path().join("journal");
        fs::create_dir(&lower)?;
        fs::write(lower.join("old"), b"old")?;
        fs::write(lower.join("keep"), b"keep")?;
        let core = OverlayCore::new_with_exclusions_and_preimages(
            vec![lower.clone()],
            upper.clone(),
            None,
            vec![],
            Some(journal.clone()),
        )?;
        let mut store = LsmStage::create_segmented(dir.path())?;
        let genesis = store.head();
        let tree = store.capture_tree(&core)?;
        let base = store.compact_range(genesis, tree)?;
        let root = store.metadata(base, Path::new(""))?;
        let mut file = store.metadata(base, Path::new("old"))?.unwrap();
        file.data_runs = None;
        let endpoint = |path: &'static str, kind| {
            let mut meta = file.clone();
            meta.size = 0;
            meta.blocks = 0;
            meta.mode = kind | 0o600;
            meta.xattrs.clear();
            UpperEntry {
                path: Path::new(path),
                metadata: Some(meta),
                data: &[],
                opaque: false,
            }
        };
        let tip = store.publish_upper(
            base,
            base,
            [
                endpoint("pipe", libc::S_IFIFO),
                endpoint("socket", libc::S_IFSOCK),
                UpperEntry {
                    path: Path::new(""),
                    metadata: root,
                    data: &[],
                    opaque: false,
                },
                UpperEntry {
                    path: Path::new("old"),
                    metadata: None,
                    data: &[],
                    opaque: false,
                },
                UpperEntry {
                    path: Path::new("new"),
                    metadata: Some(file),
                    data: b"new",
                    opaque: false,
                },
            ],
        )?;
        if concurrent {
            fs::write(lower.join("new"), b"host")?;
        }
        let pack = StagePack::open(dir.path(), tip)?;
        assert!(pack.project_upper(genesis, &core).is_err());
        pack.project_upper(base, &core)?;
        assert_eq!(fs::read(upper.join("new"))?, b"new");
        assert!(
            fs::symlink_metadata(upper.join("pipe"))?
                .file_type()
                .is_fifo()
        );
        assert!(
            fs::symlink_metadata(upper.join("socket"))?
                .file_type()
                .is_socket()
        );
        assert!(upper.join(".wh.old").is_file());
        assert!(!upper.join("keep").exists());
        assert_eq!(fs::read(lower.join("old"))?, b"old");
        assert!(
            crate::load_preimages(&journal)?
                .iter()
                .any(|p| p.path == b"new" && matches!(p.state, crate::PathFingerprint::Absent))
        );
        assert!(pack.project_upper(base, &core).is_err());
        Ok(())
    }
}
