//! One private spare becomes a read-only fork image. File extents precede
//! a bounded namespace index so capture never buffers the entire upper.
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

#[derive(Serialize, Deserialize)]
struct Attr {
    mode: u32,
    times: [(i64, i64); 2],
    owner: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
enum Leaf {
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
}

pub(in crate::root_stage) struct Checkpoint {
    file: File,
    index: Index,
    data_len: u64,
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

    fn regular(&mut self, path: &Path, info: &fs::Metadata) -> io::Result<Leaf> {
        use nix::unistd::{Whence, lseek};
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let size = info.len();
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
            attr: Attr::read(path, info)?,
            node: guest_stat::read_named(path, c"user.pvisor.virtual_node")?,
            size,
            extents,
        })
    }
}

impl Replica {
    pub(in crate::root_stage) fn export(&self, root: &Path) -> io::Result<[u8; 32]> {
        if !self.stage.view.records().is_empty() {
            return Err(invalid("checkpoint still has pending records"));
        }
        let mut pack = Pack {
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
                    let leaf = if info.is_symlink() {
                        #[cfg(target_os = "linux")]
                        let owner =
                            crate::devices::virtio::fs::wal_symlink_owner(&self.upper(), &src)?;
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
                            let leaf = pack.regular(&src, &info);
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
        binding.update(hash.finalize());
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
        Ok(Self {
            file,
            index,
            data_len,
        })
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
                    attr.apply(&path)?;
                }
                Leaf::Alias(n) => fs::hard_link(
                    paths
                        .get(*n)
                        .ok_or_else(|| invalid("bad checkpoint hard link"))?,
                    &path,
                )?,
                Leaf::Symlink {
                    target,
                    owner,
                    times,
                } => {
                    std::os::unix::fs::symlink(target, &path)?;
                    #[cfg(not(target_os = "linux"))]
                    let _ = owner;
                    #[cfg(target_os = "linux")]
                    crate::devices::virtio::fs::record_wal_symlink(
                        &scratch.path().join("tree/upper"),
                        &path,
                        *owner,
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
