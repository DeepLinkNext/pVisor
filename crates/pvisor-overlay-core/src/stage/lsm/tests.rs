use super::*;
use rstest::rstest;

#[rstest]
fn published_view_excludes_later_writes_without_taking_the_writer_lease() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let file = Path::new("file");
    let mut writer = LsmStage::create_segmented(root.path())?;
    let first = writer.commit(&[Edit::Put(file, b"first")])?;
    let later = writer.commit(&[Edit::Put(file, b"later")])?;
    let view = LsmStage::published_view(root.path(), first)?;
    assert_eq!(view.latest(), first);
    assert!(view.read(later, file).is_err());
    writer.commit(&[Edit::Put(file, b"last")])?;
    assert_eq!(view.read(first, file)?.unwrap(), b"first");
    let mut forged = first;
    forged.digest[0] ^= 1;
    assert!(LsmStage::published_view(root.path(), forged).is_err());
    assert!(LsmStage::open(root.path(), later).is_err());
    Ok(())
}

#[rstest]
#[case::different_base(true)]
#[case::missing_whiteout(false)]
fn delta_replay_checks_base_and_compacted_source(#[case] wrong_base: bool) -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let genesis = store.head();
    let tip = store.commit(&[Edit::Put(Path::new("file"), b"content")])?;
    let base = store.compact_range(genesis, tip)?;
    let other = store.compact_range(genesis, tip)?;
    let mut delta = pack::Delta::default();
    delta.cuts.insert(b"file".to_vec());
    let source = store.publish_delta(base, None, delta, &[])?;
    let bound = if wrong_base { other } else { base };
    let (digest, _) = store
        .storage
        .publish_delta(bound, &pack::Delta::default(), &[], None)?;
    let commit = Commit::new(base, Kind::Delta(digest), (!wrong_base).then_some(source))?;
    let record = storage::encode(source, &commit, &Changes::new())?;
    let forged = store.storage.append(source, &record, &[])?;
    drop(store);
    if wrong_base {
        assert!(StagePack::open(root.path(), forged).is_err());
    }
    assert!(LsmStage::open(root.path(), forged).is_err());
    Ok(())
}

#[rstest]
#[case::missing("missing")]
#[case::corrupt("corrupt")]
#[case::symlink("symlink")]
#[case::writable("writable")]
fn invalid_pack_is_never_rebuilt_or_silently_ignored(#[case] fault: &str) -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let base = store.head();
    let tip = store.commit(&[Edit::Put(Path::new("file"), b"content")])?;
    let flat = store.compact_range(base, tip)?;
    drop(store);
    let path = fs::read_dir(root.path().join("workspace/packs"))?
        .next()
        .unwrap()?
        .path();
    match fault {
        "missing" => fs::remove_file(path)?,
        "corrupt" => {
            let mut bytes = fs::read(&path)?;
            bytes[48] ^= 1;
            fs::remove_file(&path)?;
            fs::write(&path, bytes)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o400))?;
        }
        "symlink" => {
            let other = root.path().join("other");
            fs::rename(&path, &other)?;
            std::os::unix::fs::symlink(other, path)?;
        }
        "writable" => fs::set_permissions(path, fs::Permissions::from_mode(0o600))?,
        _ => unreachable!(),
    }
    assert!(StagePack::open(root.path(), flat).is_err());
    assert!(LsmStage::open(root.path(), flat).is_err());
    Ok(())
}

#[test]
fn pack_without_published_wal_is_invisible_and_retry_reuses_it() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let base = store.head();
    let tip = store.commit(&[Edit::Put(Path::new("a"), b"a")])?;
    let obstacle = root.path().join("workspace/wal/0000000000000002.log");
    fs::create_dir(&obstacle)?;
    assert!(store.compact_range(base, tip).is_err());
    assert_eq!(store.latest(), tip);
    drop(store);
    fs::remove_dir(&obstacle)?;
    let mut store = LsmStage::open(root.path(), tip)?;
    assert_eq!(store.latest(), tip);
    let flat = store.compact_range(base, tip)?;
    assert_eq!(
        fs::read_dir(root.path().join("workspace/packs"))?.count(),
        1
    );
    assert_eq!(StagePack::open(root.path(), flat)?.len(), 1);
    Ok(())
}

