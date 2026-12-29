use super::*;
use crate::root_stage::tests::{root_fixture, root_fixture_with_limit};
use recovery::restore;

struct Child {
    _temp: tempfile::TempDir,
    root: Arc<RootStage>,
    window: Arc<File>,
    writer: model::wire::Writer,
    end: usize,
    dir: PathBuf,
}

fn store() -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
}

fn write(data: &[u8]) -> Operation {
    Operation::Write {
        object: 3,
        offset: 0,
        data: data.to_vec(),
    }
}

impl Child {
    fn start(dir: &Path, name: &str, limit: usize) -> io::Result<Self> {
        Self::with_retention(dir, name, limit, true)
    }

    fn with_retention(dir: &Path, name: &str, limit: usize, retain: bool) -> io::Result<Self> {
        Self::with_mode(dir, name, limit, |_| {
            if retain {
                Mode::Retained
            } else {
                Mode::Temporary
            }
        })
    }

    fn with_mode(
        dir: &Path,
        name: &str,
        limit: usize,
        mode: impl FnOnce(&File) -> Mode<'_>,
    ) -> io::Result<Self> {
        let (_src, parent, mut writer) = root_fixture_with_limit(true, 40_000)?;
        let w = Arc::new(tempfile::tempfile()?);
        w.set_len(WAL_WINDOW_SIZE as u64)?;
        w.write_all_at(&wal_abi_version().to_le_bytes(), 8)?;
        writer
            .commit(Operation::Create {
                directory: 2,
                name: b"seed".to_vec(),
                mode: 0o600,
                owner: None,
            })
            .unwrap();
        writer.commit(write(b"base")).unwrap();
        let end = writer.bytes().len();
        w.write_all_at(writer.bytes(), WAL_HEADER_SIZE as u64)?;
        w.write_all_at(&(end as u64).to_le_bytes(), 0)?;
        let staged = WAL_MAPPED_PAYLOAD as u64;
        parent.commit_batch_with_barrier(&w, staged, |_| Ok(()))?;
        let digest = parent.freeze_spool(&w, staged)?;
        let source = parent.template.scratch.path();
        let (_temp, root, _) = root_fixture(true)?;
        let dst = root.template.scratch.path();
        fs::create_dir(dst.join("objects"))?;
        for file in ["window", "checkpoint", "objects/3"] {
            fs::hard_link(source.join(file), dst.join(file))?;
        }
        let window = Arc::new(tempfile::tempfile()?);
        load_fork_window(dst, &window)?;
        root.restore_spool_with_barrier(&window, digest, |_| Ok(()))?;
        root.open_segments(dir, name, limit, Limits::parse(None, None)?, mode(&window))?;
        parent.cleanup();
        Ok(Self {
            _temp,
            root: Arc::new(root),
            window,
            writer,
            end,
            dir: dir.join(format!("branch-{name}")),
        })
    }

    fn branch(&self) -> &Branch {
        self.root.segmented.get().unwrap()
    }

    fn stage(&mut self, op: Operation) -> io::Result<()> {
        self.writer
            .commit_stream(op, |_| Ok::<(), model::wire::WireError>(()))
            .unwrap();
        let frame = self.writer.bytes();
        let cut = WAL_MAPPED_PAYLOAD.saturating_sub(self.end).min(frame.len());
        if cut != 0 {
            self.window
                .write_all_at(&frame[..cut], (WAL_HEADER_SIZE + self.end) as u64)?;
        }
        if cut != frame.len() {
            self.window
                .write_all_at(&frame[cut..], wal_spool_offset((self.end + cut) as u64))?;
        }
        self.end += frame.len();
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        self.window
            .write_all_at(&(self.end as u64).to_le_bytes(), 0)?;
        self.root
            .commit_batch(&self.window, self.end.max(WAL_MAPPED_PAYLOAD) as u64)
    }

