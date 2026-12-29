//! Rebuild a lost spare from an independent private checkpoint. Never copy
//! from the published path or follow a symlink in the checkpoint.
use super::*;

impl Replica {
    pub(in crate::root_stage) fn fork(&self, root: &ReplicaTemplate) -> io::Result<Self> {
        let scratch = tempfile::tempdir_in(root.scratch.path())?;
        let source = self.scratch.path().join("tree");
        let target = scratch.path().join("tree");
        let mut stage = self.stage.clone();
        let mut dirs: Vec<_> = self.stage.tree.directories.iter().collect();
        dirs.sort_by_key(|(_, path)| path.components().count());
        let mut files = BTreeMap::new();
        // Never expose a pinned handoff inode through a rebuilt public tree.
        let pins = if root.fork_root.is_some() {
            self.shared.clone()
        } else {
            BTreeMap::new()
        };
        let shared: BTreeSet<_> = pins.values().map(|pin| pin.key).collect();
        let mut modes = Vec::new();
        let result = (|| {
            for (&id, path) in dirs {
                let relative = path
                    .strip_prefix(&source)
                    .map_err(|_| invalid("checkpoint path"))?;
                let dest = target.join(relative);
                let mode = path.symlink_metadata()?;
                if !mode.is_dir() {
                    return Err(invalid("invalid checkpoint directory"));
                }
                if mode.mode() & 0o700 != 0o700 {
                    fs::set_permissions(path, Permissions::from_mode(0o700))?;
                }
                modes.push((path, dest.clone(), mode));
                fs::DirBuilder::new().mode(0o700).create(&dest)?;
                if let Some(value) = guest_stat::read(path)? {
                    guest_stat::write(&dest, &value)?;
                }
                for (key, value) in self.stage.view.directory_xattrs(id) {
                    guest_stat::write_named(&dest, &std::ffi::CString::new(key)?, value)?;
                }
                for entry in fs::read_dir(path)? {
                    let entry = entry?;
                    let src = entry.path();
                    let dest = dest.join(entry.file_name());
                    let info = src.symlink_metadata()?;
                    if info.is_symlink()
                        || info.file_type().is_socket()
                        || info.file_type().is_fifo()
                    {
                        if info.is_symlink() {
                            std::os::unix::fs::symlink(fs::read_link(&src)?, &dest)?;
                        } else if info.file_type().is_fifo() {
                            create_fifo_node(&dest)?;
                        } else {
                            create_socket_node(&dest)?;
                        }
                        // The catalog is keyed by inode, not by path.
                        #[cfg(target_os = "linux")]
                        {
                            use crate::devices::virtio::fs::{
                                record_wal_special, wal_special_attrs,
                            };
                            let (uid, gid, mode) = wal_special_attrs(&self.upper(), &src)?;
                            record_wal_special(&target.join("upper"), &dest, (uid, gid), mode)?;
                        }
                        #[cfg(target_os = "macos")]
                        if let Some(value) = guest_stat::read(&src)? {
                            guest_stat::write(&dest, &value)?;
                        }
                        restore_times(&src, &dest, &info)?;
                    } else if info.is_file() {
                        let key = (info.dev(), info.ino());
                        if shared.contains(&key) {
                            fs::hard_link(&src, &dest)?;
                        } else if let Some(first) = files.get(&key) {
                            fs::hard_link(first, dest)?;
                        } else {
                            let object = self
                                .stage
                                .view
                                .lookup(id, entry.file_name().as_bytes())
                                .ok()
                                .flatten();
                            copy_file(&src, &dest, info.permissions(), &self.stage.view, object)?;
                            restore_times(&src, &dest, &info)?;
                            files.insert(key, dest);
                        }
                    } else if !info.is_dir() {
                        return Err(invalid("invalid checkpoint entry"));
                    }
                }
                stage.tree.directories.insert(id, dest);
            }
            Ok(())
        })();
        let mut restore = Ok(());
        for (src, dest, mode) in modes.into_iter().rev() {
            if result.is_ok() {
                restore = restore.and(restore_times(src, &dest, &mode));
                restore = restore.and(fs::set_permissions(dest, mode.permissions()));
            }
            if mode.mode() & 0o700 != 0o700 {
                restore = restore.and(fs::set_permissions(src, mode.permissions()));
            }
        }
        result.and(restore)?;
        Ok(Self {
            dirty_dirs: None,
            dirty_files: BTreeSet::new(),
            shared: pins,
            scratch,
            stage,
            end: self.end,
            parents: self.parents.clone(),
            markers: self.markers.clone(),
            opaque_markers: self.opaque_markers.clone(),
            reserved: self.reserved.clone(),
        })
    }
}

fn restore_times(src: &Path, dest: &Path, info: &fs::Metadata) -> io::Result<()> {
    let times = [
        (info.atime(), info.atime_nsec()),
        (info.mtime(), info.mtime_nsec()),
    ]
    .map(|(sec, nsec)| libc::timespec {
        tv_sec: sec as _,
        tv_nsec: nsec as _,
    });
    // Reads can change the checkpoint's atime. A failed exchange may need it again.
    set_times(src, times)?;
    set_times(dest, times)
}

fn copy_file(
    src: &Path,
    dest: &Path,
    mode: Permissions,
    view: &Namespace,
    object: Option<u64>,
) -> io::Result<()> {
    let restricted = mode.mode() & 0o400 == 0;
    if restricted {
        fs::set_permissions(src, Permissions::from_mode(0o600))?;
    }
    let result = (|| {
        fs::copy(src, dest)?;
        fs::set_permissions(dest, Permissions::from_mode(0o600))?;
        for key in [
            c"user.containers.override_stat",
            c"user.pvisor.virtual_node",
        ] {
            if let Some(value) = guest_stat::read_named(src, key)? {
                guest_stat::write_named(dest, key, &value)?;
            }
        }
        if let Some(object) = object {
            restore_file_xattrs(view, object, dest)?;
        }
        fs::set_permissions(dest, mode.clone())
    })();
    if restricted {
        fs::set_permissions(src, mode)?;
    }
    result
}
