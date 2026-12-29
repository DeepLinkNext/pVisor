//! Times the storage work of a stopped stage. No VM, FUSE or CLI startup.
use pvisor_overlay_core::{LayerMutability, OverlayCore, OverlayLayout, apply::*, stage};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path, time::Instant};

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn metadata_bytes(dir: &Path) -> std::io::Result<u64> {
    let mut bytes = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        bytes += if meta.is_dir() {
            metadata_bytes(&entry.path())?
        } else {
            meta.len()
        };
    }
    Ok(bytes)
}

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let count: usize = args[1].parse()?;
    let size: usize = args[2].parse()?;
    assert!(count > 1 && size > 0);
    let tmp = tempfile::tempdir()?;
    let target = tmp.path().join("host");
    let stage_dir = tmp.path().join("stage");
    let upper = stage_dir.join("upper");
    let journal = stage_dir.join("preimages");
    fs::create_dir(&target)?;
    fs::create_dir(&stage_dir)?;
    let mode = args.get(3).map(String::as_str).unwrap_or("live");
    let data = vec![42; size];
    let snapshot = tmp.path().join("baseline");
    anyhow::ensure!(
        matches!(mode, "live" | "snapshot" | "indexed"),
        "unknown workspace mode"
    );
    let frozen = mode != "live";
    let lower = if frozen { &snapshot } else { &target };
    let population = args
        .get(4)
        .map(|s| s.parse::<usize>())
        .transpose()?
        .unwrap_or(count);
    anyhow::ensure!(population >= count, "population smaller than change count");
    let mut index = None;
    let mut build = 0;
    let mut shared = 0;
    if frozen {
        fs::create_dir(&snapshot)?;
        let original = vec![21; size];
        let hash = digest(&original);
        let files = (0..population).map(|i| i.to_string()).collect::<Vec<_>>();
        for name in &files {
            fs::write(snapshot.join(name), &original)?;
            fs::copy(snapshot.join(name), target.join(name))?;
        }
        if mode == "indexed" {
            let begin = Instant::now();
            let bytes = pvisor_overlay_core::encode_workspace_index(
                &snapshot,
                files.iter().map(|name| (Path::new(name), hash.as_str())),
            )?;
            let receipt = tmp.path().join("content");
            fs::write(&receipt, &bytes)?;
            shared = bytes.len() as u64;
            index = Some((receipt, digest(&bytes)));
            build = begin.elapsed().as_micros();
        }
    }
    let lowers = [lower.clone()];
    let start = Instant::now();
    stage::begin(&journal, stage::StageDurability::Checkpoint)?;
    let layout = OverlayLayout::with_baseline(
        lowers.to_vec(),
        target.clone(),
        frozen.then_some(snapshot.as_path()),
    )?;
    let layout = if frozen {
        layout.with_lower_mutability(vec![LayerMutability::Immutable])?
    } else {
        layout
    };
    let layout = match index {
        Some((file, hash)) => layout.with_workspace_index(file, hash)?,
        None => layout,
    };
    let core = OverlayCore::new_for_layout_with_compact_preimages(
        layout,
        upper.clone(),
        None,
        vec![],
        Some(journal.clone()),
    )?;
    for i in 0..count {
        let name = i.to_string();
        if frozen {
            fs::write(core.copy_up(Path::new(&name))?, &data)?;
        } else {
            core.create_file(Path::new(&name), 0o600, libc::O_WRONLY)?
                .write_all(&data)?;
        }
    }
    drop(core);
    let write = start.elapsed();
    let mut record = OverlayRecord {
        id: "cost".into(),
        generation: 0,
        target: target.clone(),
        baseline_lower: frozen.then_some(snapshot.clone()),
        upper: OverlayUpper {
            upper_dir: upper,
            work_dir: stage_dir.join("work"),
        },
        merged_dir: stage_dir.join("merged"),
        stage_dir,
        excluded_paths: vec![],
        access_policy: Default::default(),
        auto_apply: false,
        auto_discard: false,
        protect_target: false,
        state: OverlayState::Staged,
    };
    let cp = tmp.path().join("checkpoint");
    let child = tmp.path().join("child");
    fs::create_dir(&cp)?;
    fs::create_dir(&child)?;
    let now = Instant::now();
    stage::seal(record.upper.path(), &journal)?;
    let seal = now.elapsed();
    let log_size = || -> std::io::Result<u64> {
        let file = journal.join("log-v2");
        if file.try_exists()? {
            Ok(fs::metadata(file)?.len())
        } else {
            Ok(0)
        }
    };
    let original = log_size()?;
    let metadata = if frozen { metadata_bytes(&journal)? } else { 0 };
    let now = Instant::now();
    let result = apply_overlay_selected(
        &mut record,
        &lowers,
        &ApplySelection {
            paths: vec!["0".into()],
            ..Default::default()
        },
    )?;
    let accept = now.elapsed();
    assert_eq!(result.remaining.len(), count - 1);
    let growth = i128::from(log_size()?) - i128::from(original);
    let now = Instant::now();
    for _ in 0..10 {
        assert_eq!(overlay_changes(&record, &lowers)?.len(), count - 1);
    }
    let review = now.elapsed();
    let now = Instant::now();
    ImmutableWorkspace::capture(&record)?.checkpoint(&cp)?;
    let checkpoint = now.elapsed();
    let now = Instant::now();
    ImmutableWorkspace::branch(
        &cp.join("upper"),
        &cp.join("preimages"),
        &child.join("upper"),
        &child.join("preimages"),
    )?;
    let branch = now.elapsed();
    assert!(!child.join("upper/0").exists());
    assert_eq!(fs::read(child.join("upper/1"))?, data);
    fs::write(child.join("upper/1"), b"child")?;
    assert_eq!(fs::read(cp.join("upper/1"))?, data);
    let now = Instant::now();
    stage::resume_at(
        record.upper.path(),
        &journal,
        stage::StageDurability::Checkpoint,
        stage::StageRecording::On,
    )?;
    let resume = now.elapsed();
    assert!(!record.upper.path().join("0").exists());
    assert_eq!(fs::read(record.upper.path().join("1"))?, data);
    assert_eq!(
        pvisor_overlay_core::load_preimages(&journal)?.len(),
        count - 1
    );
    if frozen {
        let local = journal.join("baseline-v1");
        let local = if local.try_exists()? {
            fs::metadata(local)?.len()
        } else {
            0
        };
        let private = metadata - local;
        shared += local;
        let ledger = fs::metadata(record.stage_dir.join("apply-ledger.json"))?.len();
        print!(
            "{mode},{population},{build},{shared},{private},{ledger},{},{original},",
            write.as_micros()
        );
    }
    println!(
        "{count},{size},{},{},{},{},{},{},{growth}",
        seal.as_micros(),
        accept.as_micros(),
        review.as_micros(),
        checkpoint.as_micros(),
        branch.as_micros(),
        resume.as_micros()
    );
    Ok(())
}