    fn commit(&mut self, op: Operation) -> io::Result<()> {
        self.stage(op)?;
        self.sync()
    }
}

#[rstest::rstest]
#[case::one_segment(SEGMENT)]
#[case::rotate_per_commit(4096)]
fn fork_delta_no_publication_and_offline_replay(#[case] size: usize) -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut c = Child::start(&dir, "vm", size)?;
    let base = c.root.synced();
    c.commit(write(b"changed"))?;
    c.commit(Operation::Link {
        directory: 2,
        name: b"alias".to_vec(),
        object: 3,
    })?;
    c.commit(Operation::Rename {
        from_directory: 2,
        from: b"seed".to_vec(),
        to_directory: 2,
        to: b"renamed".to_vec(),
        replace: false,
        whiteout: None,
    })?;
    c.commit(Operation::Resize { object: 3, size: 5 })?;
    c.commit(Operation::Unlink {
        directory: 2,
        name: b"alias".to_vec(),
    })?;
    c.sync()?;
    assert_eq!(c.root.synced(), c.end as u64);
    assert_eq!(c.root.cursor.lock().unwrap().end as u64, base);
    assert_eq!(fs::read(c.root.target.join("seed"))?, b"base");
    assert!(!c.root.target.join("renamed").exists());
    assert!(c.root.freeze_spool(&c.window, c.end as u64).is_err());
    {
        let state = c.branch().state.lock().unwrap();
        assert_eq!(state.budget.charged, 5 * PAGE);
        assert_eq!(state.segment, if size == SEGMENT { 0 } else { 4 });
    }
    let out = dir.join("restored");
    assert!(restore(&c.dir, &out, 0).is_err());
    let archive = c.dir.clone();
    let end = c.end;
    c.root.cleanup();
    assert!(c.sync().is_err());
    drop(c);
    assert!(restore(&archive, &out, end as u64 + 1).is_err());
    assert_eq!(restore(&archive, &out, end as u64)?, end);
    assert_eq!(fs::read(out.join("upper/renamed"))?, b"chang");
    assert!(!out.join("upper/alias").exists());
    assert!(!out.join("upper/seed").exists());
    assert_eq!(fs::read(archive.join("objects/3"))?, b"base");
    assert!(restore(&archive, &out, 0).is_err());
    Ok(())
}

#[rstest::rstest]
#[case::invalid_frame("frame")]
#[case::segment_io("io")]
#[case::quota_exhaustion("full")]
#[case::new_segment_collision("rotate")]
fn failed_append_keeps_last_confirmation(#[case] kind: &str) -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut c = Child::start(&dir, "bad", SEGMENT)?;
    c.commit(write(b"good"))?;
    let through = c.end;
    c.stage(write(b"bad"))?;
    {
        let mut state = c.branch().state.lock().unwrap();
        match kind {
            "frame" => c
                .window
                .write_all_at(b"badframe", (WAL_HEADER_SIZE + through) as u64)?,
            "io" => state.log.file = File::open(c.dir.join(segment_name(0)))?,
            "rotate" => {
                state.segment_bytes = 4096;
                create(&c.dir.join(segment_name(1)))?;
            }
            _ => state.budget.limit = state.budget.charged,
        }
    }
    let err = c.sync().unwrap_err();
    if kind == "full" {
        assert_eq!(err.raw_os_error(), Some(libc::ENOSPC));
    }
    assert_eq!(c.root.synced(), through as u64);
    assert!(c.sync().is_err());
    assert!(c.root.reclaim(&c.window, &[0; 8]).is_err());
    c.root.cleanup();
    let out = dir.join("out");
    assert_eq!(restore(&c.dir, &out, through as u64)?, through);
    assert_eq!(fs::read(out.join("upper/seed"))?, b"good");
    Ok(())
}