#[test]
fn inline_baseline_reopens_without_packs() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let base = store.head();
    let tip = store.commit(&[Edit::Put(Path::new("file"), b"bytes")])?;
    let commit = Commit::new(base, Kind::Baseline, Some(tip))?;
    let changes = store.difference(base, tip)?;
    let record = storage::encode(tip, &commit, &changes)?;
    let flat = store.storage.append(tip, &record, &[])?;
    drop(store);
    let store = LsmStage::open(root.path(), flat)?;
    assert!(store.diff(flat, tip)?.is_empty());
    assert!(StagePack::open(root.path(), flat).is_err());
    Ok(())
}

#[test]
fn compacted_view_stops_at_one_layer_and_rejects_a_forged_baseline() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let base = store.head();
    let file = store.commit(&[Edit::Put(Path::new("live"), b"live")])?;
    let mut tip = file;
    for _ in 0..10 {
        tip = store.fork(tip)?;
    }
    assert_eq!(store.view(tip)?.len(), 11);
    let flat = store.compact_range(base, tip)?;
    assert_eq!(store.view(flat)?.len(), 1);
    let child = store.fork(flat)?;
    assert_eq!(store.view(child)?.len(), 2);
    drop(store);
    let mut store = LsmStage::open(root.path(), child)?;
    assert_eq!(store.view(flat)?.len(), 1);
    assert_eq!(store.view(child)?.len(), 2);
    // A valid checksum alone must not authorize omission of a live file.
    let commit = Commit::new(base, Kind::Baseline, Some(tip))?;
    let record = storage::encode(child, &commit, &Changes::new())?;
    store.storage.append(child, &record, &[])?;
    drop(store);
    assert!(LsmStage::open(root.path(), child).is_err());
    Ok(())
}

#[test]
fn historical_time_resolution_respects_pinned_ancestry_and_clock_reversal() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let at = |parent: Revision, time_ms, fork| Commit {
        parent: parent.number,
        time_ms: Some(time_ms),
        kind: if fork { Kind::Fork } else { Kind::Edit },
        source: None,
    };
    let first = store.publish(Changes::new(), &[], at(store.head(), 100, false))?;
    let second = store.publish(Changes::new(), &[], at(first, 100, false))?;
    let third = store.publish(Changes::new(), &[], at(second, 200, false))?;
    let branch = store.publish(Changes::new(), &[], at(first, 300, true))?;
    let reversed = store.publish(Changes::new(), &[], at(third, 90, false))?;
    drop(store);
    let store = LsmStage::open(root.path(), reversed)?;
    assert!(store.at_time(third, 99).is_err());
    assert_eq!(store.at_time(third, 100)?, second);
    assert_eq!(store.at_time(third, 199)?, second);
    assert_eq!(store.at_time(branch, 299)?, first);
    assert_eq!(store.at_time(branch, 300)?, branch);
    assert!(store.at_time(reversed, 300).is_err());
    assert_eq!(store.revision(reversed.number())?, reversed);
    Ok(())
}

#[test]
fn legacy_linear_history_is_not_assigned_a_synthetic_time() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let store = LsmStage::create(root.path())?;
    let initial = store.head();
    drop(store);
    let mut bytes = b"PVREDO01".to_vec();
    bytes.extend(0u64.to_le_bytes());
    bytes.extend(initial.digest);
    bytes.push(0);
    bytes.extend(Sha256::digest(&bytes));
    fs::write(
        root.path().join("workspace/wal/0000000000000001.log"),
        bytes,
    )?;
    let mut store = LsmStage::open(root.path(), initial)?;
    let legacy = store.head();
    assert_eq!(store.committed_at(legacy)?, None);
    let branch = store.fork(legacy)?;
    drop(store);
    let store = LsmStage::open(root.path(), branch)?;
    assert_eq!(store.parent(branch)?, Some(legacy));
    assert_eq!(store.head(), legacy);
    assert!(store.at_time(branch, 0).is_err());
    Ok(())
}

