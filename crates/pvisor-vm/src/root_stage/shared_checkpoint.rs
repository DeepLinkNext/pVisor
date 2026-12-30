//! A checkpoint binds the namespace and per-object content digests to the WAL.
//! Each replica owns its directories and pins immutable data until first mutation.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;

const INDEX_LIMIT: usize = 64 << 20;
const CHUNK: usize = 256 << 10;

#[derive(Serialize, Deserialize)]
struct Index {
    end: usize,
    view: Namespace,
    names: BTreeMap<u64, BTreeSet<(u64, OsString)>>,
    guest_attrs: BTreeMap<u64, (u32, u32, u16)>,
    whiteouts: BTreeSet<u64>,
    parents: BTreeMap<u64, u64>,
    markers: BTreeMap<u64, BTreeMap<OsString, u64>>,
    opaque: BTreeSet<u64>,
    reserved: BTreeSet<(u64, OsString)>,
    dirs: Vec<(u64, OsString, Attr)>,
    leaves: Vec<(u64, OsString, Leaf)>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Attr {
    mode: u32,
    times: [(i64, i64); 2],
    owner: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
enum Leaf {
    Shared {
        object: u64,
        attr: Attr,
        size: u64,
        digest: [u8; 32],
    },
    File {
        attr: Attr,
        node: Option<Vec<u8>>,
        size: u64,
        extents: Vec<(u64, u64, u64)>,
    },
    Alias(usize),
    Symlink {
        target: OsString,
        owner: (u32, u32),
        times: [(i64, i64); 2],
    },
    Socket {
        times: [(i64, i64); 2],
    },
    Fifo {
        times: [(i64, i64); 2],
    },
}

pub(in crate::root_stage) struct Checkpoint {
    // Local to this restore. The serialized checkpoint format stays unchanged.
    pub(in crate::root_stage) mapped_digest: Option<[u8; 32]>,
    digest: [u8; 32],
    file: File,
    index: Index,
    data_len: u64,
    objects: PathBuf,
    shared: BTreeMap<u64, Arc<SharedFile>>,
}

pub(super) struct SharedFile {
    pub(super) local: bool,
    pub(super) key: (u64, u64),
    attr: Attr,
    size: u64,
}

fn open_data(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

const PAGE: u64 = 4096;

fn data_extents(
    file: &File,
    size: u64,
    mut visit: impl FnMut(u64, u64) -> io::Result<()>,
) -> io::Result<()> {
    use nix::unistd::{Whence, lseek};
    let mut pos = 0;
    while pos < size {
        let (start, end) = match lseek(file, pos as i64, Whence::SeekData) {
            Ok(at) => (at as u64, lseek(file, at, Whence::SeekHole)? as u64),
            Err(nix::errno::Errno::ENXIO) => break,
            Err(nix::errno::Errno::EINVAL) => (pos, size),
            Err(e) => return Err(e.into()),
        };
        if start < pos || start >= end || start >= size {
            return Err(invalid("bad checkpoint extent"));
        }
        pos = start / PAGE * PAGE;
        let end = end.next_multiple_of(PAGE).min(size);
        visit(pos, end)?;
        pos = end;
    }
    Ok(())
}

// Hash logical nonzero pages with their positions, independent of extent
// splitting and allocation of zero blocks. Never expand a large sparse hole.
fn sparse_data(
    file: &File,
    size: u64,
    output: Option<&File>,
    buf: &mut [u8],
) -> io::Result<[u8; 32]> {
    if let Some(out) = output {
        out.set_len(size)?;
    }
    let mut hash = Sha256::new_with_prefix(size.to_le_bytes());
    data_extents(file, size, |mut pos, end| {
        while pos < end {
            let n = buf.len().min((end - pos) as usize);
            file.read_exact_at(&mut buf[..n], pos)?;
            for (i, page) in buf[..n].chunks(PAGE as usize).enumerate() {
                if page.iter().any(|&b| b != 0) {
                    hash.update((pos + i as u64 * PAGE).to_le_bytes());
                    hash.update(page);
                }
            }
            if let Some(out) = output {
                out.write_all_at(&buf[..n], pos)?;
            }
            pos += n as u64;
        }
        Ok(())
    })?;
    Ok(hash.finalize().into())
}

#[cfg(target_os = "linux")]
fn clone_file(src: &File, dest: &File) -> io::Result<()> {
    // FICLONE takes a source fd by value. Both files stay open for the ioctl.
    let rc = unsafe { libc::ioctl(dest.as_raw_fd(), libc::FICLONE, src.as_raw_fd()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn clone_file(_src: &File, _dest: &File) -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::ENOSYS))
}

fn copy_up(src: &File, dest: &File, size: u64) -> io::Result<()> {
    match clone_file(src, dest) {
        Ok(()) => {
            if dest.metadata()?.len() != size {
                return Err(invalid("incomplete checkpoint reflink"));
            }
        }
        Err(err) if can_copy_instead(&err) => {
            copy_extents(src, dest, size)?;
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

fn copy_extents(src: &File, dest: &File, size: u64) -> io::Result<()> {
    if src.metadata()?.len() != size {
        return Err(invalid("checkpoint size changed"));
    }
    // A failed clone can leave extents in holes of the sparse source.
    dest.set_len(0)?;
    dest.set_len(size)?;
    // Restore already verified this immutable inode. Copy data extents
    // without hashing them again or expanding the holes between them.
    let mut buf = vec![0; CHUNK];
    data_extents(src, size, |mut pos, end| {
        while pos < end {
            let n = (end - pos).min(buf.len() as u64) as usize;
            src.read_exact_at(&mut buf[..n], pos)?;
            dest.write_all_at(&buf[..n], pos)?;
            pos += n as u64;
        }
        Ok(())
    })
}

fn can_copy_instead(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EXDEV | libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL | libc::ENOSYS)
    )
}

impl SharedFile {
    pub(super) fn local(path: &Path) -> io::Result<Arc<Self>> {
        let m = path.symlink_metadata()?;
        if !m.is_file()
            || m.len() == 0
            || m.mode() & 0o400 == 0
            || guest_stat::read_named(path, c"user.pvisor.virtual_node")?.is_some()
        {
            return Err(invalid("not a shareable data file"));
        }
        Ok(Arc::new(Self {
            local: true,
            key: (m.dev(), m.ino()),
            attr: Attr::read(path, &m)?,
            size: m.len(),
        }))
    }

    fn check(&self, path: &Path) -> io::Result<()> {
        let m = path.symlink_metadata()?;
        if !m.is_file()
            || (m.dev(), m.ino()) != self.key
            || (!self.local && m.mode() & 0o222 != 0)
            || (self.local && m.mode() & 0o7777 != self.attr.mode)
            || m.len() != self.size
        {
            return Err(invalid("checkpoint object changed"));
        }
        Ok(())
    }
}

fn times(m: &fs::Metadata) -> [(i64, i64); 2] {
    [(m.atime(), m.atime_nsec()), (m.mtime(), m.mtime_nsec())]
}

fn stamp(path: &Path, times: [(i64, i64); 2]) -> io::Result<()> {
    set_times(
        path,
        times.map(|(s, n)| libc::timespec {
            tv_sec: s as _,
            tv_nsec: n as _,
        }),
    )
}

impl Attr {
    fn read(path: &Path, m: &fs::Metadata) -> io::Result<Self> {
        Ok(Self {
            mode: m.mode() & 0o7777,
            times: times(m),
            owner: guest_stat::read(path)?,
        })
    }
    fn apply(&self, path: &Path) -> io::Result<()> {
        if let Some(owner) = &self.owner {
            guest_stat::write(path, owner)?;
        }
        stamp(path, self.times)?;
        fs::set_permissions(path, Permissions::from_mode(self.mode))
    }
}

fn child(dir: &Path, name: &OsStr) -> io::Result<PathBuf> {
    if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(invalid("invalid checkpoint component"));
    }
    Ok(dir.join(name))
}

struct Pack {
    objects: tempfile::TempDir,
    output: tempfile::NamedTempFile,
    offset: u64,
    hash: Sha256,
    buffer: Vec<u8>,
}

impl Pack {
    fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.output.write_all(bytes)?;
        self.hash.update(bytes);
        self.offset += bytes.len() as u64;
        Ok(())
    }

    fn regular(
        &mut self,
        path: &Path,
        info: &fs::Metadata,
        object: Option<u64>,
        view: &Namespace,
    ) -> io::Result<Leaf> {
        use nix::unistd::{Whence, lseek};
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let size = info.len();
        let attr = Attr::read(path, info)?;
        let node = guest_stat::read_named(path, c"user.pvisor.virtual_node")?;
        if let Some(object) = object.filter(|_| size > 0 && node.is_none()) {
            let dest = self.objects.path().join(object.to_string());
            let output = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&dest)?;
            let digest = sparse_data(&file, size, Some(&output), &mut self.buffer)?;
            if let Some(owner) = &attr.owner {
                guest_stat::write(&dest, owner)?;
            }
            restore_file_xattrs(view, object, &dest)?;
            stamp(&dest, attr.times)?;
            output.set_permissions(Permissions::from_mode(0o400))?;
            return Ok(Leaf::Shared {
                object,
                attr,
                size,
                digest,
            });
        }
        let mut extents = Vec::new();
        let mut pos = 0;
        while pos < size {
            let (start, end) = match lseek(&file, pos as i64, Whence::SeekData) {
                Ok(at) => (
                    at as u64,
                    (lseek(&file, at, Whence::SeekHole)? as u64).min(size),
                ),
                Err(nix::errno::Errno::ENXIO) => break,
                Err(nix::errno::Errno::EINVAL) => (pos, size),
                Err(e) => return Err(e.into()),
            };
            if start < pos || start >= end {
                return Err(invalid("invalid checkpoint extent"));
            }
            extents.push((start, self.offset, end - start));
            pos = start;
            while pos < end {
                let n = CHUNK.min((end - pos) as usize);
                file.read_exact_at(&mut self.buffer[..n], pos)?;
                self.output.write_all(&self.buffer[..n])?;
                self.hash.update(&self.buffer[..n]);
                self.offset += n as u64;
                pos += n as u64;
            }
        }
        Ok(Leaf::File {
            attr,
            node,
            size,
            extents,
        })
    }
}

// One unpublished batch hands off stable links. The worker never opens
// the published tree, and dropping a failed or cancelled refresh unpins it.
#[derive(Default)]
pub(in crate::root_stage) struct Links {
    dir: Option<tempfile::TempDir>,
    files: BTreeMap<u64, Arc<SharedFile>>,
}

impl Links {
    pub(super) fn contains(&self, id: u64) -> bool {
        self.files.contains_key(&id)
    }