#[rstest::rstest]
fn shared_reservations_survive_exit() -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut a = Child::start(&dir, "a", SEGMENT)?;
    let mut b = Child::start(&dir, "b", SEGMENT)?;
    let base = b.root.synced();
    for c in [&a, &b] {
        c.branch().state.lock().unwrap().budget.group = RESERVATION;
    }
    a.commit(write(b"aaaa"))?;
    a.root.cleanup();
    assert_eq!(
        b.commit(write(b"bbbb")).unwrap_err().raw_os_error(),
        Some(libc::ENOSPC)
    );
    assert_eq!(b.root.synced(), base);
    b.root.cleanup();
    Ok(())
}

#[test]
#[ignore = "real fork WAL multi-segment test, requires temporary space"]
fn fork_wal_large_segment_recovery() -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut c = Child::start(&dir, "large", SEGMENT)?;
    let base = c.root.synced();
    let current = fs::read(c.dir.join("CURRENT"))?;
    let pin = fs::metadata(c.dir.join("checkpoint"))?.ino();
    for pass in 1..=4u8 {
        let start = c.end;
        for _ in 0..8160 {
            c.stage(write(&vec![pass; model::CHUNK_BYTES]))?;
        }
        assert!((120 << 20..130 << 20).contains(&(c.end - start)));
        c.sync()?;
        c.commit(write(&[pass + 32; 4096]))?;
        assert_eq!(c.root.synced(), c.end as u64);
        assert_eq!(c.root.cursor.lock().unwrap().end as u64, base);
        assert_eq!(fs::read(c.dir.join("CURRENT"))?, current);
        assert_eq!(fs::metadata(c.dir.join("checkpoint"))?.ino(), pin);
        assert_eq!(fs::read(c.root.target.join("seed"))?, b"base");
        let state = c.branch().state.lock().unwrap();
        eprintln!(
            "large archive pass={pass} end={} segment={} charged={}",
            c.end, state.segment, state.budget.charged
        );
        assert_eq!(state.segment, u64::from(pass - 1));
    }
    let end = c.end;
    let archive = c.dir.clone();
    c.root.cleanup();
    drop(c);
    let out = dir.join("restored");
    let through = restore(&archive, &out, end as u64)?;
    assert_eq!(through, end);
    let mut expected = vec![4; model::CHUNK_BYTES];
    expected[..4096].fill(36);
    assert_eq!(fs::read(out.join("upper/seed"))?, expected);
    eprintln!("large archive verified through={through}");
    Ok(())
}

#[rstest::rstest]
fn store_restrictions_and_incomplete_staging() -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let link = dir.join("alias");
    std::os::unix::fs::symlink(&dir, &link)?;
    assert!(private_dir(&link).is_err());
    let open = dir.join("public");
    fs::create_dir(&open)?;
    fs::set_permissions(&open, Permissions::from_mode(0o755))?;
    assert!(private_dir(&open).is_err());
    let mut c = Child::start(&dir, "first", SEGMENT)?;
    assert!(Child::start(&dir, "first", SEGMENT).is_err());
    let initial = c.root.synced();
    c.stage(write(b"staged"))?;
    c.window.write_all_at(&(c.end as u64).to_le_bytes(), 0)?;
    assert!(c.root.commit_batch(&c.window, c.end as u64 - 1).is_err());
    assert_eq!(c.root.synced(), initial);
    c.sync()?;
    assert_eq!(c.root.synced(), c.end as u64);
    c.window.write_all_at(&initial.to_le_bytes(), 0)?;
    assert!(c.root.commit_batch(&c.window, initial).is_err());
    c.root.cleanup();
    Ok(())
}

