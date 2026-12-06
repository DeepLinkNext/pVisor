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
        fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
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

    fn apply_prefix(
        &mut self,
        prefix: &[u8],
        cursor: &mut usize,
        expected: Option<usize>,
    ) -> io::Result<()> {
        let first = self.view.records().len();
        replay_prefix(&mut self.view, prefix, cursor)
            .map_err(|error| invalid(format!("WAL: {error:?}")))?;
        if expected.is_some_and(|count| self.view.records().len() > count) {
            return Err(invalid("unexpected extra transactions"));
        }
        for record in &self.view.records()[first..] {
            Self::apply(
                &self.directories,
                &mut self.files,
                &mut self.baseline_paths,
                record,
                self.new_files_only,
            )?;
        }
        Ok(())
    }

    fn follow(mut self, window: &File, expected: usize) -> io::Result<(usize, usize)> {
        if expected == 0 {
            return Err(invalid("expected count must be positive"));
        }
        let mut prefix = Vec::new();
        let mut cursor = 0;
        let deadline = Instant::now() + Duration::from_secs(15);
        println!("WAL_STAGE_READY");
        while self.view.records().len() < expected {
            if read_published(window, &mut prefix)? {
                self.apply_prefix(&prefix, &mut cursor, Some(expected))?;
            } else {
                if Instant::now() >= deadline {
                    return Err(invalid("WAL consumer timed out"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok((self.view.records().len(), cursor))
    }
}

fn read_published(window: &File, prefix: &mut Vec<u8>) -> io::Result<bool> {
    let mut length = [0; 8];
    window.read_exact_at(&mut length, 0)?;
    let length = u64::from_le_bytes(length);
    let previous = prefix.len();
    if length > CAPACITY || length < previous as u64 {
        return Err(invalid("published cursor out of bounds or went backwards"));
    }
    prefix.resize(length as usize, 0);
    window.read_exact_at(&mut prefix[previous..], 4096 + previous as u64)?;
    Ok(previous != prefix.len())
}

fn main() -> io::Result<()> {
    receive(&std::env::args_os().skip(1).collect::<Vec<_>>())
}

fn receive(args: &[OsString]) -> io::Result<()> {
    let [
        baseline,
        stage,
        window,
        version,
        generation,
        expected,
        options @ ..,
    ] = args
    else {
        return Err(invalid(
            "expected BASELINE NEW_STAGE WINDOW VERSION GENERATION EXPECTED_COUNT|checkpoint [--new-files-only] [--publish-on-complete]",
        ));
    };
    let mut new_files_only = false;
    let mut publish_on_complete = false;
    for option in options {
        match option.to_str() {
            Some("--new-files-only") if !new_files_only => new_files_only = true,
            Some("--publish-on-complete") if !publish_on_complete => publish_on_complete = true,
            _ => return Err(invalid("unknown or duplicate stage option")),
        }
    }
    let number = |value: &OsStr| {
        value
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| invalid("invalid number"))
    };
    let window = File::open(window)?;
    let length = window.metadata()?.len();
    if length != CAPACITY + 4096 && length != CAPACITY + 16384 {
        return Err(invalid("invalid window length"));
    }
    let mut checkpoint = Vec::new();
    let count = if expected == "checkpoint" {
        read_published(&window, &mut checkpoint)?;
        publish_on_complete = true;
        None
    } else {
        Some(usize::try_from(number(expected)?).map_err(|_| invalid("invalid count"))?)
    };
    let source = Path::new(baseline);
    let stage = Path::new(stage);
    let version = number(version)?;
    let generation = number(generation)?;
    let replay = |path: &Path| {
        let mut stage = Stage::create(source, path, version, generation, new_files_only)?;
        if let Some(count) = count {
            return stage.follow(&window, count);
        }
        let mut cursor = 0;
        stage.apply_prefix(&checkpoint, &mut cursor, None)?;
        Ok((stage.view.records().len(), cursor))
    };
    let (materialized, cursor) = if publish_on_complete {
        publish_stage(source, stage, replay)?
    } else {
        replay(stage)?
    };
    println!("WAL_STAGE_VISIBLE {materialized} {cursor}");
    Ok(())
}

fn publish_stage<T>(
    source: &Path,
    stage: &Path,
    replay: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    let parent = stage
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    if parent.starts_with(source.canonicalize()?) {
        return Err(invalid("stage must be outside the frozen baseline"));
    }
    let name = stage
        .file_name()
        .ok_or_else(|| invalid("invalid stage name"))?;
    let stage = parent.join(name);
    let require_absent = || match stage.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "stage exists")),
    };
    require_absent()?;
    let mut scratch_name = name.to_os_string();
    scratch_name.push(".pending");
    let scratch = parent.join(scratch_name);
    fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    let candidate = scratch.join("stage");
    let result = replay(&candidate).and_then(|result| {
        require_absent()?;
        fs::rename(&candidate, &stage)?;
        Ok(result)
    });
    match result {
        Ok(value) => {
            fs::remove_dir(&scratch).map_err(|error| {
                io::Error::other(format!("stage published; scratch cleanup: {error}"))
            })?;
            Ok(value)
        }
        Err(error) => {
            if let Err(cleanup) = fs::remove_dir_all(&scratch) {
                return Err(io::Error::other(format!(
                    "{error}; scratch cleanup: {cleanup}"
                )));
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use super::{model::wire::Writer, *};

    #[test]
    fn guest_checkpoints_materialize_complete_private_stages() -> io::Result<()> {
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let path =
            std::env::temp_dir().join(format!("pvisor-wal-checkpoint-{}", std::process::id()));
        fs::create_dir(&path)?;
        let fixture = Fixture(path);
        let root = &fixture.0;
        let baseline = root.join("baseline");
        fs::create_dir(&baseline)?;
        fs::write(baseline.join("index"), b"original")?;
        let window = root.join("window");
        let ram = File::create_new(&window)?;
        ram.set_len(4096 + CAPACITY)?;
        let stage = |name: &str| {
            receive(&[
                baseline.clone().into_os_string(),
                root.join(name).into_os_string(),
                window.clone().into_os_string(),
                "41".into(),
                "31".into(),
                "checkpoint".into(),
            ])
        };
        let mut publications = 0;
        let mut publish = |offset: usize, frames: &[u8]| {
            ram.write_all_at(frames, 4096 + offset as u64)?;
            ram.write_all_at(&((offset + frames.len()) as u64).to_le_bytes(), 0)?;
            publications += 1;
            Ok::<_, io::Error>(())
        };

        let view = Namespace::new(41, 31, vec![1], vec![(1, b"index".to_vec(), 1)], 128).unwrap();
        let mut writer = Writer::new(view, CAPACITY as usize);
        let Outcome::Created(object) = writer
            .commit(Operation::Create {
                directory: 1,
                name: b"index.lock".to_vec(),
                mode: 0o644,
            })
            .unwrap()
        else {
            panic!("expected created object")
        };
        for offset in 0..96 {
            writer
                .commit(Operation::Write {
                    object,
                    offset,
                    data: vec![offset as u8],
                })
                .unwrap();
        }
        writer
            .commit(Operation::Rename {
                from_directory: 1,
                from: b"index.lock".to_vec(),
                to_directory: 1,
                to: b"index".to_vec(),
                replace: true,
            })
            .unwrap();
        stage("before")?;
        assert_eq!(fs::read(root.join("before/index"))?, b"original");
        assert!(!root.join("before/index.lock").exists());

        writer.checkpoint(&mut publish)?;
        stage("first")?;
        let contents: Vec<u8> = (0..96).collect();
        assert_eq!(fs::read(root.join("first/index"))?, contents);
        assert!(!root.join("first/index.lock").exists());
        writer.checkpoint(&mut publish)?;
        writer
            .commit(Operation::Resize { object, size: 5 })
            .unwrap();
        writer.checkpoint(&mut publish)?;
        assert_eq!(publications, 2);
        stage("second")?;
        assert_eq!(fs::read(root.join("second/index"))?, contents[..5]);
        assert_eq!(fs::read(root.join("first/index"))?, contents);
        assert_eq!(fs::read(baseline.join("index"))?, b"original");
        assert!(stage("first").is_err());
        assert_eq!(fs::read(root.join("first/index"))?, contents);

        // Shorten the published prefix inside the final frame.
        ram.write_all_at(&((writer.bytes().len() - 1) as u64).to_le_bytes(), 0)?;
        assert!(stage("damaged").is_err());
        assert!(!root.join("damaged").exists());
        assert!(!root.join("damaged.pending").exists());
        Ok(())
    }
}
