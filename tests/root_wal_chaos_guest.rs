use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink},
    path::Path,
    thread,
};

use super::{commit, wait_for};

const WORKERS: usize = 4;
const BLOCK: usize = 4096;
const SIZE: usize = 1024 * 1024;

pub(super) fn exhaust_budget() -> io::Result<()> {
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open("/quota-file")?;
    // More than a full log of exact rewrites must fit in the private tail.
    // The subsequent rotating workload crosses the outstanding-write budget.
    let mut hot = [0u8; 16 * 1024];
    for sequence in 0..=16384u32 {
        hot[..4].copy_from_slice(&sequence.to_le_bytes());
        assert_eq!(file.write_at(&hot, 0)?, hot.len());
    }
    file.sync_all()?;
    assert_eq!(fs::read("/quota-file")?, hot);
    let mut expected = vec![0; 4 * SIZE];
    let mut written = 0;
    // Alternate reserved frames and multi-frame writes, without metadata or sync.
    for pass in 0..256 {
        let len = if pass % 2 == 0 { 16 * 1024 } else { SIZE / 2 };
        let block = vec![pass as u8; len];
        for offset in (0..expected.len()).step_by(len) {
            assert_eq!(file.write_at(&block, offset as u64)?, len);
            written += len;
            expected[offset..offset + len].copy_from_slice(&block);
        }
    }
    assert_eq!(written, 1024 * SIZE);
    file.sync_all()?;
    assert!(fs::read("/quota-file")? == expected);
    // The same open file remains usable across automatic checkpoints.
    let root = fs::File::open("/")?;
    super::detached_file(&root, 1280)?;
    for byte in [0x91, 0x92] {
        let block = [byte; 64 * 1024];
        for i in 0..1152 {
            file.write_all_at(&block, ((i * block.len()) % expected.len()) as u64)?;
        }
        file.sync_all()?;
        expected.fill(byte);
        assert!(fs::read("/quota-file")? == expected);
    }
    // A sequence of build outputs can exceed the budget without a user sync.
    for byte in 0xa1..=0xa5 {
        let output = fs::File::create_new(format!("/object-{byte}"))?;
        let block = [byte; 64 * 1024];
        for i in 0..960 {
            output.write_all_at(&block, ((i % 16) * block.len()) as u64)?;
        }
    }
    file.sync_all()?;
    for byte in 0xa1..=0xa5 {
        assert_eq!(fs::read(format!("/object-{byte}"))?, vec![byte; SIZE]);
    }
    println!("WAL_QUOTA_OK");
    Ok(())
}

fn pattern(seed: u64, wave: usize, worker: usize, step: usize) -> u8 {
    ((seed % 251 + (wave * 19 + worker * 37 + step * 11) as u64) % 251) as u8
}

fn names(wave: usize, worker: usize) -> (String, String, String) {
    (
        format!("/chaos/w{wave}-{worker}"),
        format!("/chaos/w{wave}-{worker}-link"),
        format!("/chaos/w{wave}-{worker}-sym"),
    )
}

fn phase<T>(operation: &str, result: io::Result<T>) -> io::Result<T> {
    result.inspect_err(|error| {
        eprintln!("{operation}: {error}");
        if let Ok(info) = fs::read_to_string("/proc/meminfo") {
            eprintln!("{info}");
        }
    })
}

fn checkpoint(result: io::Result<()>, outage: bool) -> io::Result<()> {
    if outage {
        assert_eq!(result.unwrap_err().raw_os_error(), Some(2));
        return Ok(());
    }
    result
}