#[rstest::rstest]
#[case::retained(true)]
#[case::temporary(false)]
fn data_barriers_and_cross_boundary_reads(#[case] retain: bool) -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut c = Child::with_retention(&dir, "reads", 4096, retain)?;
    let mut expected = c.writer.bytes().to_vec();
    let mut check = vec![0; expected.len()];
    c.root.read_wal(&c.window, 0, &mut check)?;
    assert_eq!(check, expected);
    for value in 1..=80u8 {
        c.stage(Operation::PrivateData {
            data: vec![value; model::CHUNK_BYTES],
        })?;
        expected.extend_from_slice(c.writer.bytes());
    }
    let first = c.end;
    c.stage(write(b"pending"))?;
    expected.extend_from_slice(c.writer.bytes());
    c.window.write_all_at(&(first as u64).to_le_bytes(), 0)?;
    DATA_SYNCS.set(0);
    c.root.commit_batch(&c.window, c.end as u64)?;
    assert_eq!(DATA_SYNCS.get(), 1);
    assert_eq!(c.root.synced(), first as u64);
    check.resize(c.end, 0);
    c.root.read_wal(&c.window, 0, &mut check)?;
    assert_eq!(check, expected);
    {
        let mut empty = [1; 64];
        c.window.read_exact_at(&mut empty, WAL_WINDOW_SIZE as u64)?;
        assert_eq!(empty, [0; 64]);
        assert!(!c.dir.join("COMMITS").exists());
    }
    c.sync()?;
    assert_eq!(DATA_SYNCS.get(), 2);
    c.sync()?;
    assert_eq!(DATA_SYNCS.get(), 2);
    c.stage(write(b"updated"))?;
    expected.extend_from_slice(c.writer.bytes());
    check.resize(c.end, 0);
    c.root.read_wal(&c.window, 0, &mut check)?;
    assert_eq!(check, expected);
    c.sync()?;
    c.root.read_wal(&c.window, 0, &mut check)?;
    assert_eq!(check, expected);
    let hint = (WAL_MAPPED_PAYLOAD / model::WAL_BLOCK) as u64;
    c.root.reclaim(&c.window, &hint.to_le_bytes())?;
    expected[WAL_MAPPED_PAYLOAD..WAL_MAPPED_PAYLOAD + model::WAL_BLOCK].fill(0);
    c.root.read_wal(&c.window, 0, &mut check)?;
    assert_eq!(check, expected);
    c.root.cleanup();
    if !retain {
        assert!(!c.dir.try_exists()?);
        assert_eq!(
            c.branch()
                .state
                .lock()
                .unwrap()
                .log
                .file
                .metadata()?
                .nlink(),
            0
        );
        return Ok(());
    }
    let out = dir.join("out");
    assert_eq!(restore(&c.dir, &out, c.end as u64)?, c.end);
    assert_eq!(fs::read(out.join("upper/seed"))?, b"updated");
    assert_eq!(fs::read_dir(out.join("upper"))?.count(), 1);
    Ok(())
}

#[rstest::rstest]
#[case::retained(true)]
#[case::temporary(false)]
fn fork_wal_failed_barrier_freezes_credit_and_releases(#[case] retain: bool) -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut c = Child::with_retention(&dir, "io", SEGMENT, retain)?;
    c.commit(write(b"confirmed"))?;
    let through = c.end;
    let before = c.branch().state.lock().unwrap().log.physical as u64;
    INJECT_SYNC_FAILURE.set(true);
    assert_eq!(
        c.commit(write(b"unconfirmed")).unwrap_err().raw_os_error(),
        Some(libc::EIO)
    );
    assert_eq!(c.root.synced(), through as u64);
    assert!(c.sync().is_err());
    assert!(c.root.reclaim(&c.window, &[0; 8]).is_err());
    c.root.cleanup();
    if !retain {
        assert!(!c.dir.try_exists()?);
        return Ok(());
    }
    // Model loss of the unsynced suffix after a storage error.
    OpenOptions::new()
        .write(true)
        .open(c.dir.join(segment_name(0)))?
        .set_len(before + 6)?;
    let out = dir.join("out");
    assert_eq!(restore(&c.dir, &out, through as u64)?, through);
    assert_eq!(fs::read(out.join("upper/seed"))?, b"confirmed");
    Ok(())
}

