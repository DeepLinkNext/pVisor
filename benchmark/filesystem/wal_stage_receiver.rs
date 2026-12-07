//! Read-only WAL consumer for a private host stage.

extern crate alloc;

#[path = "wal_namespace_model.rs"]
pub mod model;

include!("../../crates/pvisor-vm/src/root_stage/replay.rs");

use std::time::{Duration, Instant};

impl Stage {
    fn apply_prefix(
        &mut self,
        prefix: &[u8],
        cursor: &mut usize,
        expected: Option<usize>,
    ) -> io::Result<()> {
        let first = self.view.records().len();
        replay_prefix(&mut self.view, prefix, cursor)
            .map_err(|error| invalid(format!("WAL: {error:?}")))?;
        if expected.is_some_and(|count| self.view.record_count() > count) {
            return Err(invalid("unexpected extra transactions"));
        }
        for record in &self.view.records()[first..] {
            self.tree.apply(record)?;
        }
        self.view.discard_records();
        Ok(())
    }

    fn prepare_root_upper(&self, tree: &Path) -> io::Result<()> {
        let upper = tree.join("upper");
        let work = tree.join("work");
        if self.tree.directories.get(&2) != Some(&upper)
            || self.tree.directories.get(&3) != Some(&work)
        {
            return Err(invalid(
                "rootfs WAL requires the original upper and work directories",
            ));
        }
        for dir in self
            .tree
            .directories
            .values()
            .filter(|dir| dir.starts_with(&upper))
        {
            for entry in fs::read_dir(dir)? {
                let name = entry?.file_name();
                if name.as_bytes().starts_with(b".wh.")
                    || cfg!(target_os = "macos")
                        && name
                            .as_bytes()
                            .get(..4)
                            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b".wh."))
                {
                    return Err(invalid("reserved overlay name in rootfs WAL"));
                }
            }
        }
        for (id, dir) in &self.tree.directories {
            if dir.starts_with(&upper)
                && self
                    .view
                    .directory_xattrs(*id)
                    .any(|(name, value)| name == b"user.overlay.opaque" && value == b"y")
            {
                File::create_new(dir.join(".wh..wh..opq"))?;
            }
        }
        for object in &self.tree.whiteouts {
            let Some(path) = self.tree.file_path(*object) else {
                continue;
            };
            if !path.starts_with(&upper) {
                continue;
            }
            let mut marker = OsString::from(".wh.");
            marker.push(
                path.file_name()
                    .ok_or_else(|| invalid("missing whiteout name"))?,
            );
            if marker == ".wh..pvisor-root-metadata" {
                return Err(invalid("whiteout conflicts with root metadata marker"));
            }
            fs::File::create_new(path.with_file_name(marker))?;
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn finish(self, cursor: usize) -> io::Result<(usize, usize)> {
        for &object in self.tree.guest_attrs.keys() {
            self.tree.finish_owner(object)?;
        }
        // A read-only parent must remain traversable until its children are finalized.
        let mut directories: Vec<_> = self.tree.directories.into_iter().collect();
        directories.sort_unstable_by_key(|(_, path)| core::cmp::Reverse(path.components().count()));
        for (id, path) in directories {
            for (name, value) in self.view.directory_xattrs(id) {
                guest_stat::write_named(&path, &std::ffi::CString::new(name)?, value)?;
            }
            fs::set_permissions(path, self.tree.directory_modes[&id].clone())?;
        }
        Ok((self.view.record_count(), cursor))
    }

    fn replay_to(
        &mut self,
        window: &File,
        cursor: &mut usize,
        end: usize,
        expected: Option<usize>,
    ) -> io::Result<()> {
        read_frames(
            cursor,
            end,
            |bytes, offset| window.read_exact_at(bytes, 4096 + offset as u64),
            |frame| self.apply_prefix(frame, &mut 0, expected),
        )
    }

    fn follow(
        mut self,
        window: &File,
        expected: usize,
        streaming: bool,
    ) -> io::Result<(usize, usize)> {
        if expected == 0 {
            return Err(invalid("expected count must be positive"));
        }
        let mut cursor = 0;
        let mut deadline = Instant::now() + Duration::from_secs(15);
        println!("WAL_STAGE_READY");
        while self.view.record_count() < expected {
            let end = published_end(window, cursor, streaming)?;
            if cursor < end {
                self.replay_to(window, &mut cursor, end, Some(expected))?;
                deadline = Instant::now() + Duration::from_secs(15);
            } else {
                if Instant::now() >= deadline {
                    return Err(invalid("WAL consumer timed out"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.finish(cursor)
    }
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
            "expected BASELINE NEW_STAGE WINDOW VERSION GENERATION EXPECTED_COUNT|checkpoint [--new-files-only] [--publish-on-complete] [--rootfs-upper]",
        ));
    };
    let mut new_files_only = false;
    let mut publish_on_complete = false;
    let mut rootfs_upper = false;
    for option in options {
        match option.to_str() {
            Some("--rootfs-upper") if !rootfs_upper => rootfs_upper = true,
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
    let mut format = [0; 8];
    window.read_exact_at(&mut format, 8)?;
    let streaming = &format == b"GWNSPL01";
    if !(streaming && length >= CAPACITY + 4096
        || length == CAPACITY + 4096
        || length == CAPACITY + 16384)
    {
        return Err(invalid("invalid window length"));
    }
    let mut checkpoint = 0;
    let count = if expected == "checkpoint" {
        checkpoint = published_end(&window, 0, streaming)?;
        publish_on_complete = true;
        None
    } else {
        Some(usize::try_from(number(expected)?).map_err(|_| invalid("invalid count"))?)
    };
    if rootfs_upper && (count.is_some() || new_files_only) {
        return Err(invalid("rootfs upper requires a complete checkpoint"));
    }
    let source = Path::new(baseline);
    if rootfs_upper {
        let mut entries = fs::read_dir(source)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        if entries.len() != 2 {
            return Err(invalid(
                "rootfs WAL backing must contain only upper and work",
            ));
        }
        for (entry, name) in entries.iter().zip(["upper", "work"]) {
            if entry.file_name() != name
                || !entry.file_type()?.is_dir()
                || fs::read_dir(entry.path())?.next().transpose()?.is_some()
            {
                return Err(invalid(
                    "rootfs WAL backing requires empty upper and work directories",
                ));
            }
        }
    }
    let stage = Path::new(stage);
    let version = number(version)?;
    let generation = number(generation)?;
    let replay = |path: &Path| {
        let mut stage = Stage::create(source, path, version, generation, new_files_only)?;
        if let Some(count) = count {
            return stage.follow(&window, count, streaming);
        }
        let mut cursor = 0;
        stage.replay_to(&window, &mut cursor, checkpoint, None)?;
        if rootfs_upper {
            stage.prepare_root_upper(path)?;
        }
        stage.finish(cursor)
    };
    let (materialized, cursor) = if publish_on_complete {
        if rootfs_upper {
            publish_stage(source, stage, |candidate| {
                let tree = candidate.with_file_name("wal-tree");
                let result = replay(&tree)?;
                fs::rename(tree.join("upper"), candidate)?;
                fs::remove_dir_all(tree)?;
                Ok(result)
            })?
        } else {
            publish_stage(source, stage, replay)?
        }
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

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sparse_root_upper_translates_whiteouts_and_keeps_work_private() -> io::Result<()> {
        let root =
            std::env::temp_dir().join(format!("pvisor-wal-sparse-upper-{}", std::process::id()));
        fs::create_dir(&root)?;
        let _fixture = Fixture(root.clone());
        let base = root.join("base");
        fs::create_dir_all(base.join("upper"))?;
        fs::create_dir(base.join("work"))?;
        let view = Namespace::new(
            1,
            2,
            vec![1, 2, 3],
            vec![(1, b"upper".to_vec(), 1), (1, b"work".to_vec(), 2)],
            8,
        )
        .unwrap();
        let mut writer = Writer::new(view, CAPACITY as usize);
        writer
            .commit(Operation::Whiteout {
                directory: 3,
                name: b"tmp".to_vec(),
            })
            .unwrap();
        writer
            .commit(Operation::Rename {
                from_directory: 3,
                from: b"tmp".to_vec(),
                to_directory: 2,
                to: b"gone".to_vec(),
                replace: true,
            })
            .unwrap();
        let file = File::create_new(root.join("window"))?;
        file.set_len(CAPACITY + 4096)?;
        file.write_all_at(writer.bytes(), 4096)?;
        file.write_all_at(&(writer.bytes().len() as u64).to_le_bytes(), 0)?;
        let args = [
            base.into_os_string(),
            root.join("stage").into_os_string(),
            root.join("window").into_os_string(),
            "1".into(),
            "2".into(),
            "checkpoint".into(),
            "--rootfs-upper".into(),
        ];
        receive(&args)?;
        let paths = fs::read_dir(root.join("stage"))?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        assert_eq!(paths, [OsString::from(".wh.gone")]);
        assert_eq!(fs::metadata(root.join("stage/.wh.gone"))?.len(), 0);
        assert_eq!(
            receive(&args).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::write(root.join("base/upper/unexpected"), b"preserve")?;
        assert_eq!(
            receive(&args).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        Ok(())
    }

    #[test]
    fn checkpoint_replays_guest_ids_without_changing_native_owners() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("pvisor-wal-owners-{}", std::process::id()));
        fs::create_dir(&root)?;
        let _fixture = Fixture(root.clone());
        let base = root.join("base");
        fs::create_dir(&base)?;
        guest_stat::write(&base, b"123:456:0750")?;
        fs::write(base.join("data"), b"frozen")?;
        guest_stat::write(&base.join("data"), b"100:200:0644")?;
        let stage = root.join("candidate");
        let mut receiver = Stage::create(&base, &stage, 5, 1, false)?;
        let view = Namespace::new(5, 1, vec![1], vec![(1, b"data".into(), 1)], 8).unwrap();
        let mut writer = Writer::new(view, CAPACITY as usize);
        let baseline_metadata = fs::metadata(base.join("data"))?;
        assert_eq!(guest_stat::read(&stage)?, Some(b"123:456:0750".to_vec()));
        assert_eq!(
            guest_stat::read(&stage.join("data"))?,
            Some(b"100:200:0644".to_vec())
        );
        writer
            .commit(Operation::SetAttrs {
                object: 1,
                uid: 9988,
                gid: 8877,
                mode: 0o400,
            })
            .unwrap();
        let mut cursor = 0;
        receiver.apply_prefix(writer.bytes(), &mut cursor, None)?;
        receiver.finish(cursor)?;
        let persisted = fs::metadata(stage.join("data"))?;
        assert_eq!(persisted.uid(), fs::metadata(&stage)?.uid());
        assert_eq!(persisted.mode() & 0o777, 0o400);
        assert_eq!(
            guest_stat::read(&stage.join("data"))?,
            Some(b"9988:8877:0400".to_vec())
        );
        assert_eq!(
            guest_stat::read(&base.join("data"))?,
            Some(b"100:200:0644".to_vec())
        );
        assert_eq!(
            fs::metadata(base.join("data"))?.mode(),
            baseline_metadata.mode()
        );
        Ok(())
    }

    #[test]
    fn replay_uses_live_aliases_and_retains_detached_file_handles() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("pvisor-wal-links-{}", std::process::id()));
        fs::create_dir(&root)?;
        let _fixture = Fixture(root.clone());
        let base = root.join("base");
        fs::create_dir(&base)?;
        fs::write(base.join("original"), b"frozen")?;
        fs::set_permissions(base.join("original"), Permissions::from_mode(0o600))?;
        let stage = root.join("stage");
        let mut receiver = Stage::create(&base, &stage, 4, 2, false)?;
        let mut view = Namespace::new(4, 2, vec![1], vec![(1, b"original".into(), 1)], 16).unwrap();
        view.admit_baseline_writes([1]);
        let mut writer = Writer::new(view, CAPACITY as usize);
        let link = |name: &[u8]| Operation::Link {
            directory: 1,
            name: name.into(),
            object: 1,
        };
        let unlink = |name: &[u8]| Operation::Unlink {
            directory: 1,
            name: name.into(),
        };
        for op in [
            link(b"first"),
            unlink(b"original"),
            Operation::Symlink {
                directory: 1,
                name: b"original".into(),
                target: "../base/original".into(),
            },
            link(b"second"),
            Operation::Write {
                object: 1,
                offset: 0,
                data: b"edited".into(),
            },
        ] {
            writer.commit(op).unwrap();
        }
        let mut cursor = 0;
        receiver.apply_prefix(writer.bytes(), &mut cursor, None)?;
        assert_eq!(fs::read(stage.join("second"))?, b"edited");
        let first = fs::metadata(stage.join("first"))?;
        assert_eq!(first.ino(), fs::metadata(stage.join("second"))?.ino());
        assert_eq!(first.nlink(), 2);
        for op in [
            unlink(b"first"),
            unlink(b"second"),
            Operation::Resize { object: 1, size: 2 },
        ] {
            writer.commit(op).unwrap();
        }
        receiver.apply_prefix(writer.bytes(), &mut cursor, None)?;
        receiver.finish(cursor)?;
        assert_eq!(fs::read_dir(&stage)?.count(), 1);
        assert_eq!(
            fs::read_link(stage.join("original"))?,
            Path::new("../base/original")
        );
        assert_eq!(fs::read(base.join("original"))?, b"frozen");
        Ok(())
    }

    #[test]
    fn moved_baseline_directories_retain_child_identities_and_final_modes() -> io::Result<()> {
        let root =
            std::env::temp_dir().join(format!("pvisor-wal-moved-tree-{}", std::process::id()));
        fs::create_dir(&root)?;
        let base = root.join("base");
        fs::create_dir_all(base.join("src/sub"))?;
        fs::write(base.join("src/sub/input"), b"baseline")?;
        fs::set_permissions(base.join("src/sub/input"), Permissions::from_mode(0o444))?;
        let stage = root.join("stage");
        let mut receiver = Stage::create(&base, &stage, 12, 9, false)?;
        let mut writer = Writer::new(
            Namespace::new(
                12,
                9,
                vec![1, 2, 3],
                vec![
                    (1, b"src".into(), 1),
                    (2, b"sub".into(), 2),
                    (3, b"input".into(), 3),
                ],
                20,
            )
            .unwrap(),
            CAPACITY as usize,
        );
        for op in [
            Operation::Mkdir {
                directory: 1,
                name: b"build".into(),
                mode: 0o750,
                owner: None,
            },
            Operation::Rename {
                from_directory: 1,
                from: b"src".into(),
                to_directory: 5,
                to: b"moved".into(),
                replace: false,
            },
            Operation::Chmod {
                object: 3,
                mode: 0o640,
            },
            Operation::Chmod {
                object: 4,
                mode: 0o550,
            },
            Operation::Create {
                directory: 3,
                name: b"new".into(),
                mode: 0o600,
                owner: None,
            },
            Operation::Write {
                object: 5,
                offset: 0,
                data: b"new".to_vec(),
            },
        ] {
            writer.commit(op).unwrap();
        }
        let mut cursor = 0;
        receiver.apply_prefix(writer.bytes(), &mut cursor, None)?;
        receiver.finish(cursor)?;
        assert!(!stage.join("src").exists());
        assert_eq!(fs::read(stage.join("build/moved/sub/input"))?, b"baseline");
        assert_eq!(fs::read(stage.join("build/moved/sub/new"))?, b"new");
        assert_eq!(
            fs::metadata(stage.join("build/moved/sub/input"))?.mode() & 0o777,
            0o640
        );
        assert_eq!(
            fs::metadata(base.join("src/sub/input"))?.mode() & 0o777,
            0o444
        );
        assert_eq!(fs::metadata(stage.join("build"))?.mode() & 0o777, 0o550);
        fs::set_permissions(stage.join("build"), Permissions::from_mode(0o700))?;
        fs::remove_dir_all(root)
    }

    #[test]
    fn growing_log_replays_only_the_sampled_prefix() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("pvisor-wal-stream-{}", std::process::id()));
        fs::create_dir(&root)?;
        let _fixture = Fixture(root.clone());
        let baseline = root.join("baseline");
        fs::create_dir(&baseline)?;
        let path = root.join("window");
        let file = File::create_new(&path)?;
        file.set_len(4096 + CAPACITY)?;
        file.write_all_at(b"GWNSPL01", 8)?;
        let view = Namespace::new(7, 2, vec![1], vec![], usize::MAX).unwrap();
        let mut writer = Writer::new(view, model::wire::MAX_FRAME);
        let mut end = 0u64;
        let mut append = |frame: &[u8]| {
            file.write_all_at(frame, 4096 + end).unwrap();
            end += frame.len() as u64;
            Ok::<_, model::wire::WireError>(())
        };
        let Outcome::Created(object) = writer
            .commit_stream(
                Operation::Create {
                    directory: 1,
                    name: b"file".to_vec(),
                    mode: 0o600,
                    owner: None,
                },
                &mut append,
            )
            .unwrap()
        else {
            panic!("expected a new file")
        };
        for i in 0..65 {
            writer
                .commit_stream(
                    Operation::Write {
                        object,
                        offset: i * model::CHUNK_BYTES as u64,
                        data: vec![i as u8; model::CHUNK_BYTES],
                    },
                    &mut append,
                )
                .unwrap();
        }
        assert!(end > CAPACITY);
        let receive_at = |name: &str, cursor: u64| {
            file.write_all_at(&cursor.to_le_bytes(), 0)?;
            receive(&[
                baseline.clone().into_os_string(),
                root.join(name).into_os_string(),
                path.clone().into_os_string(),
                "7".into(),
                "2".into(),
                "checkpoint".into(),
            ])
        };
        receive_at("before", 0)?;
        assert!(!root.join("before/file").exists());
        receive_at("after", end)?;
        let bytes = fs::read(root.join("after/file"))?;
        assert_eq!(bytes.len(), 65 * model::CHUNK_BYTES);
        for (i, block) in bytes.chunks(model::CHUNK_BYTES).enumerate() {
            assert!(block.iter().all(|&v| v == i as u8));
        }
        file.write_all_at(b"!", 4096 + end - 1)?;
        assert!(receive_at("invalid", end).is_err());
        assert!(!root.join("invalid").exists());
        assert_eq!(fs::read(root.join("after/file"))?, bytes);
        Ok(())
    }

    #[test]
    fn guest_checkpoints_materialize_complete_private_stages() -> io::Result<()> {
        let path =
            std::env::temp_dir().join(format!("pvisor-wal-checkpoint-{}", std::process::id()));
        fs::create_dir(&path)?;
        let fixture = Fixture(path);
        let root = &fixture.0;
        let baseline = root.join("baseline");
        fs::create_dir(&baseline)?;
        fs::write(baseline.join("index"), b"original")?;
        let private = baseline.join("private");
        fs::create_dir(&private)?;
        fs::set_permissions(&private, Permissions::from_mode(0o700))?;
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

        let view = Namespace::new(
            41,
            31,
            vec![1, 3],
            vec![(1, b"index".to_vec(), 1), (1, b"private".to_vec(), 2)],
            128,
        )
        .unwrap();
        let mut writer = Writer::new(view, CAPACITY as usize);
        let Outcome::Created(object) = writer
            .commit(Operation::Create {
                directory: 1,
                name: b"index.lock".to_vec(),
                mode: 0o644,
                owner: None,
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
        assert_eq!(
            fs::metadata(root.join("first/private"))?.mode() & 0o777,
            0o700
        );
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
