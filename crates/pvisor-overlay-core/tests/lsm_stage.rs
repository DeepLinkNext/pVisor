#![cfg(feature = "lsm-stage")]

use proptest::prelude::*;
use pvisor_overlay_core::{
    OverlayCore,
    stage::lsm::{Edit, LsmStage, Revision, StagePack},
};
use rstest::rstest;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, symlink},
    },
    path::{Path, PathBuf},
};

#[test]
fn guest_upper_barriers_pin_original_base_and_reuse_unchanged_bytes() -> io::Result<()> {
    use pvisor_overlay_core::stage::lsm::UpperEntry;
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create_segmented(root.path())?;
    let lower = tempfile::tempdir()?;
    let upper = tempfile::tempdir()?;
    fs::write(lower.path().join("name"), b"base")?;
    let core = OverlayCore::open_existing(
        vec![lower.path().into()],
        upper.path().into(),
        None,
        vec![],
        None,
    )?;
    let genesis = store.head();
    let initial = store.capture_tree(&core)?;
    let base = store.compact_range(genesis, initial)?;
    let name = Path::new("name");
    let dir = store.metadata(base, Path::new(""))?.unwrap();
    let file = store.metadata(base, name)?.unwrap();
    let root_entry = || UpperEntry {
        path: Path::new(""),
        metadata: Some(dir.clone()),
        opaque: false,
        data: &[],
    };
    let replacement = || UpperEntry {
        path: name,
        metadata: Some(file.clone()),
        opaque: false,
        data: b"edit",
    };
    assert!(store.publish_upper(base, base, [replacement()]).is_err());
    assert!(
        store
            .publish_upper(base, base, [root_entry(), replacement(), replacement()])
            .is_err()
    );
    assert_eq!(store.latest(), base);
    let first = store.publish_upper(base, base, [root_entry(), replacement()])?;
    let second = store.publish_upper(base, first, [root_entry(), replacement()])?;
    let moved = Path::new("moved");
    let reference = || UpperEntry {
        path: moved,
        data: &[],
        ..replacement()
    };
    let reuse = |source| [(root_entry(), None), (reference(), Some(source))];
    assert!(
        store
            .publish_upper_reusing(base, base, reuse(name))
            .is_err()
    );
    let renamed = store.publish_upper_reusing(base, second, reuse(name))?;
    assert!(
        store
            .publish_upper_reusing(base, renamed, reuse(name))
            .is_err()
    );
    assert_eq!(store.latest(), renamed);
    let mut wrong_size = reference();
    wrong_size.metadata.as_mut().unwrap().size += 1;
    assert!(
        store
            .publish_upper_reusing(
                base,
                renamed,
                [(root_entry(), None), (wrong_size, Some(moved))]
            )
            .is_err()
    );
    assert_eq!(fs::metadata(root.path().join("workspace/1.seg"))?.len(), 8);
    let third = store.publish_upper(base, second, [root_entry()])?;
    let masked = store.publish_upper(
        base,
        third,
        [
            root_entry(),
            UpperEntry {
                path: name,
                metadata: None,
                data: &[],
                opaque: false,
            },
        ],
    )?;
    drop(store);
    let store = LsmStage::open(root.path(), masked)?;
    assert_eq!(store.read(first, name)?.unwrap(), b"edit");
    assert_eq!(store.read(second, name)?.unwrap(), b"edit");
    assert_eq!(store.read(renamed, moved)?.unwrap(), b"edit");
    assert_eq!(store.read(renamed, name)?.unwrap(), b"base");
    assert_eq!(store.read(third, name)?.unwrap(), b"base");
    assert_eq!(store.read(masked, name)?, None);
    assert_eq!(store.read(base, name)?.unwrap(), b"base");
    drop(store);
    // Reused payloads must be checked again on the next exclusive open,
    // including those hidden by later whiteouts.
    fs::write(root.path().join("workspace/1.seg"), b"baseFAIL")?;
    assert!(LsmStage::open(root.path(), masked).is_err());
    Ok(())
}

#[rstest]
fn upper_patches_keep_only_selected_rows_across_depth_rollover() -> io::Result<()> {
    use pvisor_overlay_core::stage::lsm::UpperEntry;
    let root = tempfile::tempdir()?;
    let lower = tempfile::tempdir()?;
    let upper = tempfile::tempdir()?;
    fs::write(lower.path().join("gone"), b"base")?;
    let core = OverlayCore::open_existing(
        vec![lower.path().into()],
        upper.path().into(),
        None,
        vec![],
        None,
    )?;
    let mut store = LsmStage::create_segmented(root.path())?;
    let genesis = store.head();
    let tree = store.capture_tree(&core)?;
    let base = store.compact_range(genesis, tree)?;
    let dir = store.metadata(base, Path::new(""))?.unwrap();
    let file = store.metadata(base, Path::new("gone"))?.unwrap();
    let names: Vec<_> = (0..40).map(|i| PathBuf::from(format!("f{i:02}"))).collect();
    let mut previous = base;
    let mut history = Vec::new();
    for round in 0..16 {
        let mut entries = vec![(
            UpperEntry {
                path: Path::new(""),
                metadata: Some(dir.clone()),
                data: &[],
                opaque: false,
            },
            None,
        )];
        for (i, path) in names.iter().enumerate() {
            let mut meta = file.clone();
            if i == 20 {
                meta.mtime = round;
            }
            entries.push((
                UpperEntry {
                    path,
                    metadata: Some(meta),
                    data: if round == 0 { b"edit" } else { &[] },
                    opaque: false,
                },
                (round != 0).then_some(path.as_path()),
            ));
        }
        if round == 0 {
            entries.push((
                UpperEntry {
                    path: Path::new("gone"),
                    metadata: Some(file.clone()),
                    data: b"edit",
                    opaque: false,
                },
                None,
            ));
        }
        previous = store.publish_upper_reusing(base, previous, entries)?;
        history.push(previous);
    }
    drop(store);
    let store = LsmStage::open(root.path(), previous)?;
    for (round, revision) in history.into_iter().enumerate() {
        let view = StagePack::open(root.path(), revision)?;
        assert_eq!(view.delta_base(), Some(base));
        assert_eq!(view.len(), names.len() + 2);
        assert_eq!(view.metadata(&names[20])?.unwrap().mtime, round as i64);
        assert_eq!(
            view.read(Path::new("gone"))?.unwrap(),
            if round == 0 { b"edit" } else { b"base" }
        );
        assert_eq!(
            store.paths(revision)?,
            view.paths().map(Path::to_owned).collect::<Vec<_>>()
        );
        for name in &names {
            assert_eq!(view.read(name)?.unwrap(), b"edit");
        }
    }
    let mut patches = 0;
    for entry in fs::read_dir(root.path().join("workspace/packs"))? {
        let bytes = fs::read(entry?.path())?;
        if bytes.starts_with(b"PVSTDL02") {
            patches += 1;
            assert_eq!(u64::from_le_bytes(bytes[40..48].try_into().unwrap()), 2);
        }
    }
    assert_eq!(patches, 14);
    Ok(())
}