#[rstest::rstest]
#[case::segment_removed(0)]
#[case::changed_header(1)]
#[case::changed_data(2)]
#[case::changed_footer(3)]
#[case::short_confirmed_record(4)]
#[case::torn_unconfirmed_header(5)]
#[case::torn_unconfirmed_payload(6)]
#[case::missing_last(7)]
fn fork_wal_replay_fences(#[case] fault: u8) -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut c = Child::start(&dir, "fault", 4096)?;
    for v in [b"aaaa", b"bbbb", b"cccc"] {
        c.commit(write(v))?;
    }
    let out = dir.join("out");
    assert!(restore(&c.dir, &out, c.end as u64).is_err());
    c.root.cleanup();
    let path = c.dir.join(segment_name(2));
    let file = OpenOptions::new().write(true).open(&path)?;
    match fault {
        0 => fs::remove_file(c.dir.join(segment_name(1)))?,
        1 => file.write_all_at(&[0; 8], 8)?,
        2 => file.write_all_at(b"broken", 16)?,
        3 => file.write_all_at(&[0xff; 8], file.metadata()?.len() - 48)?,
        4 => file.set_len(file.metadata()?.len() - 1)?,
        5 => file.write_all_at(b"torn", PAGE)?,
        6 => {
            file.write_all_at(&100u64.to_le_bytes(), PAGE)?;
            file.write_all_at(&(!100u64).to_le_bytes(), PAGE + 8)?;
            file.write_all_at(b"incomplete", PAGE + 16)?;
        }
        _ => fs::remove_file(path)?,
    }
    let result = restore(&c.dir, &out, c.end as u64);
    if matches!(fault, 5 | 6) {
        assert_eq!(result?, c.end);
        assert_eq!(fs::read(out.join("upper/seed"))?, b"cccc");
    } else {
        assert!(result.is_err());
        assert!(!out.exists());
    }
    Ok(())
}

#[test]
#[ignore = "child for fork_wal_process_exit_recovery"]
fn fork_wal_exit_seed() -> io::Result<()> {
    let dir = PathBuf::from(
        std::env::var_os("FORK_WAL_TEST_STORE").ok_or_else(|| invalid("missing store"))?,
    );
    let mut c = Child::start(&dir, "exit", 4096)?;
    c.commit(write(b"first"))?;
    c.commit(write(b"after rotation"))?;
    fs::write(dir.join("observed"), c.end.to_string())?;
    new_segment(&c.dir, 2)?.write_all_at(b"incomplete", 0)?;
    std::process::exit(83)
}

#[rstest::rstest]
fn fork_wal_process_exit_recovery() -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--ignored", "fork_wal_exit_seed"])
        .env("FORK_WAL_TEST_STORE", &dir)
        .env("TMPDIR", &dir)
        .status()?;
    assert_eq!(status.code(), Some(83));
    let end = fs::read_to_string(dir.join("observed"))?
        .parse::<u64>()
        .unwrap();
    let out = dir.join("out");
    assert_eq!(restore(&dir.join("branch-exit"), &out, end)? as u64, end);
    assert_eq!(fs::read(out.join("upper/seed"))?, b"after rotation");
    Ok(())
}

#[rstest::rstest]
fn marked_child_cannot_fall_back_to_a_tree() -> io::Result<()> {
    let (_temp, root, _) = root_fixture(true)?;
    let window = tempfile::tempfile()?;
    root.open_marked_branch(None, &window)?;
    let dir = root.target.parent().unwrap();
    fs::write(dir.join("fork-redo"), b"missing-store")?;
    assert!(root.open_marked_branch(None, &window).is_err());
    assert!(root
        .open_marked_branch(Some(dir.join("different-store")), &window)
        .is_err());
    assert!(root.segmented.get().is_none());
    Ok(())
}

