//! PVIOCIM1 for branchable OCI roots and pinned, read-only Stage views.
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
#[cfg(feature = "lsm-stage")]
#[path = "../../../../../guest/kernel/kernel/core/src/fs/fs_impls/virtiofs/wal_attrs.rs"]
mod wal_attrs;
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
    let (mut data, nodes) = encode_namespace(tree, &HashMap::new())?;
    binding.count = nodes.len();
    binding.mapped = data.len();
    let mut objects = Vec::new();
    let mut paths = Vec::new();
    for node in nodes {
        let e = node.entry;
        if e.kind() == libc::S_IFREG {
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
            ensure!(paths.len() <= MAX, "OCI index budget");
        } else {
            objects.resize(objects.len() + ROW, 0);
        }
    }
    data.extend(objects);
    data.extend(paths);
    let trailer = serde_json::to_vec(binding)?;
    data.extend(&trailer);
    put(&mut data, &[trailer.len().try_into()?]);
    Ok(data)
}

// Only these bytes are guest-visible. Each producer binds object IDs separately.
fn encode_namespace<'a>(
    tree: &'a Tree,
    attrs: &HashMap<u64, Vec<u8>>,
) -> Result<(Vec<u8>, Vec<Node<'a>>)> {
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
    let extended = !attrs.is_empty()
        || nodes
            .iter()
            .any(|n| matches!(n.entry.kind(), libc::S_IFIFO | libc::S_IFSOCK));
    let mut data = if extended { b"PVSTGIM1" } else { b"PVIOCIM1" }.to_vec();
    put(
        &mut data,
        &[nodes.len().try_into()?, (tree.len() - 1).try_into()?],
    );
    let mut dirents = Vec::new();
    let mut strings = Vec::new();
    for node in &mut nodes {
        let e = node.entry;
        let extra = attrs.get(&e.ino).map_or(e.target.as_bytes(), Vec::as_slice);
        if e.kind() == libc::S_IFREG {
            ensure!(node.links == e.links, "incomplete hardlink group");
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
                extra.len().try_into()?,
                e.sectors,
                0,
            ],
        );
        strings.extend_from_slice(extra);
        node.children.sort_unstable_by_key(|&(name, _)| name);
        for (name, id) in std::mem::take(&mut node.children) {
            put(
                &mut dirents,
                &[id, strings.len().try_into()?, name.len().try_into()?],
            );
            strings.extend_from_slice(name.as_bytes());
        }
        ensure!(
            data.len() + dirents.len() + strings.len() <= MAX,
            "OCI index budget"
        );
    }
    data.extend(dirents);
    data.extend(strings);
    data.resize(data.len().next_multiple_of(ALIGN), 0);
    Ok((data, nodes))
}

#[cfg(feature = "lsm-stage")]
struct StageObjects {
    pack: crate::StagePack,
    files: Vec<Option<PathBuf>>,
}

#[cfg(feature = "lsm-stage")]
impl ImageObjects for StageObjects {
    fn read(&self, object: u64, offset: u64, size: u32, sink: &mut dyn Write) -> io::Result<usize> {
        let path = usize::try_from(object)
            .ok()
            .and_then(|id| id.checked_sub(1))
            .and_then(|index| self.files.get(index))
            .and_then(Option::as_ref)
            .ok_or_else(invalid)?;
        let data = self.pack.read(path)?.ok_or_else(invalid)?;
        let start = offset.min(data.len() as u64) as usize;
        let count = (data.len() - start).min(size as usize);
        sink.write_all(&data[start..start + count])?;
        Ok(count)
    }
}

#[cfg(feature = "lsm-stage")]
fn stage_mode_supported(mode: u32) -> bool {
    // On directories SGID controls group inheritance, not execution privileges.
    mode & 0o4000 == 0 && (mode & 0o2000 == 0 || mode & libc::S_IFMT == libc::S_IFDIR)
}

#[cfg(feature = "lsm-stage")]
pub(crate) fn stage_xattr_supported(name: &[u8], size: usize) -> bool {
    wal_attrs::supported_file_xattr(name)
        && std::str::from_utf8(name).is_ok()
        && size <= wal_attrs::FILE_XATTR_MAX
}

