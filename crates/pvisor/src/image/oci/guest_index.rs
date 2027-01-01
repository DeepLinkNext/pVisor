//! Opt-in, import-scoped PVIOCIM1 for branchable ephemeral OCI roots.
//! Only trusted importer paths enter the host table. A guest supplies an ID,
//! never a path. The complete file (including that table) is fork-bound.
use super::{Change, Whiteout, prefix};
use crate::image::store::LocalStore;
use anyhow::{Context, Result, ensure};
use pvisor_overlay_core::backend::{self, ImageObjects, MappedImage, UnixIdentity};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

const CACHE: &str = "oci-prefix-meta-v2";
const INDEX: &str = "oci-guest-v1";
const MAX: usize = 64 << 20;
const MAX_PATHS: usize = 500_000;
const ROW: usize = 48;
const ALIGN: usize = 16 << 10;
type Identity = (u64, u64);

fn directory(path: &Path) -> Result<Identity> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_dir() && path.canonicalize()? == path,
        "invalid image directory"
    );
    Ok((m.dev(), m.ino()))
}

fn persist(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("missing image owner")?)?;
    file.write_all(data)?;
    file.write_all(&Sha256::digest(data))?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o400))?;
    file.as_file().sync_data()?;
    file.persist_noclobber(path)?;
    Ok(())
}

fn private_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file()
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o777 == 0o400
            && m.nlink() == 1
            && (32..=(3 * MAX) as u64).contains(&m.len()),
        "invalid OCI index file"
    );
    Ok(file)
}

#[derive(bincode::Encode, bincode::Decode)]
struct Entry {
    upper: bool,
    ino: u64,
    size: u64,
    sectors: u32,
    mtime: u64,
    nanos: u32,
    ctime: i64,
    ctime_ns: i64,
    uid: u32,
    gid: u32,
    mode: u32,
    links: u32,
    target: String,
}
impl Entry {
    fn kind(&self) -> u32 {
        self.mode & libc::S_IFMT
    }

    // Called only on the private, quiescent tree after extraction, in
    // component order with every parent already checked to be a directory.
    fn inspect(path: &Path, upper: bool, device: u64) -> Result<Self> {
        let m = fs::symlink_metadata(path)?;
        ensure!(
            m.dev() == device && m.uid() == unsafe { libc::geteuid() },
            "foreign image entry"
        );
        ensure!(
            m.is_dir() || m.is_file() || m.is_symlink(),
            "special image entry"
        );
        let mut id = UnixIdentity {
            uid: m.uid(),
            gid: m.gid(),
            mode: m.mode(),
        };
        let mut target = String::new();
        if m.is_symlink() {
            target = fs::read_link(path)?
                .into_os_string()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF8 target"))?;
            ensure!(
                m.nlink() == 1 && !target.is_empty() && target.len() <= 16384,
                "invalid symlink"
            );
        } else {
            match pvisor_overlay_core::sys::get_xattr(
                path,
                OsStr::new(pvisor_overlay_core::OVERRIDE_STAT_XATTR),
            ) {
                Ok(raw) => id = UnixIdentity::parse(&raw)?,
                Err(e) if e.raw_os_error() == Some(libc::ENODATA) && m.is_dir() => (),
                Err(e) => return Err(e.into()),
            }
            ensure!(
                id.mode & libc::S_IFMT == m.mode() & libc::S_IFMT,
                "logical type mismatch"
            );
        }
        Ok(Self {
            upper,
            ino: m.ino(),
            size: m.len(),
            sectors: m.blocks().try_into()?,
            mtime: m.mtime().try_into()?,
            nanos: m.mtime_nsec().try_into()?,
            ctime: m.ctime(),
            ctime_ns: m.ctime_nsec(),
            uid: id.uid,
            gid: id.gid,
            mode: id.mode,
            links: m.nlink().try_into()?,
            target,
        })
    }
}

type Tree = BTreeMap<PathBuf, Entry>;
#[derive(Default)]
struct Plan {
    tree: Tree,
    touched: BTreeSet<PathBuf>,
    path_bytes: usize,
}

