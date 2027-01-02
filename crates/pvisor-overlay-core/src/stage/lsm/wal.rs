//! Each checksummed frame publishes a whole group. Segments start at a
//! revision boundary; only the last one can have an interrupted append.
use super::{
    invalid,
    storage::{MAX_RECORD, check_file},
};
use crate::stage::open;
use pvisor_core::persistence::Persistence;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::Path,
};

const MAGIC: &[u8; 8] = b"PVWAL001";
const FIELDS: usize = 8 + 8 + 4 + 4;
const HEADER: usize = FIELDS + 32;
pub(super) const MAX_BODY: usize = MAX_RECORD + 4;
const LIMIT: u64 = (HEADER + MAX_BODY + 32) as u64;
pub(super) const MAX_GROUP: usize = 256;

#[derive(Default)]
pub(super) struct Segments {
    tail: Option<Tail>,
}

struct Tail {
    file: File,
    start: u64,
    end: u64,
    count: usize,
}

fn path(dir: &Path, start: u64) -> std::path::PathBuf {
    dir.join(format!("{start:016x}.wal"))
}

pub(super) fn starts(dir: &Path, segmented: bool) -> io::Result<Vec<u64>> {
    let suffix = if segmented { ".wal" } else { ".log" };
    let mut starts = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| invalid("invalid redo filename"))?;
        if name.starts_with(".pvisor.") && name.ends_with(".tmp") {
            continue;
        }
        let number = name
            .strip_suffix(suffix)
            .and_then(|s| u64::from_str_radix(s, 16).ok())
            .filter(|n| *n != 0 && name == format!("{n:016x}{suffix}"))
            .ok_or_else(|| invalid("unexpected stage redo entry"))?;
        starts.push(number);
    }
    starts.sort_unstable();
    Ok(starts)
}

fn frame(first: u64, records: &[&[u8]]) -> io::Result<Vec<u8>> {
    if !(1..=MAX_GROUP).contains(&records.len()) {
        return Err(invalid("invalid WAL group size"));
    }
    let size = records.iter().try_fold(0usize, |n, r| {
        if r.len() > MAX_RECORD || n + r.len() + 4 > MAX_BODY {
            return Err(invalid("oversize WAL group"));
        }
        Ok(n + 4 + r.len())
    })?;
    let mut bytes = Vec::with_capacity(HEADER + size + 32);
    bytes.extend(MAGIC);
    bytes.extend(first.to_le_bytes());
    bytes.extend((size as u32).to_le_bytes());
    bytes.extend((records.len() as u32).to_le_bytes());
    bytes.extend(Sha256::digest(&bytes));
    for record in records {
        bytes.extend((record.len() as u32).to_le_bytes());
        bytes.extend_from_slice(record);
    }
    bytes.extend(Sha256::digest(&bytes[HEADER..]));
    Ok(bytes)
}

fn writer(dir: &Path, start: u64) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path(dir, start))?;
    check_file(&file)?;
    Ok(file)
}

impl Segments {
    pub(super) fn append(&mut self, dir: &Path, first: u64, records: &[&[u8]]) -> io::Result<()> {
        let bytes = frame(first, records)?;
        let len = bytes.len() as u64;
        if let Some(tail) = &mut self.tail
            && tail.count + records.len() <= MAX_GROUP
            && tail.end + len <= LIMIT
        {
            check_file(&tail.file)?;
            if tail.file.metadata()?.len() != tail.end
                || tail.start.checked_add(tail.count as u64) != Some(first)
            {
                return Err(invalid("WAL tail changed"));
            }
            tail.file.write_all(&bytes)?;
            tail.file.sync_all()?;
            tail.end += len;
            tail.count += records.len();
        } else {
            let target = path(dir, first);
            if target.try_exists()? {
                return Err(invalid("WAL segment already exists"));
            }
            Persistence::atomic_write(&target, &bytes, 0o600).map_err(io::Error::other)?;
            self.tail = Some(Tail {
                file: writer(dir, first)?,
                start: first,
                end: len,
                count: records.len(),
            });
        }
        Ok(())
    }

    pub(super) fn replay(
        &mut self,
        dir: &Path,
        start: u64,
        last: bool,
        recover: bool,
    ) -> io::Result<Vec<Vec<u8>>> {
        let file = if last {
            writer(dir, start)?
        } else {
            open(&path(dir, start), false)?
        };
        let (records, end) = scan(&file, start, None, last && recover)?;
        if last {
            self.tail = Some(Tail {
                file,
                start,
                end,
                count: records.len(),
            });
        }
        Ok(records)
    }