#[test]
fn segmented_groups_share_sync_but_keep_branch_history_and_pack_reads() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create_segmented(root.path())?;
    let file = Path::new("a");
    let dst = Path::new("a/b");
    let main = stage.commit(&[Edit::Put(file, b"original")])?;
    let child = stage.fork(main)?;
    let latest = stage.commit(&[Edit::Put(file, b"main")])?;
    let group = stage.commit_group_on(
        child,
        &[
            &[Edit::Put(file, b"new")],
            &[Edit::Rename(file, dst)],
            &[Edit::Remove(dst)],
            &[Edit::Put(file, b"final")],
        ],
    )?;
    assert_eq!(stage.parent(group[0])?, Some(child));
    assert_eq!(stage.parent(group[1])?, Some(group[0]));
    assert_eq!(stage.head(), latest);
    assert_eq!(stage.latest(), group[3]);
    assert!(
        stage
            .commit_group_on(child, &[&[Edit::Remove(file)]])
            .is_err()
    );
    let flat = stage.compact_range(child, group[3])?;
    let lower = tempfile::tempdir()?;
    let upper = tempfile::tempdir()?;
    fs::write(upper.path().join(".wh.a"), b"")?;
    let core = OverlayCore::open_existing(
        vec![lower.path().into()],
        upper.path().into(),
        None,
        vec![],
        None,
    )?;
    let delta = stage.capture_delta(flat, &core)?;
    let verify = |store: &LsmStage| -> io::Result<()> {
        assert_eq!(store.read(group[0], file)?.unwrap(), b"new");
        assert_eq!(store.read(group[1], dst)?.unwrap(), b"new");
        assert_eq!(store.read(group[1], file)?, None);
        assert!(store.paths(group[2])?.is_empty());
        assert_eq!(store.read(group[3], file)?.unwrap(), b"final");
        assert_eq!(store.read(latest, file)?.unwrap(), b"main");
        assert_eq!(store.read(delta, file)?, None);
        assert_eq!(
            StagePack::open(root.path(), flat)?.read(file)?.unwrap(),
            b"final"
        );
        assert!(StagePack::open(root.path(), delta)?.is_empty());
        Ok(())
    };
    verify(&stage)?;
    drop(stage);
    let mut stage = LsmStage::open(root.path(), delta)?;
    verify(&stage)?;
    let next = stage.commit(&[Edit::Remove(file)])?;
    drop(stage);
    assert_eq!(fs::read_dir(root.path().join("workspace/wal"))?.count(), 1);
    assert_eq!(LsmStage::open(root.path(), group[0])?.latest(), next);
    Ok(())
}

#[test]
fn rejected_group_writes_no_prefix_or_payload() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create_segmented(root.path())?;
    let base = stage.head();
    let a = [Edit::Put(Path::new("a"), b"one")];
    let b = [Edit::Put(Path::new("a/b"), b"two")];
    for batches in [&[&a[..], &b[..]], &[&b[..], &a[..]], &[&a[..], &[][..]]] {
        assert!(stage.commit_group_on(base, batches).is_err());
    }
    assert!(stage.commit_group_on(base, &[]).is_err());
    assert!(stage.commit_group_on(base, &[&a[..]; 257]).is_err());
    assert_eq!(stage.latest(), base);
    assert_eq!(fs::metadata(root.path().join("workspace/1.seg"))?.len(), 0);
    assert_eq!(fs::read_dir(root.path().join("workspace/wal"))?.count(), 0);
    stage.commit_group_on(base, &[&a])?;
    let legacy = tempfile::tempdir()?;
    let mut old = LsmStage::create(legacy.path())?;
    assert!(old.commit_group_on(old.head(), &[&a]).is_err());
    assert_eq!(old.latest().number(), 0);
    Ok(())
}

#[test]
fn segmented_rotation_never_splits_groups_or_needs_earlier_segments_for_pack_reads()
-> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create_segmented(root.path())?;
    let file = Path::new("file");
    let edits = [Edit::Put(file, b"v")];
    let initial = stage.head();
    let first = stage.commit(&edits)?;
    let receipts = stage.commit_group_on(first, &[&edits[..]; 256])?;
    let tip = receipts[255];
    let flat = stage.compact_range(initial, tip)?;
    drop(stage);
    let wal = root.path().join("workspace/wal");
    assert_eq!(fs::read_dir(&wal)?.count(), 3);
    assert_eq!(LsmStage::open(root.path(), flat)?.revision(257)?, tip);
    fs::remove_file(wal.join("0000000000000002.wal"))?;
    assert!(LsmStage::open(root.path(), initial).is_err());
    assert!(LsmStage::recover_tail(root.path(), initial).is_err());
    assert_eq!(
        StagePack::open(root.path(), flat)?.read(file)?.unwrap(),
        b"v"
    );
    Ok(())
}

#[rstest]
#[case::header(5)]
#[case::body(72)]
#[case::footer(usize::MAX)]
fn torn_group_requires_explicit_recovery_and_never_loses_an_acknowledged_cut(
    #[case] keep: usize,
) -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create_segmented(root.path())?;
    let file = Path::new("name");
    let first = stage.commit(&[Edit::Put(file, b"old")])?;
    let path = root.path().join("workspace/wal/0000000000000001.wal");
    let boundary = fs::metadata(&path)?.len() as usize;
    let group =
        stage.commit_group_on(first, &[&[Edit::Put(file, b"a")], &[Edit::Put(file, b"b")]])?;
    drop(stage);
    let bytes = fs::read(&path)?;
    let partial = &bytes[..boundary.saturating_add(keep).min(bytes.len() - 1)];
    fs::write(&path, partial)?;
    assert!(LsmStage::open(root.path(), first).is_err());
    assert!(LsmStage::recover_tail(root.path(), group[0]).is_err());
    assert_eq!(fs::read(&path)?, partial);
    let mut recovered = LsmStage::recover_tail(root.path(), first)?;
    assert_eq!(recovered.latest(), first);
    assert_eq!(fs::metadata(&path)?.len(), boundary as u64);
    let next = recovered.commit(&[Edit::Put(file, b"retry")])?;
    drop(recovered);
    let reopened = LsmStage::open(root.path(), next)?;
    assert_eq!(reopened.read(next, file)?.unwrap(), b"retry");
    assert_eq!(reopened.read(first, file)?.unwrap(), b"old");
    Ok(())
}

