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

fn worker(root: &fs::File, seed: u64, wave: usize, worker: usize) -> io::Result<()> {
    let (name, link, sym) = names(wave, worker);
    let temp = format!("/chaos/tmp-{worker}");
    let mut file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let fill = pattern(seed, wave, worker, 0);
    phase("initial write", file.write_all(&vec![fill; SIZE]))?;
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
            commit(root)?;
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
    file.sync_all()?;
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
            commit(&root)?;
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
                    scope.spawn(move || worker(root, seed, wave, index))
                })
                .collect();
            for worker in workers {
                worker.join().unwrap()?;
            }
            Ok::<_, io::Error>(())
        })?;
        fs::write("/chaos/checkpoint-next", (wave + 1).to_string())?;
        fs::rename("/chaos/checkpoint-next", "/chaos/checkpoint")?;
        commit(&root)?;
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