    // Called only after validating every receipt, payload and the external floor.
    pub(super) fn finish_replay(&self, recover: bool) -> io::Result<()> {
        if let Some(tail) = &self.tail {
            if recover && tail.file.metadata()?.len() > tail.end {
                tail.file.set_len(tail.end)?;
            }
            // A previous writer may have lost its final sync acknowledgement.
            tail.file.sync_all()?;
        }
        Ok(())
    }
}

pub(super) fn record(dir: &Path, starts: &[u64], number: u64) -> io::Result<Vec<u8>> {
    let pos = starts.partition_point(|&n| n <= number);
    let start = *starts[..pos]
        .last()
        .ok_or_else(|| invalid("missing WAL segment"))?;
    let file = open(&path(dir, start), false)?;
    let (records, _) = scan(&file, start, Some(number), false)?;
    records
        .into_iter()
        .next()
        .ok_or_else(|| invalid("missing WAL record"))
}

fn scan(
    file: &File,
    start: u64,
    target: Option<u64>,
    recover: bool,
) -> io::Result<(Vec<Vec<u8>>, u64)> {
    check_file(file)?;
    let size = file.metadata()?.len();
    if size == 0 || size > LIMIT {
        return Err(invalid("invalid WAL segment length"));
    }
    let mut offset = 0;
    let mut consumed = 0usize;
    let mut records = Vec::new();
    while offset < size {
        let first = start
            .checked_add(consumed as u64)
            .ok_or_else(|| invalid("WAL overflow"))?;
        let mut header = [0; HEADER];
        let n = (size - offset).min(HEADER as u64) as usize;
        file.read_exact_at(&mut header[..n], offset)?;
        let mut prefix = MAGIC.to_vec();
        prefix.extend(first.to_le_bytes());
        if header[..n.min(16)] != prefix[..n.min(16)] {
            return Err(invalid("bad WAL frame sequence"));
        }
        if n >= FIELDS && Sha256::digest(&header[..FIELDS])[..n - FIELDS] != header[FIELDS..n] {
            return Err(invalid("damaged WAL header"));
        }
        if n < HEADER {
            if recover && offset != 0 {
                break;
            }
            return Err(invalid("short WAL header"));
        }
        let len = u32::from_le_bytes(header[16..20].try_into().map_err(io::Error::other)?) as usize;
        let count =
            u32::from_le_bytes(header[20..24].try_into().map_err(io::Error::other)?) as usize;
        if !(4..=MAX_BODY).contains(&len) || count == 0 || count > MAX_GROUP - consumed {
            return Err(invalid("bad WAL frame length"));
        }
        let end = offset + HEADER as u64 + len as u64 + 32;
        if end > size {
            if recover && offset != 0 {
                break;
            }
            return Err(invalid("short WAL frame"));
        }
        consumed += count;
        // A trusted pack receipt needs only the enclosing frame. Do not
        // read preceding edit payloads or inspect a concurrent append.
        if target.is_some_and(|n| n - start >= consumed as u64) {
            offset = end;
            continue;
        }
        let mut body = vec![0; len + 32];
        file.read_exact_at(&mut body, offset + HEADER as u64)?;
        if Sha256::digest(&body[..len]).as_slice() != &body[len..] {
            return Err(invalid("damaged WAL frame"));
        }
        let mut input = &body[..len];
        for i in 0..count {
            let (word, rest) = input
                .split_first_chunk::<4>()
                .ok_or_else(|| invalid("short WAL length"))?;
            let len = u32::from_le_bytes(*word) as usize;
            if len == 0 || len > MAX_RECORD {
                return Err(invalid("invalid WAL record count or size"));
            }
            let (record, rest) = rest
                .split_at_checked(len)
                .ok_or_else(|| invalid("short WAL record"))?;
            if target.is_none_or(|n| n - first == i as u64) {
                records.push(record.to_vec());
            }
            input = rest;
        }
        if !input.is_empty() {
            return Err(invalid("trailing WAL frame bytes"));
        }
        offset = end;
        if target.is_some() {
            break;
        }
    }
    Ok((records, offset))
}