#[test]
fn segmented_corruption_is_not_a_recoverable_tail() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create_segmented(root.path())?;
    let file = Path::new("name");
    let first = stage.commit(&[Edit::Put(file, b"old")])?;
    stage.commit_group_on(first, &[&[Edit::Put(file, b"a")], &[Edit::Put(file, b"b")]])?;
    drop(stage);
    let path = root.path().join("workspace/wal/0000000000000001.wal");
    let mut bytes = fs::read(&path)?;
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, &bytes)?;
    assert!(LsmStage::recover_tail(root.path(), first).is_err());
    assert_eq!(fs::read(path)?, bytes);
    Ok(())
}

#[test]
#[cfg(target_os = "linux")]
fn managed_delta_cursor_pauses_captures_and_stops_without_moving_old_heads() -> io::Result<()> {
    use pvisor_overlay_core::stage::lsm::{AutoCompact, CompactPolicy, CompactStatus};
    let dir = tempfile::tempdir()?;
    let mut store = LsmStage::create(dir.path())?;
    let genesis = store.head();
    let initial = store.commit(&[Edit::Put(Path::new("file"), b"original")])?;
    let base = store.compact_range(genesis, initial)?;
    let owner = AutoCompact::start(store, base, CompactPolicy::default())?;
    owner.pause()?;
    let lower = tempfile::tempdir()?;
    let upper = tempfile::tempdir()?;
    let core = OverlayCore::open_existing(
        vec![lower.path().into()],
        upper.path().into(),
        None,
        vec![],
        None,
    )?;
    let mut tip = base;
    for i in 0..16 {
        fs::write(upper.path().join("file"), [i])?;
        tip = owner.capture_delta(tip, &core)?;
    }
    assert!(owner.capture_delta(base, &core).is_err());
    assert_eq!(owner.snapshot()?, (tip, tip, CompactStatus::Paused));
    owner.resume()?;
    owner.touch()?;
    assert_eq!(owner.snapshot()?, (tip, tip, CompactStatus::Waiting));
    let (store, current) = owner.stop()?;
    assert_eq!(current, tip);
    assert_eq!(store.head(), initial);
    assert_eq!(store.branch_head(base)?, base);
    assert_eq!(store.latest(), tip);
    assert_eq!(store.read(tip, Path::new("file"))?.unwrap(), [15]);
    assert_eq!(store.read(base, Path::new("file"))?.unwrap(), b"original");
    Ok(())
}

#[test]
fn delta_packs_pin_the_base_and_compose_subtree_masks() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let lower = dir.path().join("lower");
    let initial = dir.path().join("initial");
    fs::create_dir(&initial)?;
    for name in ["gone", "gone2", "opaque", "merged", "replace"] {
        fs::create_dir_all(lower.join(name))?;
        fs::write(lower.join(name).join("old"), b"old")?;
    }
    fs::write(lower.join("keep"), b"pinned")?;
    let core = OverlayCore::open_existing(vec![lower.clone()], initial, None, vec![], None)?;
    let mut stage = LsmStage::create(dir.path())?;
    let genesis = stage.head();
    let captured = stage.capture_tree(&core)?;
    let base = stage.compact_range(genesis, captured)?;
    let seg = dir.path().join("workspace/1.seg");
    let before = fs::metadata(&seg)?.len();
    let upper = dir.path().join("first");
    fs::create_dir_all(upper.join("opaque"))?;
    fs::create_dir(upper.join("merged"))?;
    fs::write(upper.join(".wh.gone"), b"")?;
    fs::write(upper.join("opaque/.wh..wh..opq"), b"")?;
    fs::write(upper.join("opaque/new"), b"one")?;
    fs::write(upper.join("merged/new"), b"two")?;
    fs::write(upper.join("replace"), b"file")?;
    let first = OverlayCore::open_existing(vec![lower.clone()], upper, None, vec![], None)?;
    assert!(stage.capture_delta(captured, &first).is_err());
    let left = stage.capture_delta(base, &first)?;
    assert_eq!(fs::metadata(&seg)?.len(), before + 10);
    assert_eq!(stage.read(left, Path::new("gone/old"))?, None);
    assert_eq!(stage.read(left, Path::new("opaque/old"))?, None);
    assert_eq!(stage.read(left, Path::new("replace/old"))?, None);
    assert_eq!(stage.read(left, Path::new("replace"))?.unwrap(), b"file");
    let sibling = stage.commit_on(base, &[Edit::Put(Path::new("keep"), b"later")])?;
    let upper = dir.path().join("second");
    fs::create_dir_all(upper.join("gone"))?;
    fs::write(upper.join("gone/new"), b"three")?;
    fs::write(upper.join(".wh.opaque"), b"")?;
    let second = OverlayCore::open_existing(vec![lower], upper, None, vec![], None)?;
    let tip = stage.capture_delta(left, &second)?;
    let length = fs::metadata(&seg)?.len();
    assert!(stage.compact_delta(sibling, tip).is_err());
    let merged = stage.compact_delta(base, tip)?;
    assert_eq!(stage.baseline_range(merged)?, Some((base, tip)));
    assert_eq!(fs::metadata(&seg)?.len(), length);
    assert_eq!(stage.head(), captured);
    let branch = stage.fork(merged)?;
    let edited = stage.commit_on(
        branch,
        &[
            Edit::Remove(Path::new("keep")),
            Edit::Put(Path::new("gone/old"), b"back"),
        ],
    )?;
    let full = stage.compact_range(base, merged)?;
    stage.compact()?;
    drop(stage);
    let stage = LsmStage::open(dir.path(), full)?;
    assert!(stage.diff(tip, merged)?.is_empty());
    assert!(stage.diff(full, merged)?.is_empty());
    assert_eq!(stage.read(edited, Path::new("keep"))?, None);
    assert_eq!(stage.read(edited, Path::new("gone/old"))?.unwrap(), b"back");
    for rev in [tip, merged, full] {
        let pack = StagePack::open(dir.path(), rev)?;
        let paths = [
            "",
            "gone",
            "gone/new",
            "gone2",
            "gone2/old",
            "keep",
            "merged",
            "merged/new",
            "merged/old",
            "replace",
        ]
        .map(Path::new);
        assert_eq!(stage.paths(rev)?, paths);
        assert_eq!(pack.paths().collect::<Vec<_>>(), paths);
        assert_eq!(pack.len(), paths.len());
        assert_eq!(pack.read(Path::new("keep"))?.unwrap(), b"pinned");
        assert_eq!(pack.read(Path::new("gone/new"))?.unwrap(), b"three");
        assert_eq!(pack.read(Path::new("gone/old"))?, None);
        assert_eq!(pack.metadata(Path::new("opaque"))?, None);
        assert_eq!(pack.read(Path::new("opaque/new"))?, None);
    }
    drop(stage);
    let log = |rev: Revision| {
        dir.path()
            .join(format!("workspace/wal/{:016x}.log", rev.number()))
    };
    fs::remove_file(log(left))?;
    assert!(StagePack::open(dir.path(), tip).is_err());
    assert_eq!(
        StagePack::open(dir.path(), merged)?.delta_base(),
        Some(base)
    );
    fs::remove_file(log(base))?;
    assert!(StagePack::open(dir.path(), merged).is_err());
    assert_eq!(StagePack::open(dir.path(), full)?.delta_base(), None);
    Ok(())
}