/// Build a `PVIOCIM1` (or `PVSTGIM1` for endpoints and file xattrs) index for a fully authorized, typed
/// Stage Pack. The caller must grant access to the entire namespace and keep
/// backing storage immutable for the returned object's lifetime. Requires a
/// private host scratch directory. No VM is launched or mapping installed.
/// Rejects incomplete metadata, non-UTF-8 names or targets, unsupported
/// xattrs, set-ID files, and timestamps or sizes outside the guest format.
#[cfg(feature = "lsm-stage")]
pub fn mapped_stage_pack(pack: crate::StagePack, scratch: &Path) -> Result<MappedImage> {
    ensure!(
        pack.len() <= MAX_PATHS,
        "stage namespace exceeds guest limit"
    );
    let mut tree = Tree::new();
    let mut groups = HashMap::new();
    let mut attrs = HashMap::new();
    let mut total = 0;
    for path in pack.paths() {
        total += path.as_os_str().len();
        ensure!(
            total <= MAX
                && path.to_str().is_some()
                && path.as_os_str().len() < 4096
                && path.components().count() <= 128,
            "unsupported stage path"
        );
        let metadata = pack
            .metadata(path)?
            .context("stage path has no inode attributes")?;
        ensure!(
            stage_mode_supported(metadata.mode),
            "stage attributes cannot be represented safely"
        );
        let target = String::from_utf8(metadata.target.unwrap_or_default())?;
        ensure!(target.len() <= 16384, "stage symlink target too long");
        let mut ino = (tree.len() + 1) as u64;
        if let Some(group) = metadata.link_group {
            let (first, count) = groups.entry(group).or_insert((ino, 0u32));
            ino = *first;
            *count += 1;
        }
        if !metadata.xattrs.is_empty() {
            ensure!(
                metadata.mode & libc::S_IFMT == libc::S_IFREG,
                "expected regular file xattrs"
            );
            let mut encoded = Vec::new();
            for (name, value) in metadata.xattrs {
                ensure!(
                    stage_xattr_supported(&name, value.len()),
                    "unsupported stage file xattr"
                );
                total += 4 + name.len() + value.len();
                ensure!(total <= MAX, "stage attribute budget");
                encoded.extend_from_slice(&(name.len() as u16).to_le_bytes());
                encoded.extend_from_slice(&(value.len() as u16).to_le_bytes());
                encoded.extend(name);
                encoded.extend(value);
            }
            attrs.insert(ino, encoded);
        }
        tree.insert(
            path.to_owned(),
            Entry {
                upper: false,
                ino,
                size: metadata.size,
                sectors: metadata.blocks.try_into()?,
                mtime: metadata.mtime.try_into()?,
                nanos: metadata.nanos,
                ctime: 0,
                ctime_ns: 0,
                uid: metadata.uid,
                gid: metadata.gid,
                mode: metadata.mode,
                links: 1,
                target,
            },
        );
    }
    let links: HashMap<_, _> = groups.into_values().collect();
    for entry in tree.values_mut() {
        if let Some(&count) = links.get(&entry.ino) {
            entry.links = count;
        }
    }
    let (bytes, nodes) = encode_namespace(&tree, &attrs)?;
    let files = nodes
        .into_iter()
        .map(|node| (node.entry.kind() == libc::S_IFREG).then(|| node.path.to_owned()))
        .collect();
    let mut file = tempfile::NamedTempFile::new_in(scratch)?;
    file.write_all(&bytes)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o400))?;
    let index = private_file(file.path())?;
    ensure!(
        index.metadata()?.ino() == file.as_file().metadata()?.ino(),
        "stage index rebound"
    );
    file.close()?;
    Ok(MappedImage {
        index: Arc::new(index),
        len: bytes.len(),
        objects: Arc::new(StageObjects { pack, files }),
    })
}

/// Bind an authorized historical tree to `/pvisor-stage` in a fresh Linux
/// x86-64 RNGK VM. Call in the runner after preparing the guest command and
/// before serializing `guest`. Use an ordinary root without root WAL, DAX,
/// snapshots or the direct ring. The guest mountpoint must be absent or
/// an empty nonsymlink directory. Keep the store immutable and leased through
/// teardown; `scratch` must be private. No checkout or writable stage is created.
/// Errors consume the pack but leave the builder and launch message unchanged.
#[cfg(feature = "lsm-stage")]
pub fn attach_stage_pack(
    vm: &mut impl pvisor_vm::api::VmConfiguration,
    guest: &mut pvisor_init::api::GuestConfig,
    pack: crate::StagePack,
    scratch: &Path,
) -> Result<()> {
    attach_stage(vm, guest, pack, scratch, None)
}

