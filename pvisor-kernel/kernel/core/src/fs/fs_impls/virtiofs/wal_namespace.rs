//! Namespace of the WAL backing mount, shared by guest mutation and host replay.
//! OverlayFS merges this upper with the image lower in the guest.

extern crate alloc;

#[path = "wal_namespace_wire.rs"]
pub mod wire;

#[path = "wal_handoff.rs"]
pub mod handoff;

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

type Directory = u64;
type Object = u64;
type Name = Vec<u8>;
type Entries<T> = BTreeMap<Directory, BTreeMap<Name, T>>;

pub const FORK_SEED_OFFSET: usize = 16;
pub const FORK_SEED_BYTES: usize = 32;
pub const ROOT_MASK_OFFSET: usize = FORK_SEED_OFFSET + FORK_SEED_BYTES;
pub const ROOT_MASK_CAPACITY: usize = 4096 - ROOT_MASK_OFFSET - 8;
// A restored live-only child may use the unused tail of the root mask area.
pub const LOWER_BIND_MIN: u64 = 64 * 1024;
pub const LOWER_BIND_MAX: u64 = 1 << 30;
pub const LIVE_LOWER_OFFSET: usize = 4096 - 16;
pub const LIVE_LOWER_MAGIC: &[u8; 8] = b"pcuLIVE!";
pub const WAL_BLOCK: usize = 64 * 1024;
// WAL_APPEND at this otherwise invalid offset carries little-endian dead block IDs.
pub const WAL_RELEASE: u64 = u64::MAX;
// The budget counts the suffix after the last successful host barrier.
pub const ROOT_WAL_MAX_BYTES: usize = 256 * 1024 * 1024;