#[test]
fn delta_root_opacity_and_conflicting_markers_fail_closed() -> io::Result<()> {
    let store = tempfile::tempdir()?;
    let lower = tempfile::tempdir()?;
    let upper = tempfile::tempdir()?;
    fs::write(lower.path().join("old"), b"old")?;
    let core = OverlayCore::open_existing(
        vec![lower.path().into()],
        upper.path().into(),
        None,
        vec![],
        None,
    )?;
    let mut stage = LsmStage::create(store.path())?;
    let initial = stage.head();
    let captured = stage.capture_tree(&core)?;
    let base = stage.compact_range(initial, captured)?;
    fs::write(upper.path().join(".wh..wh..opq"), b"")?;
    fs::write(upper.path().join("new"), b"new")?;
    fs::write(upper.path().join(".wh.new"), b"")?;
    assert!(stage.capture_delta(base, &core).is_err());
    assert_eq!(stage.latest(), base);
    fs::remove_file(upper.path().join(".wh.new"))?;
    let rev = stage.capture_delta(base, &core)?;
    let pack = StagePack::open(store.path(), rev)?;
    assert_eq!(
        pack.paths().collect::<Vec<_>>(),
        [Path::new(""), Path::new("new")]
    );
    assert_eq!(
        pack.metadata(Path::new(""))?,
        stage.metadata(base, Path::new(""))?
    );
    assert_eq!(pack.read(Path::new("old"))?, None);
    assert_eq!(pack.read(Path::new("new"))?.unwrap(), b"new");
    drop(pack);
    drop(stage);
    let files = fs::read_dir(store.path().join("workspace/packs"))?;
    for file in files {
        let path = file?.path();
        if fs::read(&path)?.starts_with(b"PVSTDL01") {
            fs::remove_file(path)?;
        }
    }
    assert!(StagePack::open(store.path(), rev).is_err());
    assert!(LsmStage::open(store.path(), rev).is_err());
    assert!(StagePack::open(store.path(), base).is_ok());
    Ok(())
}

#[test]
fn delta_size_depends_on_upper_not_inherited_names() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut stage = LsmStage::create(dir.path())?;
    let empty = stage.head();
    let names: Vec<_> = (0..1000)
        .map(|n| PathBuf::from(format!("tree/{n}")))
        .collect();
    let edits: Vec<_> = names.iter().map(|name| Edit::Put(name, b"x")).collect();
    let tip = stage.commit(&edits)?;
    let base = stage.compact_range(empty, tip)?;
    let lower = tempfile::tempdir()?;
    let upper = tempfile::tempdir()?;
    fs::write(upper.path().join(".wh.tree"), b"")?;
    let core = OverlayCore::open_existing(
        vec![lower.path().into()],
        upper.path().into(),
        None,
        vec![],
        None,
    )?;
    let delta = stage.capture_delta(base, &core)?;
    assert!(stage.paths(delta)?.is_empty());
    assert!(StagePack::open(dir.path(), delta)?.is_empty());
    let mut sizes = fs::read_dir(dir.path().join("workspace/packs"))?
        .map(|entry| Ok(entry?.metadata()?.len()))
        .collect::<io::Result<Vec<_>>>()?;
    sizes.sort_unstable();
    assert_eq!(sizes.len(), 2);
    assert_eq!(sizes[0], 96 + 2 + 4);
    assert!(sizes[1] > 56000);
    Ok(())
}

#[test]
fn capture_tree_rejects_its_own_backing_before_publication() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let lower = root.path().join("lower");
    let upper = root.path().join("upper");
    fs::create_dir(&lower)?;
    fs::create_dir(&upper)?;
    let mut store = LsmStage::create(&lower)?;
    let core = OverlayCore::open_existing(vec![lower], upper, None, vec![], None)?;
    assert!(store.capture_tree(&core).is_err());
    assert_eq!(store.latest().number(), 0);
    Ok(())
}