#[rstest::rstest]
fn overwrites_consume_history_even_at_constant_file_size() -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut c = Child::start(&dir, "quota", SEGMENT)?;
    c.branch().state.lock().unwrap().budget.limit = 2 * PAGE;
    c.commit(write(b"aaaa"))?;
    c.commit(write(b"bbbb"))?;
    let through = c.end;
    assert_eq!(
        c.commit(write(b"cccc")).unwrap_err().raw_os_error(),
        Some(libc::ENOSPC)
    );
    assert_eq!(c.root.synced(), through as u64);
    assert!(c.sync().is_err());
    c.root.cleanup();
    let out = dir.join("out");
    assert_eq!(restore(&c.dir, &out, through as u64)?, through);
    assert_eq!(fs::read(out.join("upper/seed"))?, b"bbbb");
    Ok(())
}

#[rstest::rstest]
fn fork_redo_limits_are_bounded_and_shared() -> io::Result<()> {
    let defaults = Limits::parse(None, None)?;
    assert_eq!((defaults.branch, defaults.group), (4 << 30, 64 << 30));
    let limits = Limits::parse(Some(OsStr::new("8")), Some(OsStr::new("96")))?;
    assert_eq!((limits.branch, limits.group), (8 << 30, 96 << 30));
    let tmp = store()?;
    let dir = tmp.path().canonicalize()?;
    let mut ledger = Budget::open(&dir, limits, true)?;
    ledger.charge(PAGE)?;
    assert!(Budget::open(&dir, defaults, true).is_err());
    assert_eq!(
        ledger.charge(8 << 30).unwrap_err().raw_os_error(),
        Some(libc::ENOSPC)
    );
    assert_eq!(ledger.charged, PAGE);
    assert_eq!(ledger.limit, 8 << 30);
    Ok(())
}

#[rstest::rstest]
#[case("0", "1")]
#[case("8", "7")]
#[case("4", "0")]
#[case("8", "18446744073709551615")]
#[case("", "96")]
#[case("-2", "64")]
fn fork_redo_invalid_limits(#[case] branch: &str, #[case] group: &str) {
    assert!(Limits::parse(Some(OsStr::new(branch)), Some(OsStr::new(group))).is_err());
}

fn live_limits() -> Limits {
    Limits {
        branch: RESERVATION,
        group: 2 * RESERVATION,
    }
}

#[test]
#[ignore = "child for fork_wal_live_quota_reclaims_exited_owner"]
fn fork_wal_live_exit_seed() -> io::Result<()> {
    let dir = PathBuf::from(
        std::env::var_os("FORK_WAL_TEST_STORE").ok_or_else(|| invalid("missing store"))?,
    );
    let mut b = Budget::open(&dir, live_limits(), false)?;
    b.charge(PAGE)?;
    std::process::exit(83)
}

#[rstest::rstest]
fn fork_wal_live_quota_reclaims_exited_owner() -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let open = || Budget::open(&dir, live_limits(), false);
    let mut first = open()?;
    first.charge(PAGE)?;
    assert!(Budget::open(&dir, live_limits(), true).is_err());
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(["--ignored", "fork_wal_live_exit_seed"])
        .env("FORK_WAL_TEST_STORE", &dir)
        .status()?;
    assert_eq!(status.code(), Some(83));
    let mut second = open()?;
    second.charge(PAGE)?;
    let mut third = open()?;
    assert_eq!(
        third.charge(PAGE).unwrap_err().raw_os_error(),
        Some(libc::ENOSPC)
    );
    drop(first);
    third.charge(PAGE)?;
    Ok(())
}