impl Plan {
    fn touch(&mut self, path: &Path) -> Result<()> {
        let path = super::clean_relative(path)?;
        ensure!(
            path.to_str().is_some()
                && path.as_os_str().len() < 4096
                && path.components().count() <= 128,
            "unsupported image path"
        );
        for part in path.ancestors() {
            if !self.touched.insert(part.to_owned()) {
                break;
            }
            self.path_bytes += part.as_os_str().len();
            ensure!(
                self.path_bytes <= MAX && self.touched.len() <= MAX_PATHS,
                "image path budget"
            );
        }
        Ok(())
    }

    fn record(&mut self, change: Change<'_>) -> Result<()> {
        let (path, opaque) = match change {
            Change::Entry(path) => return self.touch(path),
            Change::Delete(Whiteout::Remove(path)) => (path, false),
            Change::Delete(Whiteout::Opaque(path)) => (path, true),
        };
        let mut removed = BTreeSet::new();
        for p in self
            .tree
            .range(path.clone()..)
            .map(|(k, _)| k)
            .take_while(|p| p.starts_with(path))
            .chain(
                self.touched
                    .range(path.clone()..)
                    .take_while(|p| p.starts_with(path)),
            )
        {
            if !opaque || p != path {
                removed.insert(p.clone());
            }
        }
        for p in removed {
            self.tree.remove(&p);
            self.touched.remove(&p);
        }
        if let Some(parent) = path
            .parent()
            .filter(|p| self.tree.contains_key(*p) || self.touched.contains(*p))
        {
            self.touch(parent)?;
        }
        if opaque && (self.tree.contains_key(path) || self.touched.contains(path)) {
            self.touch(path)?;
        }
        Ok(())
    }

    fn refresh(&mut self, root: &Path, upper: bool) -> Result<()> {
        let (device, _) = directory(root)?;
        self.touch(Path::new(""))?;
        for path in std::mem::take(&mut self.touched) {
            if let Some(parent) = path.parent() {
                ensure!(
                    self.tree
                        .get(parent)
                        .is_some_and(|v| v.kind() == libc::S_IFDIR),
                    "entry below a non-directory"
                );
            }
            let full = root.join(&path);
            if upper
                && self
                    .tree
                    .get(&path)
                    .is_some_and(|e| e.kind() == libc::S_IFDIR)
                && fs::symlink_metadata(&full).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                continue;
            }
            let entry = Entry::inspect(&full, upper, device)
                .with_context(|| format!("inspect {}", path.display()))?;
            self.tree.insert(path, entry);
        }
        ensure!(self.tree.len() <= MAX_PATHS, "image entry budget");
        self.path_bytes = 0;
        Ok(())
    }
}

pub(super) struct Import(Option<Plan>);

impl Import {
    pub(super) fn new(eligible: bool) -> Result<Self> {
        let enabled = eligible
            && crate::env::cache::experiment_setting(
                "PVISOR_OCI_GUEST_INDEX",
                crate::env::os("PVISOR_OCI_GUEST_INDEX").as_deref(),
            )?;
        Ok(Self(enabled.then(Plan::default)))
    }

    // No partial namespace is ever exposed. Before publication an unsuitable
    // import keeps the entire ordinary virtio-fs path, including all aliases.
    fn update(&mut self, f: impl FnOnce(&mut Plan) -> Result<()>) {
        if let Some(plan) = self.0.as_mut()
            && let Err(e) = f(plan)
        {
            eprintln!("pvisor-oci-index fallback {e:#}");
            self.0 = None;
        }
    }

    pub(super) fn record(&mut self, change: Change<'_>) {
        self.update(|plan| plan.record(change));
    }

    pub(super) fn reset_flat(&mut self) {
        self.update(|plan| {
            *plan = Plan::default();
            Ok(())
        });
    }

    pub(super) fn save_prefix(&mut self, root: &Path) {
        self.update(|plan| {
            let started = Instant::now();
            plan.refresh(root, false)?;
            let buf = bincode::encode_to_vec(
                (directory(root)?, &plan.tree),
                bincode::config::standard(),
            )?;
            ensure!(buf.len() <= MAX, "prefix metadata budget");
            persist(&root.parent().context("missing prefix")?.join(CACHE), &buf)?;
            eprintln!(
                "pvisor-oci-index prefix entries={} ms={}",
                plan.tree.len(),
                started.elapsed().as_millis()
            );
            Ok(())
        });
    }