#[test]
fn sparse_capture_and_export_keep_logical_offsets() -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir()?;
    let lower = dir.path().join("lower");
    let upper = dir.path().join("upper");
    fs::create_dir(&lower)?;
    fs::create_dir(&upper)?;
    let file = fs::File::create(lower.join("data"))?;
    file.set_len(1 << 20)?;
    file.write_all_at(b"middle", 32768)?;
    file.sync_all()?;
    let mut expected = vec![0; 1 << 20];
    expected[32768..32774].copy_from_slice(b"middle");
    let core = OverlayCore::open_existing(vec![lower], upper, None, vec![], None)?;
    let mut stage = LsmStage::create(dir.path())?;
    let base = stage.head();
    let tip = stage.capture_tree(&core)?;
    let compacted = stage.compact_range(base, tip)?;
    let pack = StagePack::open(dir.path(), compacted)?;
    let path = Path::new("data");
    let meta = pack.metadata(path)?.unwrap();
    assert_eq!(meta.size, 1 << 20);
    if let Some(runs) = meta.data_runs {
        assert_eq!(
            fs::metadata(dir.path().join("workspace/1.seg"))?.len(),
            runs.iter().map(|r| r.1).sum::<u64>()
        );
    }
    assert_eq!(pack.read(path)?.unwrap(), expected);
    let dest = tempfile::tempdir()?;
    let exported = stage.export(compacted, dest.path())?;
    let view = exported.checkout(exported.head(), dest.path())?;
    assert_eq!(fs::read(view.path().join(path))?, expected);
    Ok(())
}

#[test]
fn native_tree_metadata_survives_fork_compaction_restore_and_reopen() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let lower = dir.path().join("lower");
    let upper = dir.path().join("upper");
    fs::create_dir_all(lower.join("dir/empty"))?;
    fs::create_dir(&upper)?;
    let file = Path::new("dir/file");
    let alias = Path::new("alias");
    let link = Path::new("link");
    fs::write(lower.join(file), b"contents")?;
    fs::hard_link(lower.join(file), lower.join(alias))?;
    symlink("dir/file", lower.join(link))?;
    let native = fs::metadata(lower.join(file))?;
    let core = OverlayCore::open_existing(vec![lower.clone()], upper.clone(), None, vec![], None)?;
    let mut stage = LsmStage::create(dir.path())?;
    let genesis = stage.head();
    let captured = stage.capture_tree(&core)?;
    assert_eq!(fs::metadata(dir.path().join("workspace/1.seg"))?.len(), 8);
    let flat = stage.compact_range(genesis, captured)?;
    let child = stage.fork(flat)?;
    assert_eq!(
        stage
            .commit_on(child, &[Edit::Remove(Path::new("dir"))])
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ENOTEMPTY)
    );
    let changed = stage.commit_on(child, &[Edit::Put(alias, b"new"), Edit::Remove(link)])?;
    assert_eq!(stage.read(changed, file)?, Some(b"contents".to_vec()));
    assert_eq!(stage.read(changed, alias)?, Some(b"new".to_vec()));
    assert_eq!(stage.read(changed, link)?, None);
    assert!(
        stage
            .commit_on(changed, &[Edit::Put(Path::new("dir"), b"bad")])
            .is_err()
    );
    assert!(
        stage
            .commit_on(changed, &[Edit::Put(Path::new("dir/file/child"), b"bad")])
            .is_err()
    );
    let view = stage.checkout(changed, dir.path())?;
    assert!(view.path().join("dir/empty").is_dir());
    assert_ne!(
        fs::metadata(view.path().join(alias))?.ino(),
        fs::metadata(view.path().join(file))?.ino()
    );
    fs::remove_file(lower.join(link))?;
    let after = stage.capture_tree(&core)?;
    let view = stage.checkout(after, dir.path())?;
    assert_eq!(
        fs::metadata(view.path().join(alias))?.ino(),
        fs::metadata(view.path().join(file))?.ino()
    );
    let restored = stage.restore(flat)?;
    stage.compact()?;
    drop(stage);
    fs::write(lower.join(file), b"future")?;
    let stage = LsmStage::open(dir.path(), restored)?;
    assert!(stage.diff(restored, flat)?.is_empty());
    let pack = StagePack::open(dir.path(), flat)?;
    assert!(pack.metadata(Path::new(""))?.unwrap().is_dir());
    assert!(pack.metadata(Path::new("dir/empty"))?.unwrap().is_dir());
    let meta = pack.metadata(file)?.unwrap();
    assert_eq!(
        (meta.uid, meta.gid, meta.mode),
        (native.uid(), native.gid(), native.mode())
    );
    assert_eq!(
        (meta.mtime, meta.nanos),
        (native.mtime(), native.mtime_nsec() as u32)
    );
    assert!(meta.link_group.is_some());
    assert_eq!(pack.metadata(alias)?, Some(meta));
    assert_eq!(
        pack.metadata(link)?.unwrap().target,
        Some(b"dir/file".to_vec())
    );
    assert_eq!(
        pack.read(link).unwrap_err().raw_os_error(),
        Some(libc::ELOOP)
    );
    assert_eq!(
        pack.read(Path::new("dir")).unwrap_err().raw_os_error(),
        Some(libc::EISDIR)
    );
    assert_eq!(pack.read(file)?, Some(b"contents".to_vec()));
    assert_eq!(stage.metadata(restored, link)?, pack.metadata(link)?);
    Ok(())
}

#[test]
fn native_capture_never_follows_links_or_admits_sockets() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let lower = root.path().join("lower");
    let upper = root.path().join("upper");
    fs::create_dir(&lower)?;
    fs::create_dir(&upper)?;
    fs::write(root.path().join("outside"), b"secret")?;
    symlink("../outside", lower.join("link"))?;
    let core = OverlayCore::open_existing(vec![lower.clone()], upper, None, vec![], None)?;
    let mut store = LsmStage::create(root.path())?;
    let rev = store.capture_tree(&core)?;
    assert_eq!(
        store.metadata(rev, Path::new("link"))?.unwrap().target,
        Some(b"../outside".to_vec())
    );
    assert!(store.checkout(rev, root.path()).is_err());
    let _listener = std::os::unix::net::UnixListener::bind(lower.join("socket"))?;
    assert!(store.capture_tree(&core).is_err());
    assert_eq!(store.latest(), rev);
    assert_eq!(fs::metadata(root.path().join("workspace/1.seg"))?.len(), 0);
    Ok(())
}