    fn pin(&mut self, scratch: &Path, id: u64, path: &Path) -> io::Result<Arc<SharedFile>> {
        let pin = SharedFile::local(path)?;
        if self.dir.is_none() {
            self.dir = Some(tempfile::tempdir_in(scratch)?);
        }
        let link = self.dir.as_ref().unwrap().path().join(id.to_string());
        fs::hard_link(path, &link)?;
        pin.check(&link)?;
        self.files.insert(id, Arc::clone(&pin));
        Ok(pin)
    }
}

impl Replica {
    pub(in crate::root_stage) fn pin_versions(&mut self, ids: BTreeSet<u64>) -> Links {
        let mut links = Links::default();
        for id in ids {
            let Some(path) = self.stage.tree.file_path(id) else {
                continue;
            };
            // A missing name, restricted directory or link limit just leaves
            // this object on the normal replay path.
            if let Ok(pin) = links.pin(self.scratch.path(), id, &path) {
                self.shared.insert(id, pin);
            }
        }
        links
    }

    pub(super) fn install_versions(
        &mut self,
        links: &Links,
        changes: &mut Changes,
    ) -> io::Result<()> {
        let Some(dir) = &links.dir else { return Ok(()) };
        for (&id, pin) in &links.files {
            let src = dir.path().join(id.to_string());
            pin.check(&src)?;
            let names = self
                .stage
                .tree
                .names
                .get(&id)
                .filter(|n| !n.is_empty())
                .ok_or_else(|| invalid("missing WAL version target"))?;
            for (parent, name) in names {
                self.open_dir(*parent, changes)?;
                let path = child(&self.stage.tree.directories[parent], name)?;
                fs::remove_file(&path)?;
                fs::hard_link(&src, &path)?;
            }
            self.shared.insert(id, Arc::clone(pin));
        }
        Ok(())
    }