    pub(super) fn start_suffix(&mut self, base: &prefix::Prefix) {
        self.update(|plan| {
            if base.reused {
                let file =
                    private_file(&base.root.parent().context("missing prefix")?.join(CACHE))?;
                let len = usize::try_from(file.metadata()?.len())? - 32;
                ensure!(len <= MAX, "prefix metadata budget");
                let mut buf = vec![0; len + 32];
                file.read_exact_at(&mut buf, 0)?;
                let (body, digest) = buf.split_at(len);
                ensure!(
                    &Sha256::digest(body)[..] == digest,
                    "invalid prefix checksum"
                );
                let ((id, tree), used): ((Identity, Tree), _) = bincode::decode_from_slice(
                    body,
                    bincode::config::standard().with_limit::<{ 4 * MAX }>(),
                )?;
                ensure!(
                    used == len && directory(&base.root)? == id,
                    "foreign prefix metadata"
                );
                plan.tree = tree;
            }
            // PrefixView seeds the whole hardlink group in the private upper.
            let seeded: Vec<_> = plan
                .tree
                .iter()
                .filter(|(_, e)| e.kind() == libc::S_IFREG && e.links > 1)
                .map(|(p, _)| p.clone())
                .collect();
            for path in seeded {
                plan.touch(&path)?;
            }
            Ok(())
        });
    }

    pub(super) fn publish_flat(&mut self, root: &Path) {
        self.publish(root, None);
    }

    pub(super) fn publish_view(
        &mut self,
        root: &Path,
        base: &prefix::Prefix,
        view: &super::PrefixView,
    ) {
        self.publish(root, Some((base, view.upper_path())));
    }

