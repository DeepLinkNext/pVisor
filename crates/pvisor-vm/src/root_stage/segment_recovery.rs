//! Offline upper reconstruction for the matching-build libtest runner.
use super::*;

fn ordinary(path: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(invalid("fork WAL archive file type"));
    }
    Ok(f)
}

pub(super) fn restore(dir: &Path, destination: &Path, minimum: u64) -> io::Result<usize> {
    use std::io::Read;
    private_dir(dir)?;
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("missing output parent"))?;
    private_dir(parent)?;
    if destination.try_exists()? || destination.starts_with(dir) {
        return Err(invalid(
            "fork WAL requires a new destination outside the archive",
        ));
    }
    let mut data = Vec::new();
    ordinary(&dir.join("CURRENT"))?
        .take(PAGE)
        .read_to_end(&mut data)?;
    let m: Manifest = serde_json::from_slice(&data)?;
    let limit = m.branch_bytes.unwrap_or(BRANCH_BYTES);
    if limit == 0
        || limit > i64::MAX as u64
        || !limit.is_multiple_of(1 << 30)
        || m.format != 3
        || m.abi != wal_abi_version()
        || !m.epoch.starts_with("branch-")
        || dir.file_name() != Some(OsStr::new(&m.epoch))
    {
        return Err(invalid("fork WAL manifest mismatch"));
    }
    let lock = ordinary(&dir.join("LOCK"))?;
    lock.try_lock().map_err(io::Error::from)?;
    let hash = Sha256::digest(m.checkpoint).into();
    let checkpoint = batch::Checkpoint::open(dir, m.through, Sha256::new(), hash, None)?;
    let mut root = RootStage::new(
        tempfile::tempdir_in(parent)?,
        destination.to_owned(),
        m.ids.0,
        m.ids.1,
        None,
        None,
    );
    root.tree_sync = false;
    root.template
        .checkpoint
        .set(checkpoint)
        .map_err(|_| invalid("fork WAL duplicate base"))?;
    let mut replica = Replica::new(&root.template)?;
    let chain = Sha256::digest(&data).into();
    replay_inline(dir, &mut replica, chain, minimum, limit)?;
    if (replica.end as u64) < minimum {
        return Err(invalid(
            "fork WAL recovered prefix below external confirmation",
        ));
    }
    fs::DirBuilder::new().mode(0o700).create(destination)?;
    fs::rename(replica.upper(), destination.join("upper"))?;
    sync_volume(&File::open(destination)?)?;
    Ok(replica.end)
}

#[test]
#[ignore = "requires a quiescent private fork WAL archive and a new output directory"]
fn offline_fork_restore() -> io::Result<()> {
    let path = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .ok_or_else(|| invalid(format!("missing {key}")))
    };
    let minimum = std::env::var("PVISOR_FORK_REDO_MIN_END")
        .map_err(io::Error::other)?
        .parse()
        .map_err(io::Error::other)?;
    if minimum == 0 {
        return Err(invalid(
            "provide an independently observed positive WAL end",
        ));
    }
    let end = restore(
        &path("PVISOR_FORK_REDO_ARCHIVE")?,
        &path("PVISOR_FORK_REDO_DEST")?,
        minimum,
    )?;
    eprintln!("fork WAL recovered through={end}");
    Ok(())
}

// No receipt table in format 3. Only a short suffix on the last segment
// beyond a known confirmed prefix can be skipped.
fn replay_inline(
    dir: &Path,
    replica: &mut Replica,
    mut chain: [u8; 32],
    minimum: u64,
    limit: u64,
) -> io::Result<()> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        if name.as_bytes().ends_with(b".redo") {
            names.insert(name);
        }
    }
    if names.is_empty() {
        return Err(invalid("missing fork WAL segments"));
    }
    let mut charged = 0u64;
    let mut scratch = vec![0; 256 << 10];
    for (number, name) in names.iter().enumerate() {
        if *name != OsStr::new(&segment_name(number as u64)) {
            return Err(invalid("non-contiguous fork WAL segments"));
        }
        let last = number + 1 == names.len();
        let file = ordinary(&dir.join(name))?;
        let len = file.metadata()?.len();
        if len > limit || (len == 0 && !last) {
            return Err(invalid("invalid fork WAL segment size"));
        }
        let mut pos = 0;
        while pos < len {
            let start = replica.end;
            let short_tail = || last && minimum != 0 && start as u64 >= minimum;
            if len - pos < HEADER as u64 && short_tail() {
                break;
            }
            let mut header = [0; HEADER];
            file.read_exact_at(&mut header, pos)?;
            let size = u64::from_le_bytes(header[..8].try_into().unwrap());
            if !(1..=WAL_MAX_BYTES).contains(&size) || header[8..] != (!size).to_le_bytes() {
                return Err(invalid("fork WAL length or complement mismatch"));
            }
            let end = start
                .checked_add(size as usize)
                .ok_or_else(|| invalid("fork WAL overflow"))?;
            let begin = pos + HEADER as u64;
            let next = begin + size + RECEIPT as u64;
            if next > len && short_tail() {
                break;
            }
            if next > len {
                return Err(invalid(
                    "fork WAL incomplete record without verified prefix",
                ));
            }
            let mut receipt = [0; RECEIPT];
            file.read_exact_at(&mut receipt, begin + size)?;
            if receipt[..8] != (number as u64).to_le_bytes()
                || receipt[8..16] != (end as u64).to_le_bytes()
            {
                return Err(invalid("fork WAL segment or logical end mismatch"));
            }
            let mut digest = Sha256::new();
            digest.update(chain);
            digest.update(header);
            let mut at = 0;
            while at < size {
                let n = scratch.len().min((size - at) as usize);
                file.read_exact_at(&mut scratch[..n], begin + at)?;
                digest.update(&scratch[..n]);
                at += n as u64;
            }
            digest.update(&receipt[..16]);
            chain = digest.finalize().into();
            if chain != receipt[16..] {
                return Err(invalid("fork WAL checksum mismatch"));
            }
            let aligned = next.next_multiple_of(PAGE);
            if !last && next < len && len <= aligned {
                return Err(invalid("fork WAL invalid sealed segment tail"));
            }
            charged = charged
                .checked_add(aligned - pos)
                .filter(|v| *v <= limit)
                .ok_or_else(quota::full)?;
            replica.advance(end, start, Versions::None, |buf, off| {
                file.read_exact_at(buf, begin + (off - start) as u64)
            })?;
            pos = aligned;
        }
    }
    Ok(())
}