#[test]
fn pack_is_shared_read_only_and_reopens_without_the_history_prefix() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let base = store.head();
    let a = Path::new("dir/a");
    let b = Path::new("dir/b");
    let raw = Path::new(OsStr::from_bytes(b"raw-\xff"));
    let tip = store.commit(&[
        Edit::Put(raw, b"raw"),
        Edit::Put(a, b"old"),
        Edit::Put(b, b""),
    ])?;
    let flat = store.compact_range(base, tip)?;
    let pack = StagePack::open(root.path(), flat)?;
    assert_eq!(pack.paths().collect::<Vec<_>>(), [a, b, raw]);
    assert_eq!(pack.read(b)?, Some(vec![]));
    assert_eq!(pack.read(raw)?, Some(b"raw".to_vec()));
    assert_eq!(pack.read(Path::new("missing"))?, None);
    assert!(pack.read(Path::new("../outside")).is_err());
    assert!(StagePack::open(root.path(), tip).is_err());
    let same = store.compact_range(base, flat)?;
    assert_eq!(
        fs::read_dir(root.path().join("workspace/packs"))?.count(),
        1
    );
    let child = store.fork(flat)?;
    assert!(
        store
            .commit_on(child, &[Edit::Put(Path::new("dir"), b"bad")])
            .is_err()
    );
    let changed = store.commit_on(child, &[Edit::Remove(b), Edit::Rename(a, Path::new("new"))])?;
    let later = store.commit_on(flat, &[Edit::Put(a, b"later")])?;
    store.compact()?;
    drop(store);
    let store = LsmStage::open(root.path(), later)?;
    assert_eq!(store.paths(changed)?, [Path::new("new"), raw]);
    assert_eq!(
        store.read(changed, Path::new("new"))?,
        Some(b"old".to_vec())
    );
    assert_eq!(store.read(later, a)?, Some(b"later".to_vec()));
    assert_eq!(store.read(same, a)?, Some(b"old".to_vec()));
    drop(store);
    assert_eq!(pack.read(a)?, Some(b"old".to_vec()));
    fs::remove_file(root.path().join("workspace/wal/0000000000000001.log"))?;
    assert!(LsmStage::open(root.path(), later).is_err());
    let direct = StagePack::open(root.path(), flat)?;
    assert_eq!(direct.read(a)?, Some(b"old".to_vec()));
    fs::write(root.path().join("workspace/1.seg"), b"badbad")?;
    assert!(direct.read(a).is_err());
    Ok(())
}

#[test]
fn compacted_metadata_can_exceed_the_redo_limit() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let base = store.head();
    let prefix = format!("{}/", "x".repeat(250)).repeat(16);
    for group in 0..2 {
        let names: Vec<_> = (0..4200)
            .map(|i| PathBuf::from(format!("{prefix}{group}-{i}")))
            .collect();
        let edits: Vec<_> = names.iter().map(|p| Edit::Put(p, b"")).collect();
        store.commit(&edits)?;
    }
    let flat = store.compact_range(base, store.head())?;
    let workspace = root.path().join("workspace");
    let path = fs::read_dir(workspace.join("packs"))?
        .next()
        .unwrap()?
        .path();
    assert!(fs::metadata(path)?.len() > 32 << 20);
    assert_eq!(
        fs::metadata(workspace.join("wal/0000000000000003.log"))?.len(),
        170
    );
    drop(store);
    let pack = StagePack::open(root.path(), flat)?;
    assert_eq!(pack.len(), 8400);
    assert_eq!(
        pack.read(Path::new(&format!("{prefix}1-4199")))?,
        Some(vec![])
    );
    Ok(())
}

#[test]
fn compact_range_preserves_pins_and_rewrites_only_the_selected_lineage() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = LsmStage::create(root.path())?;
    let a = Path::new("a");
    let b = Path::new("b");
    let c = Path::new("c");
    let base = store.commit(&[Edit::Put(a, b"old"), Edit::Put(b, b"")])?;
    let middle = store.commit(&[Edit::Put(a, b"middle")])?;
    let sibling = store.fork(middle)?;
    let tip = store.commit(&[Edit::Rename(a, c), Edit::Put(c, b"new")])?;
    let later = store.commit(&[Edit::Put(a, b"later")])?;
    let data = root.path().join("workspace/1.seg");
    let before = fs::read(&data)?;
    assert!(store.compact_range(sibling, tip).is_err());
    assert!(store.compact_range(tip, base).is_err());
    assert!(store.compact_range(base, base).is_err());
    let foreign_root = tempfile::tempdir()?;
    let foreign = LsmStage::create(foreign_root.path())?.head();
    assert!(store.compact_range(foreign, tip).is_err());
    assert_eq!(store.latest(), later);
    let flat = store.compact_range(base, tip)?;
    assert_eq!(store.parent(flat)?, Some(base));
    assert_eq!(store.source(flat)?, Some(tip));
    assert_eq!(store.baseline_range(flat)?, Some((base, tip)));
    assert_eq!(store.baseline_range(sibling)?, None);
    assert_eq!(fs::read(&data)?, before);
    let next = store.commit_on(flat, &[Edit::Remove(c), Edit::Remove(b)])?;
    let empty = store.compact_range(flat, next)?;
    assert!(StagePack::open(root.path(), empty)?.is_empty());
    store.compact()?;
    drop(store);
    let store = LsmStage::open(root.path(), empty)?;
    assert_eq!(store.head(), later);
    assert_eq!(store.branch_head(flat)?, next);
    assert_eq!(store.baseline_range(flat)?, Some((base, tip)));
    assert!(store.diff(tip, flat)?.is_empty());
    assert_eq!(store.read(flat, a)?, None);
    assert_eq!(store.read(flat, b)?, Some(vec![]));
    assert_eq!(store.read(flat, c)?, Some(b"new".to_vec()));
    assert!(store.paths(empty)?.is_empty());
    assert_eq!(store.read(sibling, a)?, Some(b"middle".to_vec()));
    assert_eq!(store.read(later, a)?, Some(b"later".to_vec()));
    Ok(())
}

