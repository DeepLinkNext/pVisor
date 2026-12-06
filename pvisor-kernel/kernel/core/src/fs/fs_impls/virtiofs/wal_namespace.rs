//! Executable model for the guest-owned namespace contract.
//! This code has no VFS, Git, storage, or transport dependencies.

extern crate alloc;

#[path = "wal_namespace_wire.rs"]
pub mod wire;

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

type Directory = u64;
type Object = u64;
type Name = Vec<u8>;
type Entries<T> = BTreeMap<Directory, BTreeMap<Name, T>>;

pub const CHUNK_BYTES: usize = 16 * 1024;
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Operation {
    Create {
        directory: Directory,
        name: Name,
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

pub struct Namespace {
    baseline: u64,
    generation: u64,
    // Only enrolled directories have a complete baseline name set.
    directories: BTreeSet<Directory>,
    baseline_names: Entries<Object>,
    delta: Entries<Option<Object>>,
    next_object: Object,
    writable: BTreeSet<Object>,
    commits: Vec<Record>,
    limit: usize,
}

impl Namespace {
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
            baseline_names: BTreeMap::new(),
            delta: BTreeMap::new(),
            next_object: 1,
            writable: BTreeSet::new(),
            commits: Vec::new(),
            limit,
        };
        for (dir, name, object) in baseline_entries {
            state.check_key(dir, &name)?;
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
        self.writable.extend(objects);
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
        let delta = self.delta.get(&directory);
        self.baseline_names
            .get(&directory)
            .into_iter()
            .flatten()
            .filter(move |(name, _)| !delta.is_some_and(|entries| entries.contains_key(*name)))
            .map(|(name, object)| (name.as_slice(), *object))
            .chain(
                delta
                    .into_iter()
                    .flatten()
                    .filter_map(|(name, object)| object.map(|object| (name.as_slice(), object))),
            )
    }

    fn outcome(&self, operation: &Operation) -> Result<Outcome, Error> {
        match operation {
            Operation::Create {
                directory,
                name,
                mode,
            } => {
                if self.lookup(*directory, name)?.is_some() {
                    return Err(Error::Exists);
                }
                if mode & !0o777 != 0 {
                    return Err(Error::InvalidData);
                }
                self.next_object.checked_add(1).ok_or(Error::Full)?;
                Ok(Outcome::Created(self.next_object))
            }
            Operation::Unlink { directory, name } => self
                .lookup(*directory, name)?
                .map(Outcome::Unlinked)
                .ok_or(Error::Missing),
            Operation::Rename {
                from_directory,
                from,
                to_directory,
                to,
                replace,
            } => {
                let object = self.lookup(*from_directory, from)?.ok_or(Error::Missing)?;
                let replaced = self.lookup(*to_directory, to)?;
                if !replace && replaced.is_some() {
                    return Err(Error::Exists);
                }
                if replaced == Some(object) {
                    return Ok(Outcome::NoChange);
                }
                Ok(Outcome::Renamed { object, replaced })
            }
            Operation::Write {
                object,
                offset,
                data,
            } => {
                if !self.writable.contains(object)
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
                if !self.writable.contains(object) || *size > MAX_FILE_BYTES {
                    return Err(Error::InvalidData);
                }
                Ok(Outcome::Data)
            }
        }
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
                sequence: self.commits.len(),
                operation,
                outcome,
            })?;
        }
        Ok(outcome)
    }

    pub fn replay(&mut self, record: &Record) -> Result<(), Error> {
        if record.baseline != self.baseline {
            return Err(Error::Version);
        }
        if record.generation != self.generation {
            return Err(Error::Generation);
        }
        if record.sequence != self.commits.len() {
            return Err(Error::Sequence);
        }
        if record.outcome == Outcome::NoChange || self.outcome(&record.operation)? != record.outcome
        {
            return Err(Error::DifferentOutcome);
        }
        self.accept(record.clone())
    }

    fn accept(&mut self, record: Record) -> Result<(), Error> {
        self.reserve()?;
        self.apply_reserved(record);
        Ok(())
    }

    fn reserve(&mut self) -> Result<(), Error> {
        if self.commits.len() >= self.limit {
            return Err(Error::Full);
        }
        self.commits.try_reserve(1).map_err(|_| Error::Full)
    }

    fn apply_reserved(&mut self, record: Record) {
        match (&record.operation, record.outcome) {
            (
                Operation::Create {
                    directory, name, ..
                },
                Outcome::Created(object),
            ) => {
                self.set_delta(*directory, name, Some(object));
                self.writable.insert(object);
                self.next_object += 1;
            }
            (Operation::Unlink { directory, name }, Outcome::Unlinked(_)) => {
                self.set_delta(*directory, name, None);
            }
            (
                Operation::Rename {
                    from_directory,
                    from,
                    to_directory,
                    to,
                    ..
                },
                Outcome::Renamed { object, .. },
            ) => {
                self.set_delta(*from_directory, from, None);
                self.set_delta(*to_directory, to, Some(object));
            }
            (Operation::Write { .. } | Operation::Resize { .. }, Outcome::Data) => {}
            _ => unreachable!("outcome checked before accepting a record"),
        }
        self.commits.push(record);
    }

    fn set_delta(&mut self, directory: Directory, name: &[u8], object: Option<Object>) {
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
        }
    }

    fn rename(replace: bool) -> Operation {
        Operation::Rename {
            from_directory: 1,
            from: b"source".to_vec(),
            to_directory: 2,
            to: b"target".to_vec(),
            replace,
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
        assert_eq!(host.replay(&records[1]), Err(Error::Sequence));
        let mut wrong = records[0].clone();
        wrong.baseline = 99;
        assert_eq!(host.replay(&wrong), Err(Error::Version));
        wrong.baseline = 42;
        wrong.generation = 501;
        assert_eq!(host.replay(&wrong), Err(Error::Generation));
        wrong.generation = 500;
        wrong.outcome = Outcome::Created(99);
        assert_eq!(host.replay(&wrong), Err(Error::DifferentOutcome));
        for record in &records {
            host.replay(record).unwrap();
        }
        assert_eq!(host.replay(&records[1]), Err(Error::Sequence));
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