/// Attach a pinned lower and private writable RNGK overlay. The runner takes
/// the exclusive writer lease. Authorize the complete `base`, keep `directory`
/// private and stable, and supply the last trusted global `minimum`. `save`
/// must durably record each new receipt before returning; barriers run serially
/// on a device worker. Each receipt is a complete upper against `base`, not a
/// host writeback or proof of execution success. On failure inspect the store
/// before retrying. The same launch constraints as `attach_stage_pack` apply.
#[cfg(feature = "lsm-stage")]
pub fn attach_writable_stage(
    vm: &mut impl pvisor_vm::api::VmConfiguration,
    guest: &mut pvisor_init::api::GuestConfig,
    directory: &Path,
    minimum: crate::StageRevision,
    base: crate::StageRevision,
    scratch: &Path,
    save: impl FnMut(crate::StageRevision) -> io::Result<()> + Send + 'static,
) -> Result<()> {
    let (pack, commit) = writable_stage(directory, minimum, base, save)?;
    attach_stage(vm, guest, pack, scratch, Some(commit))
}

#[cfg(feature = "lsm-stage")]
pub(crate) fn writable_stage(
    directory: &Path,
    minimum: crate::StageRevision,
    base: crate::StageRevision,
    mut save: impl FnMut(crate::StageRevision) -> io::Result<()> + Send + 'static,
) -> Result<(crate::StagePack, pvisor_vm::api::StageCommit)> {
    use pvisor_overlay_core::stage::lsm::{LsmStage, UpperEntry};
    use pvisor_vm::api::{StageContent, StageRequest};
    let mut store = LsmStage::open(directory, minimum)?;
    ensure!(
        store.revision(base.number())? == base,
        "foreign workspace base"
    );
    let pack = crate::StagePack::open(directory, base)?;
    let mut receipts = Vec::new();
    let commit: pvisor_vm::api::StageCommit = Box::new(move |request| {
        let nodes = match request {
            StageRequest::Publish(nodes) => nodes,
            StageRequest::Restore {
                barrier,
                path,
                data,
            } => {
                let receipt = *receipts.get(barrier).ok_or_else(invalid)?;
                *data = store.read(receipt, path)?.ok_or_else(invalid)?;
                return Ok(());
            }
        };
        let previous = receipts.last().copied().unwrap_or(base);
        let mut links = HashMap::new();
        for n in nodes {
            *links.entry(n.object).or_insert(0usize) += 1;
        }
        let mut entries = Vec::with_capacity(nodes.len());
        for n in nodes {
            let kind = n.mode & libc::S_IFMT;
            if !stage_mode_supported(n.mode)
                || n.path.to_str().is_none()
                || n.path.components().count() > 128
            {
                return Err(io::ErrorKind::Unsupported.into());
            }
            let regular = kind == libc::S_IFREG;
            let (data, size, source) = match n.data {
                StageContent::Bytes(bytes) => (bytes, bytes.len(), None),
                StageContent::Previous { path, size } => (&[][..], size, Some(path)),
            };
            let metadata = (n.mode != 0).then(|| crate::StageMetadata {
                mode: n.mode,
                uid: n.owner.0,
                gid: n.owner.1,
                size: size as u64,
                blocks: (size as u64).div_ceil(512),
                data_runs: None,
                mtime: n.mtime.as_secs() as i64,
                nanos: n.mtime.subsec_nanos(),
                target: (kind == libc::S_IFLNK).then(|| data.to_vec()),
                link_group: (regular && links[&n.object] > 1)
                    .then(|| Sha256::digest(n.object.to_le_bytes()).into()),
                xattrs: n
                    .xattrs
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            });
            entries.push((
                UpperEntry {
                    path: &n.path,
                    metadata,
                    data: if regular { data } else { &[] },
                    opaque: n.opaque,
                },
                source,
            ));
        }
        let receipt = store.publish_upper_reusing(base, previous, entries)?;
        save(receipt)?;
        receipts.push(receipt);
        Ok(())
    });
    Ok((pack, commit))
}

#[cfg(feature = "lsm-stage")]
fn attach_stage(
    vm: &mut impl pvisor_vm::api::VmConfiguration,
    guest: &mut pvisor_init::api::GuestConfig,
    pack: crate::StagePack,
    scratch: &Path,
    commit: Option<pvisor_vm::api::StageCommit>,
) -> Result<()> {
    use pvisor_init::api::{
        GuestValidation, Mount, STAGE_MOUNTPOINT, STAGE_TAG, WRITABLE_STAGE_TAG,
    };
    let mut next = guest.clone();
    next.mounts.push(Mount {
        tag: if commit.is_some() {
            WRITABLE_STAGE_TAG
        } else {
            STAGE_TAG
        }
        .into(),
        target: STAGE_MOUNTPOINT.into(),
        read_only: commit.is_none(),
        initialize: false,
        source_file: false,
    });
    next.validate()?;
    install_stage(vm, pack, scratch, commit)?;
    *guest = next;
    Ok(())
}

