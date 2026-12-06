//! Read-only WAL consumer for a private host stage.

extern crate alloc;

#[path = "wal_namespace_model.rs"]
pub mod model;

use model::{MAX_FILE_BYTES, Namespace, Operation, Outcome, Record, wire::replay_prefix};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions, Permissions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CAPACITY: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 4096;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

struct Stage {
    directories: BTreeMap<u64, PathBuf>,
    files: BTreeMap<u64, File>,
    baseline_paths: BTreeMap<u64, PathBuf>,
    view: Namespace,
    new_files_only: bool,
}

impl Stage {
    fn create(
        source: &Path,
        stage: &Path,
        baseline: u64,
        generation: u64,
        new_files_only: bool,
    ) -> io::Result<Self> {
        let source = source.canonicalize()?;
        let parent = stage
            .parent()
            .ok_or_else(|| invalid("stage needs a parent"))?;
        let parent = parent.canonicalize()?;
        if parent.starts_with(&source) {
            return Err(invalid("stage must be outside the frozen baseline"));
        }
        let stage = parent.join(
            stage
                .file_name()
                .ok_or_else(|| invalid("invalid stage name"))?,
        );
        fs::create_dir(&stage)?;
        let mut directories = BTreeMap::from([(1, stage.clone())]);
        let mut pending = VecDeque::from([(1, source)]);
        let mut entries = Vec::new();
        let mut baseline_paths = BTreeMap::new();
        while let Some((directory, source)) = pending.pop_front() {
            let mut names = fs::read_dir(&source)?.collect::<io::Result<Vec<_>>>()?;
            names.sort_unstable_by_key(|entry| entry.file_name());
            let target = directories[&directory].clone();
            for entry in names {
                let name = entry.file_name();
                let key = name.as_bytes();
                if entries.len() == MAX_ENTRIES || std::str::from_utf8(key).is_err() {
                    return Err(invalid("unsupported baseline size or name"));
                }
                let object = entries.len() as u64 + 1;
                let destination = target.join(&name);
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    fs::create_dir(&destination)?;
                    directories.insert(object + 1, destination);
                    pending.push_back((object + 1, entry.path()));
                } else if kind.is_file() {
                    if !new_files_only {
                        let attrs = entry.path().symlink_metadata()?;
                        if attrs.nlink() != 1 {
                            return Err(invalid("unsupported baseline alias"));
                        }
                        fs::copy(entry.path(), &destination)?;
                        if attrs.len() <= MAX_FILE_BYTES
                            && attrs.mode() & 0o200 != 0
                            && attrs.mode() & 0o6000 == 0
                        {
                            baseline_paths.insert(object, destination);
                        }
                    }
                } else {
                    return Err(invalid("unsupported baseline type"));
                }
                entries.push((directory, key.to_vec(), object));
            }
        }
        let mut view = Namespace::new(
            baseline,
            generation,
            directories.keys().copied().collect(),
            entries,
            CAPACITY as usize,
        )
        .map_err(|error| invalid(format!("baseline: {error:?}")))?;
        view.admit_baseline_writes(baseline_paths.keys().copied());
        Ok(Self {
            directories,
            files: BTreeMap::new(),
            baseline_paths,
            view,
            new_files_only,
        })
    }

    fn pin(
        files: &mut BTreeMap<u64, File>,
        paths: &BTreeMap<u64, PathBuf>,
        object: u64,
    ) -> io::Result<()> {
        if let std::collections::btree_map::Entry::Vacant(entry) = files.entry(object)
            && let Some(path) = paths.get(&object)
        {
            entry.insert(OpenOptions::new().write(true).open(path)?);
        }
        Ok(())
    }

    fn apply(
        directories: &BTreeMap<u64, PathBuf>,
        files: &mut BTreeMap<u64, File>,
        paths: &mut BTreeMap<u64, PathBuf>,
        record: &Record,
        new_files_only: bool,
    ) -> io::Result<()> {
        if new_files_only {
            let supported = match record.result() {
                Outcome::Unlinked(object) => files.contains_key(&object),
                Outcome::Renamed { object, replaced } => {
                    files.contains_key(&object)
                        && replaced.is_none_or(|other| files.contains_key(&other))
                }
                _ => true,
            };
            if !supported {
                return Err(invalid(
                    "new-files-only stage cannot detach a baseline name",
                ));
            }
        }
        let path = |directory, name: &[u8]| directories[&directory].join(OsStr::from_bytes(name));
        let regular = |path: &Path| -> io::Result<()> {
            if !path.symlink_metadata()?.is_file() {
                return Err(invalid("directory or special-file mutation is unsupported"));
            }
            Ok(())
        };
        match record.operation() {
            Operation::Unlink { directory, name } => {
                let Outcome::Unlinked(object) = record.result() else {
                    return Err(invalid("missing unlinked object"));
                };
                let target = path(*directory, name);
                regular(&target)?;
                Self::pin(files, paths, object)?;
                fs::remove_file(target)?;
                paths.remove(&object);
                Ok(())
            }
            Operation::Rename {
                from_directory,
                from,
                to_directory,
                to,
                replace,
            } => {
                let from = path(*from_directory, from);
                let to = path(*to_directory, to);
                regular(&from)?;
                match to.symlink_metadata() {
                    Ok(attrs) if *replace && attrs.is_file() => {}
                    Ok(_) => return Err(invalid("stage destination cannot be replaced")),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                let Outcome::Renamed { object, replaced } = record.result() else {
                    return Err(invalid("missing renamed object"));
                };
                if let Some(replaced) = replaced {
                    Self::pin(files, paths, replaced)?;
                }
                fs::rename(from, &to)?;
                if let Some(replaced) = replaced {
                    paths.remove(&replaced);
                }
                if let Some(path) = paths.get_mut(&object) {
                    *path = to;
                }
                Ok(())
            }
            Operation::Create {
                directory,
                name,
                mode,
            } => {
                let Outcome::Created(object) = record.result() else {
                    return Err(invalid("missing new object ID"));
                };
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(u32::from(*mode))
                    .open(path(*directory, name))?;
                file.set_permissions(Permissions::from_mode(u32::from(*mode)))?;
                files.insert(object, file);
                Ok(())
            }
            Operation::Write {
                object,
                offset,
                data,
            } => {
                Self::pin(files, paths, *object)?;
                files
                    .get(object)
                    .ok_or_else(|| invalid("unknown writable object"))?
                    .write_all_at(data, *offset)
            }
            Operation::Resize { object, size } => {
                Self::pin(files, paths, *object)?;
                files
                    .get(object)
                    .ok_or_else(|| invalid("unknown writable object"))?
                    .set_len(*size)
            }
        }
    }

    fn follow(mut self, window: &File, expected: usize) -> io::Result<()> {
        if window.metadata()?.len() != 4096 + CAPACITY || expected == 0 {
            return Err(invalid("invalid window length or expected count"));
        }
        let mut prefix = Vec::new();
        let mut cursor = 0;
        let mut materialized = 0;
        let deadline = Instant::now() + Duration::from_secs(15);
        println!("WAL_STAGE_READY");
        while materialized < expected {
            let mut length = [0; 8];
            window.read_exact_at(&mut length, 0)?;
            let length = u64::from_le_bytes(length);
            if length > CAPACITY || length < prefix.len() as u64 {
                return Err(invalid("published cursor out of bounds or went backwards"));
            }
            let previous = prefix.len();
            if length as usize > previous {
                prefix.resize(length as usize, 0);
                window.read_exact_at(&mut prefix[previous..], 4096 + previous as u64)?;
                replay_prefix(&mut self.view, &prefix, &mut cursor)
                    .map_err(|error| invalid(format!("WAL: {error:?}")))?;
                if self.view.records().len() > expected {
                    return Err(invalid("unexpected extra transactions"));
                }
                for record in &self.view.records()[materialized..] {
                    Self::apply(
                        &self.directories,
                        &mut self.files,
                        &mut self.baseline_paths,
                        record,
                        self.new_files_only,
                    )?;
                    materialized += 1;
                }
            } else {
                if Instant::now() >= deadline {
                    return Err(invalid("WAL consumer timed out"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        println!("WAL_STAGE_VISIBLE {materialized} {cursor}");
        Ok(())
    }
}

fn main() -> io::Result<()> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let [
        baseline,
        stage,
        window,
        version,
        generation,
        expected,
        options @ ..,
    ] = args.as_slice()
    else {
        return Err(invalid(
            "expected BASELINE NEW_STAGE WINDOW VERSION GENERATION EXPECTED_COUNT [--new-files-only]",
        ));
    };
    let new_files_only = match options {
        [] => false,
        [option] if option == "--new-files-only" => true,
        _ => return Err(invalid("unknown stage layout option")),
    };
    let number = |value: &OsStr| {
        value
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| invalid("invalid number"))
    };
    let expected = usize::try_from(number(expected)?).map_err(|_| invalid("invalid count"))?;
    let window = File::open(window)?;
    Stage::create(
        Path::new(baseline),
        Path::new(stage),
        number(version)?,
        number(generation)?,
        new_files_only,
    )?
    .follow(&window, expected)
}