#[rstest::rstest]
fn fork_wal_legacy_manifest_and_reservations() -> io::Result<()> {
    let tmp = store()?;
    let dir = tmp.path().canonicalize()?;
    let limits = Limits::parse(None, None)?;
    create(&dir.join("reserved-pages"))?.set_len(RESERVATION / PAGE)?;
    assert!(Budget::open(&dir, limits, false).is_err());
    assert!(!dir.join("quota-v1").try_exists()?);
    let mut c = Child::start(&dir, "legacy", SEGMENT)?;
    let path = c.dir.join("CURRENT");
    let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    manifest.as_object_mut().unwrap().remove("branch_bytes");
    let data = serde_json::to_vec(&manifest)?;
    fs::write(path, &data)?;
    c.branch().state.lock().unwrap().log.chain = Sha256::digest(&data).into();
    c.commit(write(b"old!"))?;
    c.root.cleanup();
    let out = dir.join("out");
    assert_eq!(restore(&c.dir, &out, c.end as u64)?, c.end);
    assert_eq!(fs::read(out.join("upper/seed"))?, b"old!");
    assert_eq!(
        dir.join("reserved-pages").metadata()?.len(),
        2 * RESERVATION / PAGE
    );
    Ok(())
}

#[rstest::rstest]
#[case::enabled(true, false)]
#[case::archive(false, true)]
#[case::temporary_without_opt_in(false, false)]
fn live_lower_lifetime(#[case] live: bool, #[case] retain: bool) -> io::Result<()> {
    let temp = store()?;
    let dir = temp.path().canonicalize()?;
    let mut c = Child::with_mode(&dir, "live", SEGMENT, |w| {
        if live {
            Mode::Partial(w)
        } else if retain {
            Mode::Retained
        } else {
            Mode::Temporary
        }
    })?;
    let mut flag = [0; 8];
    c.window
        .read_exact_at(&mut flag, model::LIVE_LOWER_OFFSET as u64 + 8)?;
    assert_eq!(flag == *model::LIVE_LOWER_MAGIC, live);
    let base = c.root.synced();
    c.stage(Operation::Create {
        directory: 2,
        name: b"live".to_vec(),
        mode: 0o600,
        owner: None,
    })?;
    c.stage(Operation::Resize {
        object: 4,
        size: 65536,
    })?;
    let bind = |lower, size| Operation::BindLower {
        object: 4,
        lower,
        size,
    };
    assert!(c.writer.commit(bind(0, 65536)).is_err());
    assert!(c.writer.commit(bind(1, 65537)).is_err());
    c.stage(bind(7, 65536))?;
    DATA_SYNCS.set(0);
    if !live {
        assert!(c.sync().is_err());
        assert_eq!(base, c.root.synced());
        assert_eq!(DATA_SYNCS.get(), 0);
        c.root.cleanup();
        return Ok(());
    }
    c.sync()?;
    assert_eq!(DATA_SYNCS.get(), 1);
    assert!(c.writer.commit(bind(7, 65536)).is_err());
    assert_eq!(c.root.synced(), c.end as u64);
    assert!(c.end as u64 - base < 4096);
    {
        let state = c.branch().state.lock().unwrap();
        let stats = state.log.live.as_ref().unwrap();
        assert_eq!((stats.count, stats.bytes), (1, 65536));
    }
    c.root.cleanup();
    let output = dir.join("out");
    assert!(!c.dir.try_exists()?);
    assert!(restore(&c.dir, &output, base).is_err());
    assert!(!output.exists());
    Ok(())
}

#[rstest::rstest]
fn live_lower_preserves_root_mask() -> io::Result<()> {
    let file = tempfile::tempfile()?;
    file.set_len(WAL_HEADER_SIZE as u64)?;
    file.write_all_at(
        &(model::ROOT_MASK_CAPACITY as u64).to_le_bytes(),
        model::ROOT_MASK_OFFSET as u64,
    )?;
    file.write_all_at(b"preserve", model::LIVE_LOWER_OFFSET as u64)?;
    assert!(enable_live_lower(&file).is_err());
    let mut bytes = [0; 8];
    file.read_exact_at(&mut bytes, model::LIVE_LOWER_OFFSET as u64)?;
    assert_eq!(&bytes, b"preserve");
    Ok(())
}