    // Only an unpublished candidate is edited. A failure drops the candidate
    // before exchange, so no partial alias group can become visible.
    pub(super) fn make_private(&mut self, object: u64, changes: &mut Changes) -> io::Result<bool> {
        let Some(pin) = self.shared.get(&object) else {
            return Ok(false);
        };
        let names = self
            .stage
            .tree
            .names
            .get(&object)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| invalid("missing shared WAL object"))?;
        let mut paths = Vec::with_capacity(names.len());
        for (dir, name) in names {
            self.open_dir(*dir, changes)?;
            let path = child(&self.stage.tree.directories[dir], name)?;
            pin.check(&path)?;
            paths.push(path);
        }
        // After the other tree has detached, the retired inode may already
        // be private. Never take this shortcut for an immutable checkpoint.
        if pin.local
            && Arc::strong_count(pin) == 1
            && paths[0].symlink_metadata()?.nlink() == paths.len() as u64
        {
            self.shared.remove(&object);
            return Ok(false);
        }
        let tmp = tempfile::NamedTempFile::new_in(self.scratch.path())?;
        let data = open_data(&paths[0])?;
        copy_up(&data, tmp.as_file(), pin.size)?;
        restore_file_xattrs(&self.stage.view, object, tmp.path())?;
        pin.attr.apply(tmp.path())?;
        for path in paths {
            fs::remove_file(&path)?;
            fs::hard_link(tmp.path(), path)?;
        }
        self.shared.remove(&object);
        Ok(true)
    }