fn worker(root: &fs::File, seed: u64, wave: usize, worker: usize, outage: bool) -> io::Result<()> {
    let (name, link, sym) = names(wave, worker);
    let temp = format!("/chaos/tmp-{worker}");
    let mut file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let fill = pattern(seed, wave, worker, 0);
    phase("initial write", file.write_all(&vec![fill; SIZE]))?;
    if wave == 0 && worker == 0 {
        fs::rename("/rename-source", "/chaos/moved")?;
        assert!(!Path::new("/rename-source").try_exists()?);
    }
    fs::hard_link(&temp, &link)?;
    fs::rename(&temp, &name)?;
    symlink(Path::new(&name).file_name().unwrap(), &sym)?;
    fs::set_permissions(&link, fs::Permissions::from_mode(0o640))?;
    let mut expected = vec![fill; SIZE];
    let mut state = seed ^ ((wave as u64) << 32) ^ (worker as u64);
    for step in 1..=16 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let offset = ((state >> 32) as usize) % (SIZE - BLOCK);
        let data = [pattern(seed, wave, worker, step); BLOCK];
        phase("random overwrite", file.write_all_at(&data, offset as u64))?;
        expected[offset..offset + BLOCK].copy_from_slice(&data);
        if step % 4 == 0 {
            checkpoint(commit(root), outage)?;
        }
        if step % 3 == 0 {
            let len = offset + BLOCK / 2;
            file.set_len(len as u64)?;
            file.set_len(SIZE as u64)?;
            expected[len..].fill(0);
        }
    }
    file.write_all_at(&[fill; BLOCK], (SIZE + BLOCK) as u64)?;
    expected.resize(SIZE + BLOCK, 0);
    expected.resize(SIZE + 2 * BLOCK, fill);
    checkpoint(file.sync_all(), outage)?;
    assert!(
        phase("readback", fs::read(&sym))? == expected,
        "wave {wave}, worker {worker}"
    );
    assert_eq!(fs::metadata(&link)?.ino(), file.metadata()?.ino());

    // Keep an unlinked file alive while replacing its old name.
    let orphan = fs::File::create_new(&temp)?;
    fs::remove_file(&temp)?;
    fs::write(&temp, b"replacement")?;
    orphan.write_all_at(b"detached", BLOCK as u64)?;
    assert_eq!(fs::read(&temp)?, b"replacement");
    fs::remove_file(&temp)
}

pub(super) fn run(wal: bool, seed: u64, waves: usize) -> io::Result<()> {
    let root = fs::File::open("/")?;
    if !wal {
        assert!(!Path::new("/rename-source").try_exists()?);
        assert_eq!(fs::read("/chaos/moved")?, b"source");
        let committed = fs::read_to_string("/work/restart")?
            .parse::<usize>()
            .unwrap();
        assert_eq!(
            fs::read_to_string("/chaos/checkpoint")?,
            committed.to_string()
        );
        assert_eq!(fs::read_to_string("/chaos/exit-tail")?, seed.to_string());
        for wave in 0..committed {
            for worker in 0..WORKERS {
                let (name, link, sym) = names(wave, worker);
                let file = fs::File::open(sym)?;
                assert_eq!(file.metadata()?.ino(), fs::metadata(link)?.ino());
                assert_eq!(file.metadata()?.ino(), fs::metadata(name)?.ino());
                let mut last = [0; BLOCK];
                file.read_exact_at(&mut last, (SIZE + BLOCK) as u64)?;
                assert_eq!(last, [pattern(seed, wave, worker, 0); BLOCK]);
            }
        }
        println!("WAL_CHAOS_RESTART_OK {committed}");
        return Ok(());
    }
    fs::create_dir("/chaos")?;
    for wave in 0..waves {
        wait_for(&format!("/work/go-{wave}"))?;
        eprintln!("WAL_CHAOS_WAVE {seed} {wave}");
        let outage = Path::new(&format!("/work/retry-{wave}")).try_exists()?;
        if outage {
            // Queue a publication that cannot succeed before writing past the
            // 2 MiB guest stream limit, with no intervening syncfs to retry it.
            fs::write("/chaos/unpublished", b"outage")?;
            checkpoint(commit(&root), true)?;
            let mut file = fs::File::create_new("/chaos/spool-pressure")?;
            let data = vec![0xa5; SIZE];
            for _ in 0..3 {
                phase("spool pressure write", file.write_all(&data))?;
            }
            fs::remove_file("/chaos/unpublished")?;
            fs::remove_file("/chaos/spool-pressure")?;
            println!("WAL_CHAOS_STAGED_DURING_OUTAGE {wave}");
        }
        thread::scope(|scope| {
            let workers: Vec<_> = (0..WORKERS)
                .map(|index| {
                    let root = &root;
                    scope.spawn(move || worker(root, seed, wave, index, outage))
                })
                .collect();
            for worker in workers {
                worker.join().unwrap()?;
            }
            Ok::<_, io::Error>(())
        })?;
        fs::write("/chaos/checkpoint-next", (wave + 1).to_string())?;
        fs::rename("/chaos/checkpoint-next", "/chaos/checkpoint")?;
        checkpoint(commit(&root), outage)?;
        fs::write(format!("/work/queued-{wave}"), b"")?;
        if outage {
            wait_for(&format!("/work/restored-{wave}"))?;
            commit(&root)?;
        }
    }
    fs::write("/chaos/exit-tail", seed.to_string())?;
    fs::write("/work/drain-ready", b"")?;
    wait_for("/work/finish")?;
    Ok(())
}