#[cfg(feature = "lsm-stage")]
pub(crate) fn install_stage(
    vm: &mut impl pvisor_vm::api::VmConfiguration,
    pack: crate::StagePack,
    scratch: &Path,
    commit: Option<pvisor_vm::api::StageCommit>,
) -> Result<()> {
    let MappedImage { index, objects, .. } = mapped_stage_pack(pack, scratch)?;
    vm.stage_filesystem(
        index,
        move |id, offset, size, sink| objects.read(id, offset, size, sink),
        commit,
    )?;
    Ok(())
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

    #[cfg(feature = "lsm-stage")]
    #[rstest]
    #[case(0o042775, true)]
    #[case(0o043770, true)]
    #[case(0o044755, false)]
    #[case(0o102755, false)]
    #[case(0o104755, false)]
    fn stage_pack_allows_group_inheritance_only_on_directories(
        #[case] mode: u32,
        #[case] supported: bool,
    ) {
        assert_eq!(stage_mode_supported(mode), supported);
    }

    #[test]
    fn guest_index_keeps_the_oci_object_table_outside_the_mapped_namespace() -> Result<()> {
        let entry = |mode, ino, size| Entry {
            upper: false,
            ino,
            size,
            sectors: 0,
            mtime: 1,
            nanos: 2,
            ctime: 3,
            ctime_ns: 4,
            uid: 5,
            gid: 6,
            mode,
            links: 1,
            target: String::new(),
        };
        let tree = Tree::from([
            (PathBuf::new(), entry(libc::S_IFDIR | 0o755, 7, 0)),
            (PathBuf::from("file"), entry(libc::S_IFREG | 0o644, 8, 9)),
        ]);
        let mut binding = Binding {
            manifest: "fixture".into(),
            roots: vec![],
            split: None,
            mapped: 0,
            count: 0,
        };
        let encoded = encode(&tree, &mut binding)?;
        assert_eq!(binding.count, 2);
        assert_eq!(binding.mapped, ALIGN);
        assert_eq!(&encoded[..16], b"PVIOCIM1\x02\0\0\0\x01\0\0\0");
        assert_eq!(&encoded[144..160], b"\x02\0\0\0\0\0\0\0\x04\0\0\0file");
        assert!(encoded[160..ALIGN + ROW].iter().all(|&byte| byte == 0));
        assert_eq!(&encoded[ALIGN + ROW..ALIGN + ROW + 8], &8u64.to_le_bytes());
        assert_eq!(&encoded[ALIGN + 2 * ROW..ALIGN + 2 * ROW + 4], b"file");
        Ok(())
    }

    #[cfg(feature = "lsm-stage")]
    #[test]
    fn stage_pack_guest_index_rejects_partial_and_non_utf8_namespaces() -> Result<()> {
        use pvisor_overlay_core::{
            OverlayCore,
            stage::lsm::{Edit, LsmStage},
        };
        let dir = tempfile::tempdir()?;
        let mut store = LsmStage::create(dir.path())?;
        let base = store.head();
        let plain = store.commit(&[Edit::Put(Path::new("file"), b"data")])?;
        let flat = store.compact_range(base, plain)?;
        assert!(mapped_stage_pack(crate::StagePack::open(dir.path(), flat)?, dir.path()).is_err());
        let lower = dir.path().join("lower");
        let upper = dir.path().join("upper");
        fs::create_dir(&lower)?;
        fs::create_dir(&upper)?;
        fs::write(lower.join(OsStr::from_bytes(b"bad-\xff")), b"data")?;
        let core = OverlayCore::open_existing(vec![lower], upper, None, vec![], None)?;
        let captured = store.capture_tree(&core)?;
        let flat = store.compact_range(base, captured)?;
        assert!(mapped_stage_pack(crate::StagePack::open(dir.path(), flat)?, dir.path()).is_err());
        Ok(())
    }

    #[cfg(feature = "lsm-stage")]
    #[test]
    fn stage_mount_projects_only_visible_delta_objects_and_keeps_launch_atomic() -> Result<()> {
        use pvisor_overlay_core::{OverlayCore, stage::lsm::LsmStage};
        let owner = tempfile::tempdir()?;
        let root = owner.path();
        let lower = root.join("lower");
        let upper = root.join("upper");
        fs::create_dir_all(lower.join("cache"))?;
        fs::create_dir(&upper)?;
        fs::write(lower.join("cache/invisible"), b"masked")?;
        fs::write(lower.join("removed"), b"old")?;
        fs::write(lower.join("keep"), b"base")?;
        let core =
            OverlayCore::open_existing(vec![lower.clone()], upper.clone(), None, vec![], None)?;
        let mut store = LsmStage::create_segmented(root)?;
        let genesis = store.head();
        let captured = store.capture_tree(&core)?;
        let base = store.compact_range(genesis, captured)?;
        fs::write(upper.join(".wh.removed"), b"")?;
        let first = store.capture_delta(base, &core)?;
        let second = root.join("second");
        fs::create_dir_all(second.join("cache"))?;
        fs::write(second.join("cache/.wh..wh..opq"), b"")?;
        fs::write(second.join("cache/new"), b"fresh")?;
        let next = OverlayCore::open_existing(vec![lower], second, None, vec![], None)?;
        let tip = store.capture_delta(first, &next)?;
        drop(store);
        let pack = || crate::StagePack::open(root, tip);
        let image = mapped_stage_pack(pack()?, root)?;
        let mut bytes = vec![0; image.len];
        image.index.read_exact_at(&mut bytes, 0)?;
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into()?), 4);
        for hidden in ["invisible", "removed", "workspace/1.seg"] {
            assert!(!bytes.windows(hidden.len()).any(|w| w == hidden.as_bytes()));
        }
        let mut payload = Vec::new();
        for id in [3, 4] {
            image.objects.read(id, 0, 20, &mut payload)?;
        }
        assert_eq!(payload, b"freshbase");
        assert!(image.objects.read(5, 0, 20, &mut payload).is_err());
        let mut guest = pvisor_init::api::GuestConfig {
            argv: vec!["/probe".into()],
            cwd: "/".into(),
            ..Default::default()
        };
        let mut vm = crate::executor::vm::launcher::test_builder();
        assert!(attach_stage_pack(&mut vm, &mut guest, pack()?, root).is_err());
        assert!(guest.mounts.is_empty());
        Ok(())
    }

    #[cfg(feature = "lsm-stage")]
    #[test]
    fn stage_pack_guest_index_has_only_authorized_nodes_and_verified_reads() -> Result<()> {
        use pvisor_overlay_core::{OverlayCore, stage::lsm::LsmStage};
        use std::io::Read;
        let dir = tempfile::tempdir()?;
        let lower = dir.path().join("lower");
        let upper = dir.path().join("upper");
        fs::create_dir_all(lower.join("empty"))?;
        fs::create_dir(&upper)?;
        fs::write(lower.join("a"), b"secret payload")?;
        fs::hard_link(lower.join("a"), lower.join("b"))?;
        symlink("a", lower.join("link"))?;
        let core = OverlayCore::open_existing(vec![lower.clone()], upper, None, vec![], None)?;
        let mut store = LsmStage::create(dir.path())?;
        let base = store.head();
        let state = store.capture_tree(&core)?;
        let flat = store.compact_range(base, state)?;
        let pack = crate::StagePack::open(dir.path(), flat)?;
        let image = crate::mapped_stage_pack(pack, dir.path())?;
        drop(store);
        fs::remove_dir_all(lower)?;
        let mut raw = Vec::new();
        (&*image.index).read_to_end(&mut raw)?;
        let word = |off: usize| u32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
        assert_eq!(raw.len(), image.len);
        assert_eq!(raw.len(), ALIGN);
        assert_eq!(&raw[..8], b"PVIOCIM1");
        assert_eq!((word(8), word(12)), (4, 4));
        let dents = 16 + 4 * 64;
        assert_eq!(
            (
                word(dents),
                word(dents + 12),
                word(dents + 24),
                word(dents + 36)
            ),
            (2, 2, 3, 4)
        );
        assert_eq!(word(16 + 64 + 32), 2);
        assert_eq!(word(16 + 2 * 64 + 20) & libc::S_IFMT, libc::S_IFDIR);
        assert_eq!(word(16 + 3 * 64 + 20) & libc::S_IFMT, libc::S_IFLNK);
        assert!(!raw.windows(14).any(|w| w == b"secret payload"));
        let mut bytes = Vec::new();
        assert_eq!(image.objects.read(2, 1, 3, &mut bytes)?, 3);
        assert_eq!(bytes, b"ecr");
        assert_eq!(image.objects.read(2, u64::MAX, u32::MAX, &mut bytes)?, 0);
        for id in [0, 1, 3, 4, 5, u64::MAX] {
            assert!(image.objects.read(id, 0, 3, &mut bytes).is_err());
        }
        fs::write(dir.path().join("workspace/1.seg"), b"broken payload")?;
        assert!(image.objects.read(2, 0, 3, &mut bytes).is_err());
        assert_eq!(bytes, b"ecr");
        Ok(())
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