    pub(in crate::root_stage) fn export(&self, root: &Path) -> io::Result<[u8; 32]> {
        if !self.stage.view.records().is_empty() {
            return Err(invalid("checkpoint still has pending records"));
        }
        let mut pack = Pack {
            objects: tempfile::tempdir_in(root)?,
            output: tempfile::NamedTempFile::new_in(root)?,
            offset: 0,
            hash: Sha256::new(),
            buffer: vec![0; CHUNK],
        };
        let tree = &self.stage.tree;
        let mut index = Index {
            end: self.end,
            view: self.stage.view.clone(),
            names: tree.names.clone(),
            guest_attrs: tree.guest_attrs.clone(),
            whiteouts: tree.whiteouts.clone(),
            parents: self.parents.clone(),
            markers: self.markers.clone(),
            opaque: self.opaque_markers.clone(),
            reserved: self.reserved.clone(),
            dirs: Vec::new(),
            leaves: Vec::new(),
        };
        let mut dirs: Vec<_> = tree.directories.iter().collect();
        dirs.sort_by_key(|(_, path)| path.components().count());
        let mut files = BTreeMap::new();
        let mut opened = Vec::new();
        let result = (|| -> io::Result<()> {
            for (&id, path) in dirs {
                let m = path.symlink_metadata()?;
                if !m.is_dir() {
                    return Err(invalid("invalid checkpoint directory"));
                }
                if m.mode() & 0o700 != 0o700 {
                    fs::set_permissions(path, Permissions::from_mode(0o700))?;
                }
                opened.push((path, m.clone()));
                let name = path
                    .file_name()
                    .ok_or_else(|| invalid("missing directory name"))?;
                index
                    .dirs
                    .push((id, name.to_owned(), Attr::read(path, &m)?));
                let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
                entries.sort_by_key(|e| e.file_name());
                for entry in entries {
                    let src = entry.path();
                    let info = src.symlink_metadata()?;
                    if info.is_dir() {
                        continue;
                    }
                    let leaf = if info.file_type().is_socket() {
                        Leaf::Socket {
                            times: times(&info),
                        }
                    } else if info.file_type().is_fifo() {
                        Leaf::Fifo {
                            times: times(&info),
                        }
                    } else if info.is_symlink() {
                        #[cfg(target_os = "linux")]
                        let (uid, gid, _) =
                            crate::devices::virtio::fs::wal_special_attrs(&self.upper(), &src)?;
                        #[cfg(target_os = "linux")]
                        let owner = (uid, gid);
                        #[cfg(not(target_os = "linux"))]
                        let owner = (0, 0);
                        let target = fs::read_link(&src)?.into_os_string();
                        stamp(&src, times(&info))?;
                        Leaf::Symlink {
                            target,
                            owner,
                            times: times(&info),
                        }
                    } else if info.is_file() {
                        let key = (info.dev(), info.ino());
                        if let Some(&idx) = files.get(&key) {
                            Leaf::Alias(idx)
                        } else {
                            files.insert(key, index.leaves.len());
                            let restricted = info.mode() & 0o400 == 0;
                            if restricted {
                                fs::set_permissions(&src, Permissions::from_mode(0o600))?;
                            }
                            let object = self
                                .stage
                                .view
                                .lookup(id, entry.file_name().as_bytes())
                                .ok()
                                .flatten()
                                .filter(|key| {
                                    tree.names.get(key).is_some_and(|names| {
                                        names.contains(&(id, entry.file_name()))
                                    })
                                });
                            let leaf = pack.regular(&src, &info, object, &self.stage.view);
                            if restricted {
                                fs::set_permissions(&src, info.permissions())?;
                            }
                            stamp(&src, times(&info))?;
                            leaf?
                        }
                    } else {
                        return Err(invalid("unsupported checkpoint object"));
                    };
                    index.leaves.push((id, entry.file_name(), leaf));
                }
            }
            Ok(())
        })();
        let mut restored = Ok(());
        for (path, m) in opened.into_iter().rev() {
            restored = restored.and(stamp(path, times(&m)));
            if m.mode() & 0o700 != 0o700 {
                restored = restored.and(fs::set_permissions(path, m.permissions()));
            }
        }
        result.and(restored)?;
        let encoded = bincode::serde::encode_to_vec(&index, bincode::config::standard())
            .map_err(io::Error::other)?;
        if encoded.len() > INDEX_LIMIT {
            return Err(invalid("checkpoint index exceeds 64 MiB"));
        }
        pack.push(&encoded)?;
        pack.push(&(encoded.len() as u64).to_le_bytes())?;
        pack.output
            .as_file()
            .set_permissions(Permissions::from_mode(0o400))?;
        let objects = root.join("objects");
        if objects.try_exists()? {
            exchange(pack.objects.path(), &objects)?;
        } else {
            fs::rename(pack.objects.path(), &objects)?;
        }
        pack.output
            .persist(root.join("checkpoint"))
            .map_err(|e| e.error)?;
        Ok(pack.hash.finalize().into())
    }
}