pub const CHUNK_BYTES: usize = 16 * 1024;
// Leave room for a full-length name in one bounded WAL frame.
pub(super) const FILE_XATTR_MAX: usize = CHUNK_BYTES - 255;
pub(super) type FileXattrs = BTreeMap<Vec<u8>, Vec<u8>>;
pub const MAX_FILE_BYTES: u64 = i64::MAX as u64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Operation {
    /// A live guest inode supplying a new file. The host never dereferences this ID.
    BindLower {
        object: Object,
        lower: u64,
        size: u64,
    },
    FileXattr {
        object: Object,
        name: Name,
        value: Option<Vec<u8>>,
    },
    DirectoryXattr {
        directory: Directory,
        name: Name,
        value: Option<Vec<u8>>,
    },
    Exchange {
        from_directory: Directory,
        from: Name,
        to_directory: Directory,
        to: Name,
    },
    Whiteout {
        directory: Directory,
        name: Name,
    },
    Socket {
        directory: Directory,
        name: Name,
        mode: u16,
        owner: (u32, u32),
    },
    Fifo {
        directory: Directory,
        name: Name,
        mode: u16,
        owner: (u32, u32),
    },
    Symlink {
        directory: Directory,
        name: Name,
        target: alloc::string::String,
        owner: (u32, u32),
    },
    Link {
        directory: Directory,
        name: Name,
        object: Object,
    },
    Create {
        directory: Directory,
        name: Name,
        mode: u16,
        owner: Option<(u32, u32)>,
    },
    Mkdir {
        directory: Directory,
        name: Name,
        mode: u16,
        owner: Option<(u32, u32)>,
    },
    Rmdir {
        directory: Directory,
        name: Name,
    },
    SetAttrs {
        object: Object,
        uid: u32,
        gid: u32,
        mode: u16,
    },
    SetTimes {
        object: Object,
        atime: core::time::Duration,
        mtime: core::time::Duration,
    },
    Chmod {
        object: Object,
        mode: u16,
    },
    Unlink {
        directory: Directory,
        name: Name,
    },
    Rename {
        from_directory: Directory,
        from: Name,
        to_directory: Directory,
        to: Name,
        replace: bool,
        whiteout: Option<Object>,
    },
    Write {
        object: Object,
        offset: u64,
        data: Vec<u8>,
    },
    Resize {
        object: Object,
        size: u64,
    },
    // Backing bytes for an unlinked guest file; no host namespace effect.
    PrivateData {
        data: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidName,
    UnknownDirectory,
    Exists,
    Missing,
    Full,
    Sequence,
    Version,
    Generation,
    DifferentOutcome,
    InvalidBaseline,
    InvalidData,
    NotEmpty,
    NotDir,
    IsDir,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Created(Object),
    Unlinked(Object),
    Renamed {
        object: Object,
        replaced: Option<Object>,
    },
    Data,
    NoChange,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Record {
    baseline: u64,
    generation: u64,
    sequence: usize,
    operation: Operation,
    outcome: Outcome,
}

impl Record {
    pub fn operation(&self) -> &Operation {
        &self.operation
    }

    pub fn result(&self) -> Outcome {
        self.outcome
    }
}

#[derive(Clone)]
#[cfg_attr(not(target_os = "none"), derive(serde::Serialize, serde::Deserialize))]
struct ObjectLinks {
    count: usize,
    writable: bool,
    // Only a newly created file can accept one initial lower binding.
    // Zero means no resize yet. Any data mutation permanently closes it.
    bind_size: Option<u32>,
}

#[derive(Clone)]
#[cfg_attr(not(target_os = "none"), derive(serde::Serialize, serde::Deserialize))]
pub struct Namespace {
    baseline: u64,
    generation: u64,
    // Only enrolled directories have a complete baseline name set.
    directories: BTreeSet<Directory>,
    parents: BTreeMap<Directory, (Directory, Name)>,
    root_masks: Vec<Vec<Name>>,
    fold_masks: bool,
    baseline_names: Entries<Object>,
    delta: Entries<Option<Object>>,
    next_object: Object,
    links: BTreeMap<Object, ObjectLinks>,
    // Socket and FIFO paths accept attributes but never journal endpoint data.
    endpoints: BTreeSet<Object>,
    symlinks: BTreeSet<Object>,
    file_xattrs: BTreeMap<Object, FileXattrs>,
    xattrs: Entries<Vec<u8>>,
    discarded: usize,
    // The host checkpoints a fully drained view and resumes at `discarded`.
    #[cfg_attr(not(target_os = "none"), serde(skip))]
    commits: Vec<Record>,
    limit: usize,
}

impl Namespace {
    pub fn next_object(&self) -> Object {
        self.next_object
    }

    pub fn new(
        baseline: u64,
        generation: u64,
        directories: Vec<Directory>,
        baseline_entries: Vec<(Directory, Name, Object)>,
        limit: usize,
    ) -> Result<Self, Error> {
        let mut state = Self {
            baseline,
            generation,
            directories: directories.into_iter().collect(),
            parents: BTreeMap::new(),
            root_masks: Vec::new(),
            fold_masks: false,
            baseline_names: BTreeMap::new(),
            delta: BTreeMap::new(),
            next_object: 1,
            links: BTreeMap::new(),
            endpoints: BTreeSet::new(),
            symlinks: BTreeSet::new(),
            file_xattrs: BTreeMap::new(),
            xattrs: BTreeMap::new(),
            discarded: 0,
            commits: Vec::new(),
            limit,
        };
        for (dir, name, object) in baseline_entries {
            state.check_key(dir, &name)?;
            if object == 0
                || state
                    .links
                    .insert(
                        object,
                        ObjectLinks {
                            count: 1,
                            writable: false,
                            bind_size: None,
                        },
                    )
                    .is_some()
            {
                return Err(Error::InvalidBaseline);
            }
            if let Some(id) = object
                .checked_add(1)
                .filter(|id| state.directories.contains(id))
            {
                state.parents.insert(id, (dir, name.clone()));
            }
            if state
                .baseline_names
                .entry(dir)
                .or_default()
                .insert(name, object)
                .is_some()
            {
                return Err(Error::InvalidBaseline);
            }
            state.next_object = state
                .next_object
                .max(object.checked_add(1).ok_or(Error::InvalidBaseline)?);
        }
        Ok(state)
    }

    /// Register baseline regular objects admitted by the frozen manifest.
    pub fn admit_baseline_writes(&mut self, objects: impl IntoIterator<Item = Object>) {
        for id in objects {
            if let Some(links) = self
                .links
                .get_mut(&id)
                .filter(|_| !self.directories.contains(&(id + 1)))
            {
                links.writable = true;
            }
        }
    }

    fn writable(&self, id: Object) -> bool {
        self.links.get(&id).is_some_and(|links| links.writable)
    }

    fn is_directory_for_attrs(&self, id: Object) -> Result<bool, Error> {
        if id
            .checked_add(1)
            .is_some_and(|dir| self.directories.contains(&dir))
        {
            Ok(true)
        } else if self.links.contains_key(&id) || self.endpoints.contains(&id) {
            Ok(false)
        } else {
            Err(Error::InvalidData)
        }
    }

    fn check_key(&self, directory: Directory, name: &[u8]) -> Result<(), Error> {
        if name.is_empty()
            || name.len() > 255
            || name == b"."
            || name == b".."
            || name.iter().any(|&byte| matches!(byte, b'/' | 0))
        {
            return Err(Error::InvalidName);
        }
        if !self.directories.contains(&directory) {
            return Err(Error::UnknownDirectory);
        }
        Ok(())
    }

    pub fn lookup(&self, directory: Directory, name: &[u8]) -> Result<Option<Object>, Error> {
        self.check_key(directory, name)?;
        Ok(
            match self
                .delta
                .get(&directory)
                .and_then(|entries| entries.get(name))
            {
                Some(value) => *value,
                None => self
                    .baseline_names
                    .get(&directory)
                    .and_then(|entries| entries.get(name))
                    .copied(),
            },
        )
    }

    pub fn entries(&self, directory: Directory) -> impl Iterator<Item = (&[u8], Object)> {
        self.entries_from(directory, None)
    }

    /// Resume at a visible name from the same namespace revision. Baseline
    /// names precede delta names, regardless of their relative lexical order.
    pub(super) fn entries_from<'a>(
        &'a self,
        directory: Directory,
        resume: Option<&[u8]>,
    ) -> impl Iterator<Item = (&'a [u8], Object)> + use<'a> {
        use core::ops::Bound::{Included, Unbounded};

        let delta = self.delta.get(&directory);
        let in_delta = resume.is_some_and(|key| delta.is_some_and(|d| d.contains_key(key)));
        let start = resume.map_or(Unbounded, Included);
        self.baseline_names
            .get(&directory)
            .filter(|_| !in_delta)
            .map(|names| names.range::<[u8], _>((start, Unbounded)))
            .into_iter()
            .flatten()
            .filter(move |(name, _)| !delta.is_some_and(|entries| entries.contains_key(*name)))
            .map(|(name, object)| (name.as_slice(), *object))
            .chain(
                delta
                    .map(|names| {
                        let lower = if in_delta { start } else { Unbounded };
                        names.range::<[u8], _>((lower, Unbounded))
                    })
                    .into_iter()
                    .flatten()
                    .filter_map(|(name, object)| object.map(|object| (name.as_slice(), object))),
            )
    }

    pub(super) fn directory_attrs(&self, dir: u64) -> Option<&FileXattrs> {
        self.xattrs.get(&dir)
    }

    pub fn directory_xattrs(&self, dir: u64) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.xattrs
            .get(&dir)
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.as_slice(), v.as_slice()))
    }

    pub(super) fn file_xattrs(&self, object: Object) -> Option<&FileXattrs> {
        self.file_xattrs.get(&object)
    }

    pub(super) fn supported_file_xattr(name: &[u8]) -> bool {
        name.len() > 5
            && name.len() <= 255
            && name.starts_with(b"user.")
            && !name.contains(&0)
            && !name.starts_with(b"user.pvisor.")
            && !name.starts_with(b"user.overlay.")
            && !name.starts_with(b"user.fuseoverlayfs.")
            && name != b"user.containers.override_stat"
    }

    pub fn supported_directory_xattr(name: &[u8]) -> bool {
        matches!(
            name,
            b"user.overlay.opaque"
                | b"user.overlay.uuid"
                | b"user.overlay.impure"
                | b"user.overlay.origin"
        )
    }

    /// Apply the same host exclusion paths to mutations in the private upper.
    pub fn set_root_masks(&mut self, spec: &str) -> Result<(), Error> {
        let (mode, paths) = spec.split_once(':').ok_or(Error::InvalidData)?;
        self.fold_masks = match mode {
            "fold" => true,
            "exact" => false,
            _ => return Err(Error::InvalidData),
        };
        let mut masks = Vec::new();
        for path in paths.split('\0') {
            let mut components = Vec::new();
            for name in path.as_bytes().split(|&b| b == b'/') {
                self.check_key(1, name)?;
                components.push(name.to_vec());
            }
            masks.push(components);
        }
        self.root_masks = masks;
        Ok(())
    }

    fn same_component(&self, left: &[u8], right: &[u8]) -> bool {
        left == right || self.fold_masks && left.eq_ignore_ascii_case(right)
    }

    pub fn reserved_name(&self, name: &[u8]) -> bool {
        name.get(..4)
            .is_some_and(|prefix| self.same_component(prefix, b".wh."))
    }

    fn masks_child(&self, dir: Directory, name: &[u8], moving: Option<Object>) -> bool {
        if self.root_masks.is_empty() {
            return false;
        }
        let mut path = alloc::vec![name];
        let mut parent = dir;
        while let Some((next, part)) = self.parents.get(&parent) {
            path.push(part);
            parent = *next;
        }
        if path.pop() != Some(b"upper".as_slice()) {
            return false;
        }
        self.root_masks.iter().any(|mask| {
            if !path
                .iter()
                .rev()
                .zip(mask)
                .all(|(a, b)| self.same_component(a, b))
            {
                return false;
            }
            if path.len() >= mask.len() {
                return true;
            }
            let Some(object) = moving else {
                return false;
            };
            let mut directories = alloc::vec![object + 1];
            for part in &mask[path.len()..] {
                directories = directories
                    .into_iter()
                    .flat_map(|parent| self.entries(parent))
                    .filter(|(name, _)| self.same_component(name, part))
                    .map(|(_, object)| object + 1)
                    .collect();
                if directories.is_empty() {
                    return false;
                }
            }
            true
        })
    }

    fn check_move(&self, object: Object, mut parent: Directory) -> Result<(), Error> {
        let id = object + 1;
        if !self.directories.contains(&id) {
            return Ok(());
        }
        for _ in 0..=self.parents.len() {
            if parent == id {
                return Err(Error::InvalidData);
            }
            let Some(next) = self.parents.get(&parent) else {
                return Ok(());
            };
            parent = next.0;
        }
        Err(Error::InvalidBaseline)
    }

    fn outcome(&self, operation: &Operation) -> Result<Outcome, Error> {
        let target = match operation {
            Operation::Create {
                directory, name, ..
            }
            | Operation::Mkdir {
                directory, name, ..
            }
            | Operation::Link {
                directory, name, ..
            }
            | Operation::Symlink {
                directory, name, ..
            }
            | Operation::Socket {
                directory, name, ..
            }
            | Operation::Fifo {
                directory, name, ..
            }
            | Operation::Whiteout { directory, name } => Some((*directory, name)),
            _ => None,
        };
        if target.is_some_and(|(directory, name)| self.masks_child(directory, name, None)) {
            return Err(Error::Missing);
        }
        match operation {
            Operation::BindLower {
                object,
                lower,
                size,
            } => {
                if *lower == 0
                    || !(LOWER_BIND_MIN..=LOWER_BIND_MAX).contains(size)
                    || !self.links.get(object).is_some_and(|links| {
                        links.count == 1 && links.bind_size == Some(*size as u32)
                    })
                {
                    return Err(Error::InvalidData);
                }
                Ok(Outcome::Data)
            }
            Operation::FileXattr {
                object,
                name,
                value,
            } => {
                if !self.writable(*object)
                    || !Self::supported_file_xattr(name)
                    || value.as_ref().is_some_and(|v| v.len() > FILE_XATTR_MAX)
                {
                    return Err(Error::InvalidData);
                }
                if value.is_none()
                    && !self
                        .file_xattrs(*object)
                        .is_some_and(|attrs| attrs.contains_key(name))
                {
                    return Err(Error::Missing);
                }
                Ok(Outcome::Data)
            }
            Operation::DirectoryXattr {
                directory,
                name,
                value,
            } => {
                if !self.directories.contains(directory) {
                    return Err(Error::UnknownDirectory);
                }
                if !Self::supported_directory_xattr(name)
                    || value.as_ref().is_some_and(|v| v.len() > 256)
                {
                    return Err(Error::InvalidData);
                }
                if value.is_none()
                    && !self
                        .directory_xattrs(*directory)
                        .any(|(key, _)| key == name)
                {
                    return Err(Error::Missing);
                }
                Ok(Outcome::Data)
            }
            Operation::Exchange {
                from_directory,
                from,
                to_directory,
                to,
            } => {
                let object = self.lookup(*from_directory, from)?.ok_or(Error::Missing)?;
                let other = self.lookup(*to_directory, to)?.ok_or(Error::Missing)?;
                if object == other {
                    return Ok(Outcome::NoChange);
                }
                self.check_move(object, *to_directory)?;
                self.check_move(other, *from_directory)?;
                if self.masks_child(*to_directory, to, Some(object))
                    || self.masks_child(*from_directory, from, Some(other))
                {
                    return Err(Error::Missing);
                }
                Ok(Outcome::Renamed {
                    object,
                    replaced: Some(other),
                })
            }
            Operation::Socket { mode, owner, .. } | Operation::Fifo { mode, owner, .. }
                if mode & !0o777 != 0 || owner.0 == u32::MAX || owner.1 == u32::MAX =>
            {
                Err(Error::InvalidData)
            }
            Operation::Socket {
                directory, name, ..
            }
            | Operation::Fifo {
                directory, name, ..
            }
            | Operation::Whiteout { directory, name } => {
                if self.lookup(*directory, name)?.is_some() {
                    return Err(Error::Exists);
                }
                self.next_object.checked_add(1).ok_or(Error::Full)?;
                Ok(Outcome::Created(self.next_object))
            }
            Operation::Symlink {
                directory,
                name,
                target,
                owner,
            } => {
                if owner.0 == u32::MAX || owner.1 == u32::MAX {
                    return Err(Error::InvalidData);
                }
                if self.lookup(*directory, name)?.is_some() {
                    return Err(Error::Exists);
                }
                if target.is_empty() || target.len() >= 4096 || target.as_bytes().contains(&0) {
                    return Err(Error::InvalidData);
                }
                self.next_object.checked_add(1).ok_or(Error::Full)?;
                Ok(Outcome::Created(self.next_object))
            }
            Operation::Link {
                directory,
                name,
                object,
            } => {
                if self.lookup(*directory, name)?.is_some() {
                    return Err(Error::Exists);
                }
                if !self.links.contains_key(object) {
                    return Err(Error::Missing);
                }
                if self.directories.contains(&(object + 1)) {
                    return Err(Error::IsDir);
                }
                Ok(Outcome::Data)
            }
            Operation::Create {
                directory,
                name,
                mode,
                owner,
            }
            | Operation::Mkdir {
                directory,
                name,
                mode,
                owner,
            } => {
                if self.lookup(*directory, name)?.is_some() {
                    return Err(Error::Exists);
                }
                let allowed = if matches!(operation, Operation::Mkdir { .. }) {
                    0o3777
                } else {
                    0o777
                };
                if owner.is_some_and(|(uid, gid)| uid == u32::MAX || gid == u32::MAX)
                    || mode & !allowed != 0
                {
                    return Err(Error::InvalidData);
                }
                self.next_object.checked_add(1).ok_or(Error::Full)?;
                Ok(Outcome::Created(self.next_object))
            }
            Operation::Unlink { directory, name } | Operation::Rmdir { directory, name } => {
                let object = self.lookup(*directory, name)?.ok_or(Error::Missing)?;
                let is_dir = self.directories.contains(&(object + 1));
                if matches!(operation, Operation::Rmdir { .. }) {
                    if !is_dir {
                        return Err(Error::NotDir);
                    }
                    if self.entries(object + 1).next().is_some() {
                        return Err(Error::NotEmpty);
                    }
                } else if is_dir {
                    return Err(Error::IsDir);
                }
                Ok(Outcome::Unlinked(object))
            }
            Operation::SetTimes {
                object,
                atime,
                mtime,
            } => {
                if !self.symlinks.contains(object) {
                    self.is_directory_for_attrs(*object)?;
                }
                if *object == 0
                    || atime.as_secs() > i64::MAX as u64
                    || mtime.as_secs() > i64::MAX as u64
                {
                    return Err(Error::InvalidData);
                }
                Ok(Outcome::Data)
            }
            Operation::SetAttrs {
                object,
                uid,
                gid,
                mode,
            } => {
                let directory = self.is_directory_for_attrs(*object)?;
                if *mode & !0o7777 != 0
                    || (self.endpoints.contains(object) && *mode & !0o777 != 0)
                    || (!directory && (*mode & 0o4000 != 0 || *mode & 0o2010 == 0o2010))
                    || *uid == u32::MAX
                    || *gid == u32::MAX
                {
                    return Err(Error::InvalidData);
                }
                Ok(Outcome::Data)
            }
            Operation::Chmod { object, mode } => {
                let directory = self.is_directory_for_attrs(*object)?;
                if mode & !(if directory { 0o3777 } else { 0o777 }) != 0 {
                    return Err(Error::InvalidData);
                }
                Ok(Outcome::Data)
            }
            Operation::Rename {
                from_directory,
                from,
                to_directory,
                to,
                replace,
                whiteout,
            } => {
                if let Some(id) = whiteout {
                    if *id != self.next_object
                        || from.len() > 251
                        || self.masks_child(*from_directory, from, None)
                    {
                        return Err(Error::InvalidData);
                    }
                    self.next_object.checked_add(1).ok_or(Error::Full)?;
                }
                let object = self.lookup(*from_directory, from)?.ok_or(Error::Missing)?;
                let replaced = self.lookup(*to_directory, to)?;
                if !replace && replaced.is_some() {
                    return Err(Error::Exists);
                }
                if replaced == Some(object) {
                    return Ok(Outcome::NoChange);
                }
                let id = object + 1;
                let is_dir = self.directories.contains(&id);
                if let Some(other) = replaced {
                    let other_dir = self.directories.contains(&(other + 1));
                    if other_dir && !is_dir {
                        return Err(Error::IsDir);
                    }
                    if !other_dir && is_dir {
                        return Err(Error::NotDir);
                    }
                    if other_dir && self.entries(other + 1).next().is_some() {
                        return Err(Error::NotEmpty);
                    }
                }
                self.check_move(object, *to_directory)?;
                if self.masks_child(*to_directory, to, Some(object)) {
                    return Err(Error::Missing);
                }
                Ok(Outcome::Renamed { object, replaced })
            }
            Operation::Write {
                object,
                offset,
                data,
            } => {
                if !self.writable(*object)
                    || data.is_empty()
                    || data.len() > CHUNK_BYTES
                    || offset
                        .checked_add(data.len() as u64)
                        .is_none_or(|end| end > MAX_FILE_BYTES)
                {
                    return Err(Error::InvalidData);
                }
                Ok(Outcome::Data)
            }
            Operation::Resize { object, size } => {
                if !self.writable(*object) || *size > MAX_FILE_BYTES {
                    return Err(Error::InvalidData);
                }
                Ok(Outcome::Data)
            }
            Operation::PrivateData { data } => {
                if data.is_empty() || data.len() > CHUNK_BYTES {
                    return Err(Error::InvalidData);
                }
                Ok(Outcome::Data)
            }
        }
    }

    pub fn record_count(&self) -> usize {
        self.discarded + self.commits.len()
    }

    /// Transfer retained records without resetting the sequence or namespace.
    pub fn drain_records(&mut self) -> alloc::vec::Drain<'_, Record> {
        self.discarded = self.record_count();
        self.commits.drain(..)
    }

    pub fn records(&self) -> &[Record] {
        &self.commits
    }

    #[cfg(test)]
    fn commit(&mut self, operation: Operation) -> Result<Outcome, Error> {
        let outcome = self.outcome(&operation)?;
        if outcome != Outcome::NoChange {
            self.accept(Record {
                baseline: self.baseline,
                generation: self.generation,
                sequence: self.record_count(),
                operation,
                outcome,
            })?;
        }
        Ok(outcome)
    }

    fn replay(&mut self, record: Record) -> Result<(), Error> {
        if record.baseline != self.baseline {
            return Err(Error::Version);
        }
        if record.generation != self.generation {
            return Err(Error::Generation);
        }
        if record.sequence != self.record_count() {
            return Err(Error::Sequence);
        }
        if record.outcome == Outcome::NoChange || self.outcome(&record.operation)? != record.outcome
        {
            return Err(Error::DifferentOutcome);
        }
        self.accept(record)
    }

    fn accept(&mut self, record: Record) -> Result<(), Error> {
        self.reserve()?;
        self.apply_reserved(record);
        Ok(())
    }

    fn reserve(&mut self) -> Result<(), Error> {
        if self.record_count() >= self.limit {
            return Err(Error::Full);
        }
        self.commits.try_reserve(1).map_err(|_| Error::Full)
    }

    fn apply_reserved(&mut self, record: Record) {
        match (&record.operation, record.outcome) {
            (
                Operation::Create {
                    directory, name, ..
                }
                | Operation::Mkdir {
                    directory, name, ..
                }
                | Operation::Symlink {
                    directory, name, ..
                }
                | Operation::Socket {
                    directory, name, ..
                }
                | Operation::Fifo {
                    directory, name, ..
                }
                | Operation::Whiteout { directory, name },
                Outcome::Created(object),
            ) => {
                self.set_delta(*directory, name, Some(object));
                if matches!(record.operation, Operation::Mkdir { .. }) {
                    self.directories.insert(object + 1);
                    self.parents.insert(object + 1, (*directory, name.clone()));
                } else if matches!(
                    record.operation,
                    Operation::Socket { .. } | Operation::Fifo { .. }
                ) {
                    self.endpoints.insert(object);
                } else if matches!(record.operation, Operation::Symlink { .. }) {
                    self.symlinks.insert(object);
                } else if matches!(record.operation, Operation::Create { .. }) {
                    self.links.insert(
                        object,
                        ObjectLinks {
                            count: 1,
                            writable: true,
                            bind_size: Some(0),
                        },
                    );
                }
                self.next_object += 1;
            }
            (
                Operation::Link {
                    directory,
                    name,
                    object,
                },
                Outcome::Data,
            ) => {
                let links = self.links.get_mut(object).unwrap();
                links.bind_size = None;
                links.count += 1;
                self.set_delta(*directory, name, Some(*object));
            }
            (
                Operation::Unlink { directory, name } | Operation::Rmdir { directory, name },
                Outcome::Unlinked(object),
            ) => {
                self.remove_link(object);
                self.set_delta(*directory, name, None);
            }
            (
                Operation::FileXattr {
                    object,
                    name,
                    value,
                },
                Outcome::Data,
            ) => {
                let attrs = self.file_xattrs.entry(*object).or_default();
                if let Some(value) = value {
                    attrs.insert(name.clone(), value.clone());
                } else {
                    attrs.remove(name);
                    if attrs.is_empty() {
                        self.file_xattrs.remove(object);
                    }
                }
            }
            (
                Operation::DirectoryXattr {
                    directory,
                    name,
                    value,
                },
                Outcome::Data,
            ) => {
                let attrs = self.xattrs.entry(*directory).or_default();
                if let Some(value) = value {
                    attrs.insert(name.clone(), value.clone());
                } else {
                    attrs.remove(name);
                }
            }
            (
                Operation::Exchange {
                    from_directory,
                    from,
                    to_directory,
                    to,
                },
                Outcome::Renamed {
                    object,
                    replaced: Some(other),
                },
            ) => {
                self.set_delta(*from_directory, from, Some(other));
                self.set_delta(*to_directory, to, Some(object));
                for (entry, parent, name) in
                    [(object, *to_directory, to), (other, *from_directory, from)]
                {
                    if self.directories.contains(&(entry + 1)) {
                        self.parents.insert(entry + 1, (parent, name.clone()));
                    }
                }
            }
            (
                Operation::Rename {
                    from_directory,
                    from,
                    to_directory,
                    to,
                    whiteout,
                    ..
                },
                Outcome::Renamed { object, replaced },
            ) => {
                if self.directories.contains(&(object + 1)) {
                    self.parents.insert(object + 1, (*to_directory, to.clone()));
                }
                if let Some(other) = replaced {
                    self.remove_link(other);
                }
                self.set_delta(*from_directory, from, *whiteout);
                if whiteout.is_some() {
                    self.next_object += 1;
                }
                self.set_delta(*to_directory, to, Some(object));
            }
            (Operation::Resize { object, size }, Outcome::Data) => {
                let links = self.links.get_mut(object).unwrap();
                links.bind_size = match links.bind_size {
                    Some(0) if *size > 0 => u32::try_from(*size).ok(),
                    _ => None,
                };
            }
            (
                Operation::Write { object, .. } | Operation::BindLower { object, .. },
                Outcome::Data,
            ) => self.links.get_mut(object).unwrap().bind_size = None,
            (
                Operation::Chmod { .. }
                | Operation::SetAttrs { .. }
                | Operation::SetTimes { .. }
                | Operation::PrivateData { .. },
                Outcome::Data,
            ) => {}
            _ => unreachable!("outcome checked before accepting a record"),
        }
        self.commits.push(record);
    }

    fn remove_link(&mut self, object: Object) {
        let dir = object + 1;
        if self.directories.remove(&dir) {
            self.parents.remove(&dir);
            self.xattrs.remove(&dir);
            self.delta.remove(&dir);
            self.baseline_names.remove(&dir);
        } else if let Some(links) = self.links.get_mut(&object).filter(|links| links.count > 1) {
            links.count -= 1;
            return;
        }
        self.links.remove(&object);
        self.endpoints.remove(&object);
        self.symlinks.remove(&object);
        // The guest transfers these attributes to the last open inode after commit.
        #[cfg(not(target_os = "none"))]
        self.file_xattrs.remove(&object);
    }

    fn set_delta(&mut self, directory: Directory, name: &[u8], object: Option<Object>) {
        let original = self
            .baseline_names
            .get(&directory)
            .and_then(|names| names.get(name));
        if original == object.as_ref() {
            if let Some(names) = self.delta.get_mut(&directory) {
                names.remove(name);
                if names.is_empty() {
                    self.delta.remove(&directory);
                }
            }
            return;
        }
        self.delta
            .entry(directory)
            .or_default()
            .insert(name.to_vec(), object);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{vec, vec::Vec};

    #[test]
    fn masked_root_rejects_creation_and_directory_exchange_atomically() {
        let mut state = Namespace::new(
            1,
            2,
            vec![1, 2, 3, 4],
            vec![
                (1, b"upper".to_vec(), 1),
                (1, b"work".to_vec(), 2),
                (2, b"scratch".to_vec(), 3),
                (4, b"hidden".to_vec(), 4),
            ],
            20,
        )
        .unwrap();
        state.set_root_masks("fold:private/hidden").unwrap();
        state
            .commit(Operation::Mkdir {
                directory: 2,
                name: b"Private".to_vec(),
                mode: 0o700,
                owner: None,
            })
            .unwrap();
        let directory = state.lookup(2, b"Private").unwrap().unwrap() + 1;
        assert_eq!(
            state.commit(create(directory, b"HIDDEN")),
            Err(Error::Missing)
        );
        let swap = Operation::Exchange {
            from_directory: 2,
            from: b"scratch".to_vec(),
            to_directory: 2,
            to: b"Private".to_vec(),
        };
        assert_eq!(state.commit(swap.clone()), Err(Error::Missing));
        assert_eq!(state.lookup(2, b"scratch").unwrap(), Some(3));
        state
            .commit(Operation::Unlink {
                directory: 4,
                name: b"hidden".to_vec(),
            })
            .unwrap();
        state.commit(swap).unwrap();
        assert_eq!(state.lookup(2, b"Private").unwrap(), Some(3));
        assert_eq!(state.commit(create(4, b"HIDDEN")), Err(Error::Missing));
    }

    fn setup(limit: usize) -> Namespace {
        Namespace::new(
            42,
            500,
            vec![1, 2],
            vec![(1, b"source".to_vec(), 10), (2, b"target".to_vec(), 20)],
            limit,
        )
        .unwrap()
    }

    fn create(directory: Directory, name: &[u8]) -> Operation {
        Operation::Create {
            directory,
            name: name.to_vec(),
            mode: 0o644,
            owner: None,
        }
    }

    fn rename(replace: bool) -> Operation {
        Operation::Rename {
            from_directory: 1,
            from: b"source".to_vec(),
            to_directory: 2,
            to: b"target".to_vec(),
            replace,
            whiteout: None,
        }
    }

    #[test]
    fn resume_preserves_baseline_then_delta_order_across_tombstones() {
        let mut ns = Namespace::new(
            1,
            2,
            vec![1],
            vec![(1, b"m".to_vec(), 10), (1, b"z".to_vec(), 11)],
            8,
        )
        .unwrap();
        ns.commit(Operation::Unlink {
            directory: 1,
            name: b"m".to_vec(),
        })
        .unwrap();
        ns.commit(create(1, b"a")).unwrap();
        ns.commit(create(1, b"m")).unwrap();
        let all: Vec<_> = ns.entries(1).collect();
        assert_eq!(
            all.iter().map(|e| e.0).collect::<Vec<_>>(),
            [b"z", b"a", b"m"]
        );
        for (i, &(key, _)) in all.iter().enumerate() {
            assert_eq!(ns.entries_from(1, Some(key)).collect::<Vec<_>>(), all[i..]);
        }
    }

    #[test]
    fn exclusive_create_uses_raw_names_and_does_not_reuse_removed_ids() {
        let mut ns = setup(8);
        assert_eq!(ns.commit(create(1, b"\xff")), Ok(Outcome::Created(21)));
        assert_eq!(ns.commit(create(1, b"\xff")), Err(Error::Exists));
        assert_eq!(
            ns.commit(Operation::Unlink {
                directory: 1,
                name: b"\xff".to_vec()
            }),
            Ok(Outcome::Unlinked(21))
        );
        assert_eq!(ns.commit(create(1, b"\xff")), Ok(Outcome::Created(22)));
    }

    #[test]
    fn mixed_transient_objects_leave_only_the_baseline() {
        let mut ns = setup(usize::MAX);
        for i in 0u32..1024 {
            let name = alloc::format!("temp-{i}").into_bytes();
            let Outcome::Created(object) = ns.commit(create(1, &name)).unwrap() else {
                unreachable!()
            };
            let alias = alloc::format!("alias-{i}").into_bytes();
            ns.commit(Operation::Link {
                directory: 1,
                name: alias.clone(),
                object,
            })
            .unwrap();
            ns.commit(Operation::Unlink {
                directory: 1,
                name: name.clone(),
            })
            .unwrap();
            assert!(ns.writable(object));
            ns.commit(Operation::Symlink {
                directory: 1,
                name: name.clone(),
                target: "alias".into(),
                owner: (1, 2),
            })
            .unwrap();
            ns.commit(Operation::Unlink {
                directory: 1,
                name: name.clone(),
            })
            .unwrap();
            ns.commit(Operation::Unlink {
                directory: 1,
                name: alias,
            })
            .unwrap();
            ns.commit(Operation::PrivateData { data: vec![1] }).unwrap();
            let Outcome::Created(dir) = ns
                .commit(Operation::Mkdir {
                    directory: 1,
                    name: name.clone(),
                    mode: 0o700,
                    owner: None,
                })
                .unwrap()
            else {
                unreachable!()
            };
            ns.commit(Operation::Rmdir { directory: 1, name }).unwrap();
            assert!(!ns.writable(object));
            for id in [object, dir] {
                assert_eq!(ns.is_directory_for_attrs(id), Err(Error::InvalidData));
            }
            drop(ns.drain_records());
        }
        assert!(ns.delta.is_empty());
        assert!(ns.parents.is_empty());
        assert_eq!(ns.record_count(), 9 * 1024);
        assert_eq!(ns.links.len(), 2);
        assert_eq!(ns.directories.len(), 2);
    }

    #[test]
    fn removing_a_baseline_name_keeps_its_tombstone_until_the_original_returns() {
        let mut ns = setup(8);
        let source = b"source".to_vec();
        let alias = b"alias".to_vec();
        ns.commit(Operation::Link {
            directory: 1,
            name: alias.clone(),
            object: 10,
        })
        .unwrap();
        for replace in [false, true] {
            if replace {
                ns.commit(create(1, &source)).unwrap();
            }
            ns.commit(Operation::Unlink {
                directory: 1,
                name: source.clone(),
            })
            .unwrap();
            assert_eq!(ns.lookup(1, &source), Ok(None));
            assert_eq!(ns.entries(1).collect::<Vec<_>>(), [(alias.as_slice(), 10)]);
        }
        ns.commit(Operation::Rename {
            from_directory: 1,
            from: alias,
            to_directory: 1,
            to: source.clone(),
            replace: false,
            whiteout: None,
        })
        .unwrap();
        assert_eq!(ns.lookup(1, &source), Ok(Some(10)));
        assert!(ns.delta.is_empty());
    }

    #[test]
    fn baseline_write_admission_only_enables_registered_files() {
        let mut ns = Namespace::new(
            1,
            2,
            vec![1, 2],
            vec![(1, b"dir".to_vec(), 1), (2, b"file".to_vec(), 2)],
            8,
        )
        .unwrap();
        ns.admit_baseline_writes([0, 1, 2, 3, u64::MAX]);
        for id in [0, 1, 3, u64::MAX] {
            assert_eq!(
                ns.commit(Operation::Resize {
                    object: id,
                    size: 5
                }),
                Err(Error::InvalidData)
            );
        }
        assert_eq!(
            ns.commit(Operation::Resize { object: 2, size: 5 }),
            Ok(Outcome::Data)
        );
        ns.commit(Operation::Unlink {
            directory: 2,
            name: b"file".to_vec(),
        })
        .unwrap();
        assert_eq!(
            ns.commit(Operation::Resize { object: 2, size: 5 }),
            Err(Error::InvalidData)
        );
        assert_eq!(
            ns.commit(Operation::Link {
                object: 2,
                directory: 2,
                name: b"again".to_vec()
            }),
            Err(Error::Missing)
        );
    }

    #[test]
    fn retiring_an_empty_directory_discards_its_baseline_and_child_tombstones() {
        let mut ns = Namespace::new(
            1,
            2,
            vec![1, 2],
            vec![(1, b"dir".to_vec(), 1), (2, b"child".to_vec(), 2)],
            8,
        )
        .unwrap();
        ns.commit(Operation::Unlink {
            directory: 2,
            name: b"child".to_vec(),
        })
        .unwrap();
        ns.commit(Operation::Rmdir {
            directory: 1,
            name: b"dir".to_vec(),
        })
        .unwrap();
        assert!(!ns.delta.contains_key(&2));
        assert!(!ns.baseline_names.contains_key(&2));
        assert_eq!(ns.lookup(1, b"dir"), Ok(None));
        assert_eq!(ns.lookup(2, b"child"), Err(Error::UnknownDirectory));
        assert_eq!(
            ns.commit(Operation::Chmod {
                object: 1,
                mode: 0o755
            }),
            Err(Error::InvalidData)
        );
    }

    #[test]
    fn replace_is_one_record_and_reports_the_detached_object() {
        let mut ns = setup(4);
        assert_eq!(ns.commit(rename(false)), Err(Error::Exists));
        assert_eq!(ns.lookup(1, b"source"), Ok(Some(10)));
        assert_eq!(
            ns.commit(rename(true)),
            Ok(Outcome::Renamed {
                object: 10,
                replaced: Some(20)
            })
        );
        assert_eq!(ns.lookup(1, b"source"), Ok(None));
        assert_eq!(ns.lookup(2, b"target"), Ok(Some(10)));
        assert_eq!(ns.records().len(), 1);
    }

    #[test]
    fn full_log_does_not_apply_either_half_of_a_rename() {
        let mut ns = setup(0);
        assert_eq!(ns.commit(rename(true)), Err(Error::Full));
        assert_eq!(ns.lookup(1, b"source"), Ok(Some(10)));
        assert_eq!(ns.lookup(2, b"target"), Ok(Some(20)));
        assert!(ns.records().is_empty());
    }

    #[test]
    fn renaming_to_the_same_name_does_not_consume_log_space() {
        let mut ns = setup(0);
        let same = |replace| Operation::Rename {
            from_directory: 1,
            from: b"source".to_vec(),
            to_directory: 1,
            to: b"source".to_vec(),
            replace,
            whiteout: None,
        };
        assert_eq!(ns.commit(same(true)), Ok(Outcome::NoChange));
        assert_eq!(ns.commit(same(false)), Err(Error::Exists));
        assert!(ns.records().is_empty());
    }

    #[test]
    fn replay_reproduces_namespace_and_rejects_bad_receipts() {
        let mut guest = setup(8);
        guest.commit(create(1, b"new")).unwrap();
        guest.commit(rename(true)).unwrap();
        let records: Vec<_> = guest.records().to_vec();
        let mut host = setup(8);
        assert_eq!(host.replay(records[1].clone()), Err(Error::Sequence));
        let mut wrong = records[0].clone();
        wrong.baseline = 99;
        assert_eq!(host.replay(wrong.clone()), Err(Error::Version));
        wrong.baseline = 42;
        wrong.generation = 501;
        assert_eq!(host.replay(wrong.clone()), Err(Error::Generation));
        wrong.generation = 500;
        wrong.outcome = Outcome::Created(99);
        assert_eq!(host.replay(wrong), Err(Error::DifferentOutcome));
        for record in records.iter().cloned() {
            host.replay(record).unwrap();
        }
        assert_eq!(host.replay(records[1].clone()), Err(Error::Sequence));
        for (directory, name) in [(1, &b"new"[..]), (1, &b"source"[..]), (2, &b"target"[..])] {
            assert_eq!(guest.lookup(directory, name), host.lookup(directory, name));
        }
    }

    #[test]
    fn unregistered_directories_and_invalid_names_fail_without_a_record() {
        let mut ns = setup(8);
        for name in [b"".as_slice(), b".", b"..", b"a/b", b"a\0b"] {
            assert_eq!(ns.commit(create(1, name)), Err(Error::InvalidName));
        }
        assert_eq!(ns.commit(create(3, b"new")), Err(Error::UnknownDirectory));
        assert!(ns.records().is_empty());
    }
}