#[rstest]
#[case::old_payload("1.seg")]
#[case::old_record("wal/0000000000000001.log")]
#[case::tip("wal/0000000000000002.log")]
fn corrupt_history_blocks_reopen_without_repair(#[case] relative: &str) -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create(root.path())?;
    let name = Path::new("file");
    let old = stage.commit(&[Edit::Put(name, b"old")])?;
    let tip = stage.commit(&[Edit::Put(name, b"new")])?;
    let path = root.path().join("workspace").join(relative);
    let mut bytes = fs::read(&path)?;
    bytes[0] ^= 1;
    fs::write(&path, &bytes)?;
    if relative == "1.seg" {
        assert!(stage.read(old, name).is_err());
        assert!(stage.restore(old).is_err());
        assert_eq!(stage.head(), tip);
    }
    drop(stage);
    assert!(LsmStage::open(root.path(), tip).is_err());
    assert_eq!(fs::read(path)?, bytes);
    Ok(())
}

#[test]
fn publication_failure_poison_and_unreferenced_data_tail() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create(root.path())?;
    let name = Path::new("file");
    let first = stage.commit(&[Edit::Put(name, b"first")])?;
    let obstacle = root.path().join("workspace/wal/0000000000000002.log");
    fs::create_dir(&obstacle)?;
    assert!(stage.commit(&[Edit::Put(name, b"orphan")]).is_err());
    fs::remove_dir(obstacle)?;
    assert!(stage.commit(&[Edit::Remove(name)]).is_err());
    assert_eq!(stage.head(), first);
    drop(stage);
    let mut stage = LsmStage::open(root.path(), first)?;
    assert_eq!(stage.read(stage.head(), name)?, Some(b"first".to_vec()));
    let second = stage.commit(&[Edit::Put(name, b"second")])?;
    drop(stage);
    let stage = LsmStage::open(root.path(), second)?;
    assert_eq!(stage.read(second, name)?, Some(b"second".to_vec()));
    Ok(())
}

#[test]
fn durable_redo_before_index_install_is_replayed() -> io::Result<()> {
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    const CHILD: &str = "PVISOR_TEST_LSM_INTERRUPTED_WRITER";
    let a = Path::new("one");
    let b = Path::new("two");
    if let Some(path) = std::env::var_os(CHILD) {
        let root = Path::new(&path);
        let first = serde_json::from_slice(&fs::read(root.join("receipt"))?)?;
        let mut stage = LsmStage::open(root, first)?;
        let value = stage.index.get(b"one", &stage.view(first)?)?;
        let changes = Changes::from([(b"one".to_vec(), None), (b"two".to_vec(), value)]);
        let record = storage::encode(first, &Commit::new(first, Kind::Edit, None)?, &changes)?;
        if stage.storage.segmented() {
            let second = storage::receipt(first, &record)?;
            let third = storage::encode(
                second,
                &Commit::new(second, Kind::Edit, None)?,
                &Changes::from([(b"two".to_vec(), None)]),
            )?;
            stage
                .storage
                .append_group(second.number(), &[&record, &third], &[])?;
        } else {
            stage.storage.append(first, &record, &[])?;
        }
        assert_eq!(stage.head(), first);
        assert_eq!(stage.read(first, b)?, None);
        std::process::exit(77);
    }
    for segmented in [false, true] {
        let root = tempfile::tempdir()?;
        let mut stage = if segmented {
            LsmStage::create_segmented(root.path())?
        } else {
            LsmStage::create(root.path())?
        };
        let first = stage.commit(&[Edit::Put(a, b"bytes")])?;
        drop(stage);
        fs::write(root.path().join("receipt"), serde_json::to_vec(&first)?)?;
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "stage::lsm::tests::durable_redo_before_index_install_is_replayed",
            ])
            .env(CHILD, root.path())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait()? {
                assert_eq!(status.code(), Some(77));
                break;
            }
            if Instant::now() > deadline {
                child.kill()?;
                child.wait()?;
                panic!("interrupted writer timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let stage = LsmStage::open(root.path(), first)?;
        let receipt = stage.revision(2)?;
        assert_eq!(receipt.number(), 2);
        assert_eq!(stage.paths(first)?, [a]);
        assert_eq!(stage.paths(receipt)?, [b]);
        assert_eq!(stage.read(receipt, b)?, Some(b"bytes".to_vec()));
        if segmented {
            assert_eq!(stage.head().number(), 3);
            assert!(stage.paths(stage.head())?.is_empty());
        } else {
            assert_eq!(stage.head(), receipt);
        }
    }
    Ok(())
}