    fn publish(&mut self, root: &Path, view: Option<(&prefix::Prefix, &Path)>) {
        self.update(|plan| {
            let started = Instant::now();
            let touched = plan.touched.len();
            // Unsupported kernels must select the original path before boot.
            confined(
                &File::open(root.parent().context("missing root parent")?)?,
                b".",
                libc::O_DIRECTORY | libc::O_RDONLY,
            )?;
            let mut roots = vec![directory(root)?];
            let split = if let Some((base, upper)) = view {
                plan.refresh(upper, true)?;
                roots.extend([directory(&base.root)?, directory(upper)?]);
                Some((
                    base.key.clone(),
                    upper
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(OsStr::to_str)
                        .context("invalid upper owner")?
                        .to_owned(),
                ))
            } else {
                plan.refresh(root, false)?;
                None
            };
            let manifest = root
                .file_name()
                .and_then(OsStr::to_str)
                .context("invalid manifest")?
                .to_owned();
            let mut binding = Binding {
                manifest,
                roots,
                split,
                mapped: 0,
                count: 0,
            };
            let bytes = encode(&plan.tree, &mut binding)?;
            let owner = root.ancestors().nth(3).context("missing import")?;
            persist(&owner.join(INDEX), &bytes)?;
            eprintln!(
                "pvisor-oci-index published entries={} refresh={} mapped={} total={} ms={}",
                plan.tree.len(),
                touched,
                binding.mapped,
                bytes.len(),
                started.elapsed().as_millis()
            );
            Ok(())
        });
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    manifest: String,
    roots: Vec<Identity>,
    split: Option<(String, String)>,
    mapped: usize,
    count: usize,
}

fn put(dst: &mut Vec<u8>, values: &[u32]) {
    for v in values {
        dst.extend_from_slice(&v.to_le_bytes());
    }
}

struct Node<'a> {
    entry: &'a Entry,
    path: &'a Path,
    parent: u32,
    children: Vec<(&'a str, u32)>,
    links: u32,
}

fn encode(tree: &Tree, binding: &mut Binding) -> Result<Vec<u8>> {
    let mut nodes: Vec<Node<'_>> = Vec::new();
    let mut aliases = HashMap::new();
    let mut directories = HashMap::new();
    for (path, entry) in tree {
        let path = path.as_path();
        let (parent, name) = if let Some(p) = path.parent() {
            let parent = *directories.get(p).context("missing parent")?;
            let name = path
                .file_name()
                .and_then(OsStr::to_str)
                .context("invalid name")?;
            ensure!(name.len() <= 255, "filename too long");
            (parent, name)
        } else {
            ensure!(
                nodes.is_empty() && entry.kind() == libc::S_IFDIR,
                "invalid root"
            );
            (1u32, "")
        };
        let is_dir = entry.kind() == libc::S_IFDIR;
        let next = u32::try_from(nodes.len() + 1)?;
        let id = if entry.kind() == libc::S_IFREG && entry.links > 1 {
            *aliases.entry((entry.upper, entry.ino)).or_insert(next)
        } else {
            next
        };
        if id == next {
            nodes.push(Node {
                entry,
                path,
                parent,
                children: Vec::new(),
                links: if is_dir { 2 } else { 1 },
            });
            if is_dir {
                directories.insert(path, id);
            }
        } else {
            nodes[id as usize - 1].links += 1;
        }
        if !name.is_empty() {
            let dir = &mut nodes[parent as usize - 1];
            dir.children.push((name, id));
            if is_dir {
                dir.links += 1;
            }
        }
    }
    ensure!(!nodes.is_empty(), "empty image");
    let mut data = b"PVIOCIM1".to_vec();
    binding.count = nodes.len();
    put(
        &mut data,
        &[nodes.len().try_into()?, (tree.len() - 1).try_into()?],
    );
    let mut dirents = Vec::new();
    let mut strings = Vec::new();
    let mut objects = Vec::new();
    let mut paths = Vec::new();
    for mut node in nodes {
        let e = node.entry;
        if e.kind() == libc::S_IFREG {
            ensure!(node.links == e.links, "incomplete hardlink group");
            let path = node.path.as_os_str().as_bytes();
            for value in [e.ino, e.size, e.ctime as u64, e.ctime_ns as u64] {
                objects.extend_from_slice(&value.to_le_bytes());
            }
            put(
                &mut objects,
                &[
                    paths.len().try_into()?,
                    path.len().try_into()?,
                    u32::from(e.upper),
                    0,
                ],
            );
            paths.extend_from_slice(path);
        } else {
            objects.resize(objects.len() + ROW, 0);
        }
        data.extend_from_slice(&e.size.to_le_bytes());
        data.extend_from_slice(&e.mtime.to_le_bytes());
        put(
            &mut data,
            &[
                e.nanos,
                e.mode,
                e.uid,
                e.gid,
                node.links,
                node.parent,
                (dirents.len() / 12).try_into()?,
                node.children.len().try_into()?,
                strings.len().try_into()?,
                e.target.len().try_into()?,
                e.sectors,
                0,
            ],
        );
        strings.extend_from_slice(e.target.as_bytes());
        node.children.sort_unstable_by_key(|&(name, _)| name);
        for (name, id) in node.children {
            put(
                &mut dirents,
                &[id, strings.len().try_into()?, name.len().try_into()?],
            );
            strings.extend_from_slice(name.as_bytes());
        }
        ensure!(
            data.len() + dirents.len() + strings.len() <= MAX && paths.len() <= MAX,
            "OCI index budget"
        );
    }
    data.extend(dirents);
    data.extend(strings);
    binding.mapped = data.len().next_multiple_of(ALIGN);
    data.resize(binding.mapped, 0);
    data.extend(objects);
    data.extend(paths);
    let trailer = serde_json::to_vec(binding)?;
    data.extend(&trailer);
    put(&mut data, &[trailer.len().try_into()?]);
    Ok(data)
}

struct Reader {
    index: Arc<File>,
    roots: Vec<File>,
    mapped: usize,
    count: usize,
    end: usize,
}

fn invalid() -> io::Error {
    io::Error::from_raw_os_error(libc::EIO)
}

// The source is pinned by a private import lease. Confine every lookup even
// if the owner accidentally replaces a directory or installs a symlink.
fn confined(root: &File, path: &[u8], flags: i32) -> io::Result<File> {
    let name = CString::new(path).map_err(|_| invalid())?;
    // SAFETY: open_how is a plain C structure with zeroed extension fields.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
    // SAFETY: the directory, name and initialized open_how outlive openat2.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful openat2 transfers exactly one new fd.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

impl ImageObjects for Reader {
    fn read(&self, object: u64, offset: u64, size: u32, sink: &mut dyn Write) -> io::Result<usize> {
        let id = usize::try_from(object)
            .ok()
            .filter(|id| (1..=self.count).contains(id))
            .ok_or_else(invalid)?;
        let mut row = [0; ROW];
        self.index
            .read_exact_at(&mut row, (self.mapped + (id - 1) * ROW) as u64)?;
        let wide = |n: usize| u64::from_le_bytes(row[n..n + 8].try_into().unwrap());
        let word = |n: usize| u32::from_le_bytes(row[n..n + 4].try_into().unwrap()) as usize;
        let start = self.mapped + self.count * ROW + word(32);
        let len = word(36);
        if !(1..4096).contains(&len) || start + len > self.end {
            return Err(invalid());
        }
        let root = self.roots.get(word(40)).ok_or_else(invalid)?;
        let mut path = [0u8; 4096];
        self.index.read_exact_at(&mut path[..len], start as u64)?;
        let file = confined(root, &path[..len], libc::O_RDONLY)?;
        let m = file.metadata()?;
        if !m.is_file()
            || m.ino() != wide(0)
            || m.len() != wide(8)
            || m.ctime() as u64 != wide(16)
            || m.ctime_nsec() as u64 != wide(24)
        {
            return Err(io::Error::from_raw_os_error(libc::ESTALE));
        }
        let count = m.len().saturating_sub(offset).min(size as u64) as usize;
        let mut buf = [0u8; 16384];
        let mut done = 0;
        while done < count {
            let n = buf.len().min(count - done);
            file.read_exact_at(&mut buf[..n], offset + done as u64)?;
            sink.write_all(&buf[..n])?;
            done += n;
        }
        Ok(count)
    }
}

fn load(
    store: &LocalStore,
    root: &Path,
    manifest: &str,
    index: File,
) -> Result<(MappedImage, Vec<PathBuf>)> {
    let size = usize::try_from(index.metadata()?.len())?;
    ensure!(size >= ALIGN + ROW + 36, "short image index");
    let mut check = Sha256::new();
    let mut buf = [0; 65536];
    for start in (0..size - 32).step_by(buf.len()) {
        let n = buf.len().min(size - 32 - start);
        index.read_exact_at(&mut buf[..n], start as u64)?;
        check.update(&buf[..n]);
    }
    let mut tail = [0; 36];
    index.read_exact_at(&mut tail, (size - 36) as u64)?;
    ensure!(
        check.finalize()[..] == tail[4..],
        "OCI guest index checksum mismatch"
    );
    let len = u32::from_le_bytes(tail[..4].try_into()?) as usize;
    ensure!(len <= 4096 && len < size - 36, "bad OCI index trailer");
    let end = size - 36 - len;
    let mut raw = vec![0; len];
    index.read_exact_at(&mut raw, end as u64)?;
    let b: Binding = serde_json::from_slice(&raw)?;
    ensure!(
        b.manifest == manifest
            && b.roots.first() == Some(&directory(root)?)
            && (1..=MAX_PATHS).contains(&b.count)
            && (ALIGN..=MAX).contains(&b.mapped)
            && b.mapped.is_multiple_of(ALIGN)
            && b.mapped + ROW * b.count <= end,
        "foreign OCI index"
    );
    let paths = if let Some((key, upper)) = b.split {
        let id = upper
            .strip_prefix("prefix-view-")
            .context("invalid upper directory")?;
        ensure!(
            uuid::Uuid::parse_str(id)?.to_string() == id,
            "invalid upper identity"
        );
        let base = prefix::reopen(store, &key).context("reopen recorded OCI prefix")?;
        vec![
            base.root,
            root.ancestors()
                .nth(3)
                .context("missing owner")?
                .join(upper)
                .join("upper"),
        ]
    } else {
        vec![root.to_owned()]
    };
    ensure!(
        b.roots.len() == if paths.len() == 1 { 1 } else { 3 },
        "invalid root count"
    );
    let mut roots = Vec::new();
    for (p, identity) in paths.iter().zip(&b.roots[b.roots.len() - paths.len()..]) {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(p)
            .context("pin OCI backing directory")?;
        let m = dir.metadata()?;
        ensure!((m.dev(), m.ino()) == *identity, "OCI backing changed");
        roots.push(dir);
    }
    let index = Arc::new(index);
    let objects = Arc::new(Reader {
        index: index.clone(),
        roots,
        mapped: b.mapped,
        count: b.count,
        end,
    });
    Ok((
        MappedImage {
            index,
            len: b.mapped,
            objects,
        },
        paths,
    ))
}

pub(crate) fn attach(
    pool: &Path,
    root: &Path,
    digest: &str,
) -> Result<Option<(backend::NativeImageLease, Vec<PathBuf>)>> {
    let owner = root.ancestors().nth(3).context("missing import")?;
    let path = owner.join(INDEX);
    if !path.try_exists()? {
        return Ok(None);
    }
    // The VMM self-exec opens the container store independently. Its
    // default images directory may differ from the original OCI store.
    let home = pool.parent().context("missing recorded OCI image store")?;
    let store = LocalStore {
        root: home.to_owned(),
    };
    ensure!(
        store.pool() == pool && home.is_absolute() && home.canonicalize()? == home,
        "invalid recorded OCI image store"
    );
    let started = Instant::now();
    let (image, paths) = load(
        &store,
        root,
        super::digest_hex(digest)?,
        private_file(&path)?,
    )?;
    eprintln!(
        "pvisor-oci-index bound mapped={} us={}",
        image.len,
        started.elapsed().as_micros()
    );
    Ok(Some((backend::attach_native_image(root, image)?, paths)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use std::os::unix::fs::symlink;

    fn enabled() -> Import {
        Import(Some(Plan::default()))
    }

    #[rstest]
    #[case(false)]
    #[case(true)]
    fn guest_index_remove_and_opaque_respect_components(#[case] opaque: bool) {
        let mut plan = Plan::default();
        for name in ["p/a", "p/b/c", "pp/a"] {
            plan.touch(Path::new(name)).unwrap();
        }
        let cut = if opaque {
            Whiteout::Opaque("p".into())
        } else {
            Whiteout::Remove("p".into())
        };
        plan.record(Change::Delete(&cut)).unwrap();
        assert_eq!(plan.touched.contains(Path::new("p")), opaque);
        assert!(!plan.touched.contains(Path::new("p/a")));
        assert!(!plan.touched.contains(Path::new("p/b/c")));
        assert!(plan.touched.contains(Path::new("pp/a")));
        plan.touch(Path::new("p/new")).unwrap();
        assert!(plan.touched.contains(Path::new("p/new")));
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, LocalStore, String) {
        let dir = tempfile::tempdir().unwrap();
        let hex = "a".repeat(64);
        let root = dir
            .path()
            .canonicalize()
            .unwrap()
            .join("rootfs-v3/sha256")
            .join(&hex);
        fs::create_dir_all(&root).unwrap();
        let store = LocalStore {
            root: dir.path().to_owned(),
        };
        let mut plan = enabled();
        let file = root.join("a");
        fs::write(&file, b"hello").unwrap();
        super::super::metadata::set_image_identity(&file, 42, 61, 0o640).unwrap();
        fs::hard_link(&file, root.join("b")).unwrap();
        symlink("b", root.join("link")).unwrap();
        for name in ["link", "b", "a"] {
            plan.record(Change::Entry(Path::new(name)));
        }
        plan.publish_flat(&root);
        (dir, root, store, hex)
    }

    #[rstest]
    fn guest_index_layout_aliases_identity_and_bounded_reads() {
        let (dir, root, store, hex) = fixture();
        let raw = fs::read(dir.path().join(INDEX)).unwrap();
        let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
        assert_eq!(&raw[..8], b"PVIOCIM1");
        assert_eq!((word(8), word(12)), (3, 3));
        let file = 16 + 64;
        for (i, path) in ["", "a", "link"].into_iter().enumerate() {
            let stat = fs::symlink_metadata(root.join(path)).unwrap();
            assert_eq!(u64::from(word(16 + 64 * i + 56)), stat.blocks());
            assert_eq!(word(16 + 64 * i + 60), 0);
        }
        assert_eq!(
            (
                word(file + 20),
                word(file + 24),
                word(file + 28),
                word(file + 32)
            ),
            (libc::S_IFREG | 0o640, 42, 61, 2)
        );
        let dents = 16 + 3 * 64;
        assert_eq!((word(dents), word(dents + 12), word(dents + 24)), (2, 2, 3));
        let lease = attach(&store.pool(), &root, &format!("sha256:{hex}"))
            .unwrap()
            .unwrap();
        assert!(attach(&store.pool(), &root, &format!("sha256:{hex}")).is_err());
        let img = backend::native_image(&root).unwrap().unwrap();
        assert!(
            !backend::native_image(root.parent().unwrap())
                .unwrap()
                .is_some()
        );
        drop(lease);
        assert!(backend::native_image(&root).unwrap().is_none());
        let mut data = Vec::new();
        assert_eq!(img.objects.read(2, 1, 3, &mut data).unwrap(), 3);
        assert_eq!(data, b"ell");
        assert_eq!(
            img.objects.read(2, u64::MAX, u32::MAX, &mut data).unwrap(),
            0
        );
        for bad in [0, 1, 3, 4, u64::MAX] {
            assert!(img.objects.read(bad, 0, 10, &mut data).is_err());
        }
        fs::rename(root.join("a"), root.join("old")).unwrap();
        symlink("b", root.join("a")).unwrap();
        assert!(img.objects.read(2, 0, 20, &mut data).is_err());
        assert_eq!(data, b"ell");
    }

    #[rstest]
    fn guest_index_rejects_foreign_manifest_and_corrupt_table() {
        let (dir, root, store, hex) = fixture();
        let path = dir.path().join(INDEX);
        assert!(load(&store, &root, &"b".repeat(64), private_file(&path).unwrap()).is_err());
        let mut bytes = fs::read(&path).unwrap();
        bytes[ALIGN + ROW] ^= 1;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(load(&store, &root, &hex, private_file(&path).unwrap()).is_err());
    }

    #[rstest]
    fn guest_index_prefix_reuse_and_upper_shadow() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("base");
        let upper = tmp.path().canonicalize().unwrap().join("upper");
        for d in [&root, &upper] {
            fs::create_dir(d).unwrap();
        }
        for (d, name) in [
            (&root, "old"),
            (&root, "same"),
            (&root, "keep"),
            (&upper, "same"),
        ] {
            let path = d.join(name);
            fs::write(&path, name).unwrap();
            super::super::metadata::set_image_identity(&path, 1, 2, 0o644).unwrap();
        }
        let mut p = enabled();
        for name in ["same", "old", "keep"] {
            p.record(Change::Entry(Path::new(name)));
        }
        p.save_prefix(&root);
        let mut reuse = enabled();
        reuse.start_suffix(&prefix::Prefix {
            root,
            key: "d".repeat(64),
            len: 22,
            reused: true,
        });
        reuse.record(Change::Delete(&Whiteout::Remove("old".into())));
        reuse.record(Change::Entry(Path::new("same")));
        let plan = reuse.0.as_mut().unwrap();
        plan.refresh(&upper, true).unwrap();
        assert!(!plan.tree.contains_key(Path::new("old")));
        assert!(!plan.tree[Path::new("keep")].upper);
        assert!(plan.tree[Path::new("same")].upper);
    }

    #[rstest]
    fn guest_index_ineligible_tree_is_never_partly_published() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp
            .path()
            .canonicalize()
            .unwrap()
            .join("rootfs-v3/sha256")
            .join("a".repeat(64));
        fs::create_dir_all(&root).unwrap();
        symlink("..", root.join("bad")).unwrap();
        let mut plan = enabled();
        plan.record(Change::Entry(Path::new("bad/escape")));
        plan.publish_flat(&root);
        assert!(!tmp.path().join(INDEX).exists());
        assert!(plan.0.is_none());
    }
}