impl Checkpoint {
    pub(in crate::root_stage) fn end(&self) -> usize {
        self.index.end
    }

    pub(in crate::root_stage) fn open(
        root: &Path,
        end: usize,
        mut binding: Sha256,
        expected: [u8; 32],
        mapped_digest: Option<[u8; 32]>,
    ) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join("checkpoint"))?;
        let m = file.metadata()?;
        if !m.is_file() || m.mode() & 0o222 != 0 || m.len() < 8 {
            return Err(invalid("invalid shared checkpoint"));
        }
        let mut hash = Sha256::new();
        let mut buf = vec![0; CHUNK];
        let mut at = 0;
        while at < m.len() {
            let n = CHUNK.min((m.len() - at) as usize);
            file.read_exact_at(&mut buf[..n], at)?;
            hash.update(&buf[..n]);
            at += n as u64;
        }
        let digest: [u8; 32] = hash.finalize().into();
        binding.update(digest);
        if <[u8; 32]>::from(binding.finalize()) != expected {
            return Err(invalid("WAL checkpoint binding mismatch"));
        }
        let mut trailer = [0; 8];
        file.read_exact_at(&mut trailer, m.len() - 8)?;
        let n = u64::from_le_bytes(trailer);
        if n > INDEX_LIMIT as u64 || n > m.len() - 8 {
            return Err(invalid("invalid checkpoint index length"));
        }
        let data_len = m.len() - 8 - n;
        buf.resize(n as usize, 0);
        file.read_exact_at(&mut buf, data_len)?;
        let (index, used): (Index, usize) = bincode::serde::decode_from_slice(
            &buf,
            bincode::config::standard().with_limit::<INDEX_LIMIT>(),
        )
        .map_err(io::Error::other)?;
        if used != buf.len() || index.end != end {
            return Err(invalid("checkpoint cursor mismatch"));
        }
        let mut shared = BTreeMap::new();
        buf.resize(CHUNK, 0);
        for (dir, name, leaf) in &index.leaves {
            let Leaf::Shared {
                object,
                attr,
                size,
                digest,
            } = leaf
            else {
                continue;
            };
            let objects = root.join("objects");
            if !objects.symlink_metadata()?.is_dir()
                || !index
                    .names
                    .get(object)
                    .is_some_and(|names| names.contains(&(*dir, name.clone())))
            {
                return Err(invalid("invalid checkpoint object name"));
            }
            let path = objects.join(object.to_string());
            let data = open_data(&path)?;
            let m = data.metadata()?;
            let pin = SharedFile {
                local: false,
                key: (m.dev(), m.ino()),
                attr: attr.clone(),
                size: *size,
            };
            pin.check(&path)?;
            if let Some(attrs) = index.view.file_xattrs(*object) {
                for (key, value) in attrs {
                    let key = std::ffi::CString::new(key.as_slice())?;
                    if guest_stat::read_bounded(&path, &key, &mut buf)?.as_ref() != Some(value) {
                        return Err(invalid("checkpoint file xattr mismatch"));
                    }
                }
            }
            if times(&m)[1] != attr.times[1]
                || guest_stat::read(&path)? != attr.owner
                || guest_stat::read_named(&path, c"user.pvisor.virtual_node")?.is_some()
                || sparse_data(&data, *size, None, &mut buf)? != *digest
                || shared.insert(*object, Arc::new(pin)).is_some()
            {
                return Err(invalid("checkpoint object mismatch"));
            }
        }
        Ok(Self {
            digest,
            mapped_digest,
            objects: root.join("objects"),
            shared,
            file,
            index,
            data_len,
        })
    }

    pub(in crate::root_stage) fn live_view(&self) -> Namespace {
        self.index.view.clone()
    }

    // Pin only the immutable inodes verified during restore. The live history
    // and the parent instance can both disappear after the branch exits.
    pub(in crate::root_stage) fn pin_archive(
        &self,
        root: &Path,
    ) -> io::Result<([u8; 32], Namespace)> {
        let objects = root.join("objects");
        fs::create_dir(&objects)?;
        for (id, pin) in &self.shared {
            let name = id.to_string();
            let target = objects.join(&name);
            fs::hard_link(self.objects.join(&name), &target)?;
            pin.check(&target)?;
            open_data(&target)?.sync_all()?;
        }
        File::open(&objects)?.sync_all()?;
        let index = root.join("checkpoint");
        fs::hard_link(self.objects.parent().unwrap().join("checkpoint"), &index)?;
        let linked = index.symlink_metadata()?;
        let pinned = self.file.metadata()?;
        if (linked.dev(), linked.ino()) != (pinned.dev(), pinned.ino()) {
            return Err(invalid("checkpoint replaced during pin"));
        }
        self.file.sync_all()?;
        Ok((self.digest, self.index.view.clone()))
    }

    pub(super) fn materialize(&self, root: &ReplicaTemplate) -> io::Result<Replica> {
        let scratch = tempfile::tempdir_in(root.scratch.path())?;
        let index = &self.index;
        let mut directories = BTreeMap::<u64, PathBuf>::new();
        let mut directory_modes = BTreeMap::new();
        for (id, name, attr) in &index.dirs {
            let dest = if *id == 1 {
                scratch.path().join("tree")
            } else {
                let parent = index
                    .parents
                    .get(id)
                    .and_then(|p| directories.get(p))
                    .ok_or_else(|| invalid("missing checkpoint parent"))?;
                child(parent, name)?
            };
            fs::DirBuilder::new().mode(0o700).create(&dest)?;
            directories.insert(*id, dest);
            directory_modes.insert(*id, Permissions::from_mode(attr.mode));
        }
        if directories.get(&2) != Some(&scratch.path().join("tree/upper")) {
            return Err(invalid("missing checkpoint upper"));
        }
        let mut paths = Vec::<PathBuf>::new();
        let mut buf = vec![0; CHUNK];
        for (dir, name, leaf) in &index.leaves {
            let path = child(
                directories
                    .get(dir)
                    .ok_or_else(|| invalid("unknown checkpoint directory"))?,
                name,
            )?;
            match leaf {
                Leaf::Shared { object, .. } => {
                    let pin = &self.shared[object];
                    fs::hard_link(self.objects.join(object.to_string()), &path)?;
                    pin.check(&path)?;
                }
                Leaf::File {
                    attr,
                    node,
                    size,
                    extents,
                } => {
                    let output = OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&path)?;
                    output.set_len(*size)?;
                    for &(offset, at, len) in extents {
                        if at.checked_add(len).is_none_or(|e| e > self.data_len)
                            || offset.checked_add(len).is_none_or(|e| e > *size)
                        {
                            return Err(invalid("invalid checkpoint data range"));
                        }
                        let mut done = 0;
                        while done < len {
                            let n = CHUNK.min((len - done) as usize);
                            self.file.read_exact_at(&mut buf[..n], at + done)?;
                            output.write_all_at(&buf[..n], offset + done)?;
                            done += n as u64;
                        }
                    }
                    if let Some(bytes) = node {
                        guest_stat::write_named(&path, c"user.pvisor.virtual_node", bytes)?;
                    }
                    if let Ok(Some(id)) = index.view.lookup(*dir, name.as_bytes()) {
                        restore_file_xattrs(&index.view, id, &path)?;
                    }
                    attr.apply(&path)?;
                }
                Leaf::Alias(n) => fs::hard_link(
                    paths
                        .get(*n)
                        .ok_or_else(|| invalid("bad checkpoint hard link"))?,
                    &path,
                )?,
                Leaf::Socket { times } | Leaf::Fifo { times } => {
                    let attrs = index
                        .view
                        .lookup(*dir, name.as_bytes())
                        .ok()
                        .flatten()
                        .and_then(|id| index.guest_attrs.get(&id))
                        .ok_or_else(|| invalid("missing checkpoint endpoint attributes"))?;
                    if matches!(leaf, Leaf::Fifo { .. }) {
                        create_fifo_node(&path)?;
                    } else {
                        create_socket_node(&path)?;
                    }
                    record_endpoint_attrs(&directories[&2], &path, *attrs)?;
                    stamp(&path, *times)?;
                }
                Leaf::Symlink {
                    target,
                    owner,
                    times,
                } => {
                    std::os::unix::fs::symlink(target, &path)?;
                    #[cfg(not(target_os = "linux"))]
                    let _ = owner;
                    #[cfg(target_os = "linux")]
                    crate::devices::virtio::fs::record_wal_special(
                        &scratch.path().join("tree/upper"),
                        &path,
                        *owner,
                        0o777,
                    )?;
                    stamp(&path, *times)?;
                }
            }
            paths.push(path);
        }
        for (id, _, attr) in index.dirs.iter().rev() {
            let path = &directories[id];
            for (name, value) in index.view.directory_xattrs(*id) {
                guest_stat::write_named(path, &std::ffi::CString::new(name)?, value)?;
            }
            attr.apply(path)?;
        }
        let tree = StageTree {
            directories,
            directory_modes,
            names: index.names.clone(),
            guest_attrs: index.guest_attrs.clone(),
            whiteouts: index.whiteouts.clone(),
        };
        Ok(Replica {
            dirty_dirs: None,
            shared: self.shared.clone(),
            scratch,
            stage: Stage {
                tree,
                view: index.view.clone(),
            },
            end: index.end,
            parents: index.parents.clone(),
            markers: index.markers.clone(),
            opaque_markers: index.opaque.clone(),
            reserved: index.reserved.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::unsupported(libc::EOPNOTSUPP, true)]
    #[case::ioctl(libc::ENOTTY, true)]
    #[case::geometry(libc::EINVAL, true)]
    #[case::cross_device(libc::EXDEV, true)]
    #[case::unavailable(libc::ENOSYS, true)]
    #[case::space(libc::ENOSPC, false)]
    #[case::quota(libc::EDQUOT, false)]
    #[case::permission(libc::EPERM, false)]
    #[case::access(libc::EACCES, false)]
    #[case::storage(libc::EIO, false)]
    fn only_capability_or_geometry_errors_allow_copy(#[case] code: i32, #[case] fallback: bool) {
        assert_eq!(
            can_copy_instead(&io::Error::from_raw_os_error(code)),
            fallback
        );
    }

    #[rstest::rstest]
    fn fallback_replaces_partial_clone_and_keeps_holes_zero() -> io::Result<()> {
        let src = tempfile::tempfile()?;
        let dest = tempfile::tempfile()?;
        let end = 4 << 20;
        src.write_all_at(b"start", 0)?;
        src.write_all_at(b"end", end)?;
        dest.write_all_at(b"stale", end / 2)?;
        dest.set_len(end * 2)?;
        assert!(copy_extents(&src, &dest, end + 4).is_err());
        copy_extents(&src, &dest, end + 3)?;
        assert_eq!(dest.metadata()?.len(), end + 3);
        let mut buf = [0; 5];
        dest.read_exact_at(&mut buf, 0)?;
        assert_eq!(&buf, b"start");
        dest.read_exact_at(&mut buf, end / 2)?;
        assert_eq!(buf, [0; 5]);
        dest.read_exact_at(&mut buf[..3], end)?;
        assert_eq!(&buf[..3], b"end");
        Ok(())
    }

    #[rstest::rstest]
    #[case::partial_last_block(7)]
    #[case::whole_block(4096)]
    fn copy_up_keeps_sparse_tail_and_isolates_writes(#[case] len: usize) -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("pin");
        let start = 4 << 20;
        let size = start + len as u64;
        File::create_new(&path)?.write_all_at(&vec![42; len], start)?;
        fs::set_permissions(&path, Permissions::from_mode(0o400))?;
        let src = open_data(&path)?;
        let dest = tempfile::tempfile_in(dir.path())?;
        copy_up(&src, &dest, size)?;
        assert_eq!(dest.metadata()?.len(), size);
        assert_ne!(src.metadata()?.ino(), dest.metadata()?.ino());
        let mut bytes = vec![0; len];
        dest.read_exact_at(&mut bytes, start)?;
        assert_eq!(bytes, vec![42; len]);
        dest.write_all_at(b"X", start)?;
        dest.write_all_at(b"Y", 0)?;
        src.read_exact_at(&mut bytes, start)?;
        assert_eq!(bytes, vec![42; len]);
        src.read_exact_at(&mut bytes[..1], 0)?;
        assert_eq!(bytes[0], 0);
        Ok(())
    }
}