#[test]
fn reference_forks_share_bytes_but_not_heads_or_whiteouts() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create(root.path())?;
    let a = Path::new("src/a");
    let b = Path::new("src/b");
    let c = Path::new("src/c");
    let segment = root.path().join("workspace/1.seg");
    let base = stage.commit(&[Edit::Put(a, &[7; 8192]), Edit::Put(b, b"")])?;
    let main = stage.commit(&[Edit::Put(a, b"main")])?;
    let size = fs::metadata(&segment)?.len();
    let left = stage.fork(base)?;
    let right = stage.fork(base)?;
    assert_eq!(stage.head(), main);
    assert_eq!(stage.latest(), right);
    assert_eq!(stage.source(left)?, Some(base));
    assert_eq!(stage.parent(right)?, Some(base));
    assert_eq!(stage.read(left, a)?, Some(vec![7; 8192]));
    assert_eq!(stage.read(left, b)?, Some(Vec::new()));
    let moved = stage.commit_on(left, &[Edit::Rename(a, c), Edit::Remove(b)])?;
    let nested = stage.fork(moved)?;
    assert_eq!(fs::metadata(&segment)?.len(), size);
    assert!(stage.commit_on(left, &[Edit::Put(a, b"stale")]).is_err());
    assert!(
        stage
            .commit_on(right, &[Edit::Put(Path::new("src"), b"collision")])
            .is_err()
    );
    assert!(
        stage
            .commit_on(right, &[Edit::Put(Path::new("src/a/sub"), b"x")])
            .is_err()
    );
    assert_eq!(stage.latest(), nested);
    stage.compact()?;
    let changed = stage.commit_on(moved, &[Edit::Put(c, b"changed")])?;
    let tip = stage.commit(&[Edit::Remove(a), Edit::Put(b, b"main-only")])?;
    let nested_tip = stage.commit_on(nested, &[Edit::Put(b, b"new")])?;
    stage.compact()?;
    let verify = |s: &LsmStage| -> io::Result<()> {
        assert_eq!(s.head(), tip);
        assert_eq!(s.latest(), nested_tip);
        assert_eq!(s.revision(nested_tip.number())?, nested_tip);
        assert_eq!(s.branch_head(left)?, changed);
        assert_eq!(s.branch_head(right)?, right);
        assert_eq!(s.branch_head(nested)?, nested_tip);
        assert_eq!(s.parent(nested)?, Some(moved));
        assert_eq!(s.parent(tip)?, Some(main));
        assert_eq!(s.paths(nested)?, [c]);
        assert_eq!(s.paths(nested_tip)?, [b, c]);
        assert_eq!(s.read(nested_tip, a)?, None);
        assert_eq!(s.read(nested_tip, b)?, Some(b"new".to_vec()));
        assert_eq!(s.read(nested_tip, c)?, Some(vec![7; 8192]));
        assert_eq!(s.read(changed, c)?, Some(b"changed".to_vec()));
        assert_eq!(s.read(right, a)?, Some(vec![7; 8192]));
        assert!(s.diff(right, base)?.is_empty());
        assert_eq!(s.diff(right, moved)?, [a, b, c]);
        assert_eq!(s.at_time(nested_tip, u64::MAX)?, nested_tip);
        assert_eq!(s.at_time(tip, u64::MAX)?, tip);
        assert!(s.at_time(tip, 0).is_err());
        Ok(())
    };
    verify(&stage)?;
    let stamp = stage.committed_at(nested_tip)?;
    drop(stage);
    let stage = LsmStage::open(root.path(), nested_tip)?;
    assert_eq!(stage.committed_at(nested_tip)?, stamp);
    verify(&stage)
}

#[test]
fn historical_rename_restore_and_export_survive_compaction_and_reopen() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let child = tempfile::tempdir()?;
    let mut stage = LsmStage::create(root.path())?;
    let a = Path::new("src/a");
    let b = Path::new("src/b");
    let empty = stage.head();
    let first = stage.commit(&[Edit::Put(a, b"old"), Edit::Put(b, b"")])?;
    stage.compact()?;
    let moved = stage.commit(&[Edit::Put(a, b"new"), Edit::Rename(a, b)])?;
    stage.compact()?;
    let deleted = stage.commit(&[Edit::Remove(b)])?;
    stage.compact()?;
    let restored = stage.restore(first)?;
    stage.compact()?;
    let verify = |s: &LsmStage| -> io::Result<()> {
        assert_eq!(
            s.history().collect::<Vec<_>>(),
            [empty, first, moved, deleted, restored]
        );
        assert_eq!(s.read(first, a)?, Some(b"old".to_vec()));
        assert_eq!(s.read(first, b)?, Some(vec![]));
        assert_eq!(s.paths(moved)?, [b]);
        assert_eq!(s.read(moved, a)?, None);
        assert_eq!(s.read(moved, b)?, Some(b"new".to_vec()));
        assert_eq!(s.read(deleted, b)?, None);
        assert_eq!(s.diff(first, moved)?, [a, b]);
        assert_eq!(s.source(restored)?, Some(first));
        assert_eq!(s.source(moved)?, None);
        assert!(s.diff(empty, deleted)?.is_empty());
        assert!(s.diff(first, restored)?.is_empty());
        Ok(())
    };
    verify(&stage)?;
    let receipt = serde_json::to_vec(&restored)?;
    drop(stage);
    let mut stage = LsmStage::open(root.path(), serde_json::from_slice(&receipt)?)?;
    verify(&stage)?;
    let mut branch = stage.export(moved, child.path())?;
    let imported = branch.head();
    assert!(branch.read(first, a).is_err());
    assert_eq!(branch.read(branch.head(), b)?, Some(b"new".to_vec()));
    let branch_tip = branch.commit(&[Edit::Put(b, b"branch")])?;
    let parent_tip = stage.commit(&[Edit::Put(b, b"parent")])?;
    assert_eq!(stage.read(parent_tip, b)?, Some(b"parent".to_vec()));
    drop(stage);
    drop(branch);
    root.close()?;
    let branch = LsmStage::open(child.path(), branch_tip)?;
    assert_eq!(branch.source(imported)?, Some(moved));
    assert_eq!(branch.read(branch_tip, b)?, Some(b"branch".to_vec()));
    Ok(())
}

#[test]
fn capture_checked_overlay_paths_and_reuse_a_historical_lower() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let lower = root.path().join("lower");
    let upper = root.path().join("upper");
    fs::create_dir_all(lower.join("src"))?;
    fs::create_dir(&upper)?;
    fs::write(lower.join("src/x"), b"original")?;
    let core = OverlayCore::open_existing(vec![lower.clone()], upper.clone(), None, vec![], None)?;
    let mut stage = LsmStage::create(root.path())?;
    let tracked = [PathBuf::from("src/x"), PathBuf::from("output")];
    let before = stage.capture(&core, &tracked)?;
    fs::write(upper.join("output"), b"build")?;
    fs::create_dir(upper.join("src"))?;
    fs::write(upper.join("src/x"), b"edited")?;
    let after = stage.capture(&core, &tracked)?;
    assert_eq!(stage.read(after, &tracked[0])?, Some(b"edited".to_vec()));
    assert_eq!(stage.read(after, &tracked[1])?, Some(b"build".to_vec()));
    let view = stage.checkout(before, root.path())?;
    let next = root.path().join("next");
    fs::create_dir(&next)?;
    let historical =
        OverlayCore::open_existing(vec![view.path().to_owned()], next, None, vec![], None)?;
    assert!(historical.resolve_checked(&tracked[1])?.is_none());
    assert_eq!(
        fs::read(historical.prepare_file_read(&tracked[0])?.resolved.path)?,
        b"original"
    );
    assert_eq!(fs::read(lower.join("src/x"))?, b"original");
    Ok(())
}

#[test]
fn unchanged_proposals_share_data_and_lower_only_files_are_rejected() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let upper = dir.path().join("upper");
    let lower = dir.path().join("lower");
    fs::create_dir(&upper)?;
    fs::create_dir(&lower)?;
    fs::write(upper.join("file"), b"staged")?;
    fs::write(lower.join("other"), b"host")?;
    let core = OverlayCore::open_existing(vec![lower], upper, None, vec![], None)?;
    let mut stage = LsmStage::create(dir.path())?;
    let paths = [PathBuf::from("file")];
    let first = stage.capture_upper(&core, &paths)?;
    let second = stage.capture_upper(&core, &paths)?;
    assert_ne!(first, second);
    assert!(stage.diff(first, second)?.is_empty());
    assert_eq!(fs::metadata(dir.path().join("workspace/1.seg"))?.len(), 6);
    assert!(
        stage
            .capture_upper(&core, &[PathBuf::from("other")])
            .is_err()
    );
    assert_eq!(stage.head(), second);
    let empty = stage.capture_upper(&core, &[])?;
    assert!(stage.paths(empty)?.is_empty());
    assert_eq!(stage.read(first, &paths[0])?, Some(b"staged".to_vec()));
    Ok(())
}

#[rstest]
#[case::absolute("/outside")]
#[case::traversal("src/../outside")]
#[case::dot("src/./x")]
#[case::empty_component("src//x")]
#[case::control("src/.wh.hidden")]
#[case::nul("src/\0")]
#[case::empty("")]
fn invalid_batch_is_not_partially_visible(#[case] bad: &str) -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let mut stage = LsmStage::create(root.path())?;
    let before = stage.head();
    let valid = Edit::Put(Path::new("ok"), b"data");
    assert!(
        stage
            .commit(&[valid, Edit::Put(Path::new(bad), b"bad")])
            .is_err()
    );
    assert!(
        stage
            .commit(&[valid, Edit::Put(Path::new("ok/sub"), b"bad")])
            .is_err()
    );
    assert_eq!(stage.head(), before);
    assert_eq!(stage.commit(&[valid])?.number(), 1);
    Ok(())
}

#[test]
fn exclusive_writer_rejects_rollback_and_foreign_receipts() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut stage = LsmStage::create(root.path())?;
    let genesis = stage.head();
    assert!(LsmStage::create(root.path()).is_err());
    assert!(
        matches!(LsmStage::open(root.path(), genesis), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
    );
    let path = Path::new(OsStr::from_bytes(b"raw-\xff"));
    let receipt = stage.commit(&[Edit::Put(path, b"bytes")])?;
    drop(stage);
    let stage = LsmStage::open(root.path(), genesis)?;
    assert_eq!(stage.head(), receipt);
    assert_eq!(stage.paths(receipt)?, [path]);
    drop(stage);
    let foreign = LsmStage::create(other.path())?.head();
    assert!(LsmStage::open(root.path(), foreign).is_err());
    fs::remove_file(root.path().join("workspace/wal/0000000000000001.log"))?;
    assert!(LsmStage::open(root.path(), receipt).is_err());
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]
    #[test]
    fn segmented_group_preserves_every_intermediate_view(
        ops in prop::collection::vec((0usize..5, prop::option::of(any::<u8>())), 1..32)
    ) {
        let root = tempfile::tempdir().unwrap();
        let mut store = LsmStage::create_segmented(root.path()).unwrap();
        let names = ["a","b","c","d","e"].map(Path::new);
        let mut model = BTreeMap::new();
        let mut expected = Vec::new();
        let edits:Vec<_> = ops.iter().map(|(i,value)| {
            let name = names[*i];
            let edit = if let Some(byte) = value {
                model.insert(name,vec![*byte]);
                Edit::Put(name,std::slice::from_ref(byte))
            } else {
                model.remove(name);
                Edit::Remove(name)
            };
            expected.push(model.clone());
            [edit]
        }).collect();
        let batches:Vec<_> = edits.iter().map(|edit| edit.as_slice()).collect();
        let receipts = store.commit_group_on(store.head(),&batches).unwrap();
        prop_assert_eq!(receipts.len(),ops.len());
        let tip = store.head();
        drop(store);
        let store = LsmStage::open(root.path(),tip).unwrap();
        for (revision,state) in receipts.into_iter().zip(expected) {
            for name in names {
                let value = store.read(revision,name).unwrap();
                prop_assert_eq!(value.as_ref(),state.get(name));
            }
        }
    }

    #[test]
    fn all_revisions_match_a_copy_per_commit(
        ops in prop::collection::vec((0u8..5, prop::option::of(prop::collection::vec(any::<u8>(), 0..40))), 1..14)
    ) {
        let root = tempfile::tempdir().unwrap();
        let mut stage = LsmStage::create(root.path()).unwrap();
        let mut model = BTreeMap::new();
        let mut history: Vec<(Revision, _)> = vec![(stage.head(), model.clone())];
        for (id, value) in ops {
            let name = PathBuf::from(format!("d/{id}"));
            let rev = if let Some(data) = value {
                let rev = stage.commit(&[Edit::Put(&name, &data)]).unwrap();
                model.insert(name, data);
                rev
            } else {
                model.remove(&name);
                stage.commit(&[Edit::Remove(&name)]).unwrap()
            };
            history.push((rev, model.clone()));
        }
        stage.compact().unwrap();
        let tip = stage.head();
        for reopen in [false, true] {
            if reopen {
                drop(stage);
                stage = LsmStage::open(root.path(), tip).unwrap();
            }
            for (revision, expected) in &history {
                prop_assert_eq!(stage.paths(*revision).unwrap(), expected.keys().cloned().collect::<Vec<_>>());
                for (name, data) in expected {
                    let actual = stage.read(*revision, name).unwrap();
                    prop_assert_eq!(actual.as_ref(), Some(data));
                }
            }
        }
    }
}
