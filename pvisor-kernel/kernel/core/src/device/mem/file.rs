// SPDX-License-Identifier: MPL-2.0

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
use core::sync::atomic::{Ordering, fence};

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
use ostd::{
    io::IoMem,
    mm::{CachePolicy, VmIo, VmIoOnce},
};
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
use spin::Once;

use crate::{
    events::IoEvents,
    fs::{
        file::{PerOpenFileOps, StatusFlags},
        vfs::inode::FileOps,
    },
    prelude::*,
    process::signal::{PollHandle, Pollable},
    util::random,
};

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const WAL_CAPACITY: usize = 1024 * 1024;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
static WAL_WINDOW: Once<Mutex<IoMem>> = Once::new();

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(super) fn init_wal_window() -> Result<()> {
    const GPA: usize = 1 << 32;
    let memory = IoMem::acquire_with_cache_policy(
        GPA..GPA + PAGE_SIZE + WAL_CAPACITY,
        CachePolicy::Writeback,
    )?;
    WAL_WINDOW.call_once(|| Mutex::new(memory));
    Ok(())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(crate) fn wal_stage_config() -> Option<(u64, u64, bool)> {
    let value = ostd::boot::boot_info()
        .kernel_cmdline
        .split_ascii_whitespace()
        .take_while(|arg| *arg != "--")
        .find_map(|arg| arg.strip_prefix("pvisor_wal_stage="))?;
    let ids = value.strip_suffix(",checkpoint");
    let (baseline, generation) = ids.unwrap_or(value).split_once(',')?;
    Some((
        baseline.parse().ok()?,
        generation.parse().ok()?,
        ids.is_some(),
    ))
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(crate) fn wal_header_bytes(offset: usize) -> Result<Vec<u8>> {
    let memory = WAL_WINDOW.get().ok_or(Errno::ENODEV)?.lock();
    let len = memory.read_once::<u64>(offset)?;
    if len > PAGE_SIZE.saturating_sub(offset + 8) as u64 {
        return_errno!(Errno::EINVAL);
    }
    let mut bytes = vec![0; len as usize];
    memory.read_bytes(offset + 8, &mut bytes)?;
    Ok(bytes)
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(crate) fn stage_wal_bytes(offset: usize, bytes: &[u8]) -> Result<()> {
    let memory = WAL_WINDOW.get().ok_or(Errno::ENODEV)?.lock();
    if offset < memory.read_once::<u64>(0)? as usize
        || bytes.len() > WAL_CAPACITY.saturating_sub(offset)
    {
        return_errno!(Errno::EINVAL);
    }
    memory
        .write_prefix_fallible(
            PAGE_SIZE + offset,
            &mut VmReader::from(bytes).to_fallible(),
            bytes.len(),
        )
        .map_err(|(e, _)| Error::from(e))?;
    Ok(())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(crate) fn publish_wal_cursor(previous: usize, end: usize) -> Result<()> {
    let memory = WAL_WINDOW.get().ok_or(Errno::ENODEV)?.lock();
    if memory.read_once::<u64>(0)? != previous as u64 || end < previous {
        return_errno!(Errno::EIO);
    }
    fence(Ordering::Release);
    memory.write_once(0, &(end as u64))?;
    Ok(())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(crate) fn publish_wal_bytes(cursor: usize, bytes: &[u8]) -> Result<()> {
    let memory = WAL_WINDOW
        .get()
        .ok_or_else(|| Error::new(Errno::ENODEV))?
        .lock();
    if memory.read_once::<u64>(0)? != cursor as u64 {
        return_errno!(Errno::EIO);
    }
    if bytes.len() > WAL_CAPACITY.saturating_sub(cursor) {
        return_errno!(Errno::ENOSPC);
    }
    memory
        .write_prefix_fallible(
            PAGE_SIZE + cursor,
            &mut VmReader::from(bytes).to_fallible(),
            bytes.len(),
        )
        .map_err(|(error, _)| Error::from(error))?;
    fence(Ordering::Release);
    memory.write_once(0, &((cursor + bytes.len()) as u64))?;
    Ok(())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn write_wal(offset: usize, reader: &mut VmReader) -> Result<usize> {
    let memory = WAL_WINDOW
        .get()
        .ok_or_else(|| Error::new(Errno::ENODEV))?
        .lock();
    let len = reader.remain();
    if offset == 0 && len == size_of::<u64>() {
        let end = reader.read_val::<u64>()?;
        if end > WAL_CAPACITY as u64 || end < memory.read_once::<u64>(0)? {
            return_errno!(Errno::EINVAL);
        }
        fence(Ordering::Release);
        memory.write_once(0, &end)?;
        return Ok(len);
    }
    if offset < PAGE_SIZE || len > (PAGE_SIZE + WAL_CAPACITY).saturating_sub(offset) {
        return_errno!(Errno::ENOSPC);
    }
    if ((offset - PAGE_SIZE) as u64) < memory.read_once::<u64>(0)? {
        return_errno!(Errno::EPERM);
    }
    match memory.write_prefix_fallible(offset, reader, len) {
        Ok(copied) | Err((_, copied @ 1..)) => Ok(copied),
        Err((error, 0)) => Err(error.into()),
    }
}

pub(crate) fn geturandom(writer: &mut VmWriter) -> Result<usize> {
    const IO_CAPABILITY: usize = 4096;

    if !writer.has_avail() {
        return Ok(0);
    }

    let mut buffer = vec![0; writer.avail().min(IO_CAPABILITY)];
    let mut written_bytes = 0;

    while writer.has_avail() {
        random::getrandom(&mut buffer[..writer.avail().min(IO_CAPABILITY)]);
        match writer.write_fallible(&mut VmReader::from(buffer.as_slice())) {
            Ok(len) => written_bytes += len,
            Err((err, 0)) if written_bytes == 0 => return Err(err.into()),
            Err((_, len)) => return Ok(written_bytes + len),
        }
    }

    Ok(written_bytes)
}

// TODO: Support true randomness by collecting environment noise.
pub(crate) use geturandom as getrandom;

#[expect(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(in crate::device) enum MemFile {
    Mem,
    Kmem,
    Null,
    Port,
    Zero,
    Core,
    Full,
    Random,
    Urandom,
    Aio,
    Kmsg,
    Oldmem,
    Wal,
}

impl MemFile {
    pub(super) fn minor(&self) -> u32 {
        match self {
            MemFile::Mem => 1,
            MemFile::Kmem => 2,
            MemFile::Null => 3,
            MemFile::Port => 4,
            MemFile::Zero => 5,
            MemFile::Core => 6,
            MemFile::Full => 7,
            MemFile::Random => 8,
            MemFile::Urandom => 9,
            MemFile::Aio => 10,
            MemFile::Kmsg => 11,
            MemFile::Oldmem => 12,
            MemFile::Wal => 240,
        }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            MemFile::Mem => "mem",
            MemFile::Kmem => "kmem",
            MemFile::Null => "null",
            MemFile::Port => "port",
            MemFile::Zero => "zero",
            MemFile::Core => "core",
            MemFile::Full => "full",
            MemFile::Random => "random",
            MemFile::Urandom => "urandom",
            MemFile::Aio => "aio",
            MemFile::Kmsg => "kmsg",
            MemFile::Oldmem => "oldmem",
            MemFile::Wal => "pvisor-wal",
        }
    }
}

impl Pollable for MemFile {
    fn poll(&self, mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        let events = IoEvents::IN | IoEvents::OUT;
        events & mask
    }
}

impl FileOps for MemFile {
    fn read_at(
        &self,
        _offset: usize,
        writer: &mut VmWriter,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        match self {
            MemFile::Full | MemFile::Zero => {
                let len = writer.avail();
                writer.fill_zeros(len)?;
                Ok(len)
            }
            MemFile::Null => Ok(0),
            MemFile::Random => getrandom(writer),
            MemFile::Urandom => geturandom(writer),
            _ => return_errno_with_message!(Errno::EINVAL, "read is not supported yet"),
        }
    }

    fn write_at(
        &self,
        _offset: usize,
        reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        match self {
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            MemFile::Wal => write_wal(_offset, reader),
            MemFile::Null | MemFile::Random | MemFile::Urandom | MemFile::Zero => {
                let len = reader.remain();
                reader.skip(len);
                Ok(len)
            }
            MemFile::Full => {
                return_errno_with_message!(Errno::ENOSPC, "no space left on /dev/full")
            }
            _ => return_errno_with_message!(Errno::EINVAL, "write is not supported yet"),
        }
    }
}

impl PerOpenFileOps for MemFile {
    fn check_seekable(&self) -> Result<()> {
        Ok(())
    }

    fn is_offset_aware(&self) -> bool {
        matches!(self, MemFile::Wal)
    }
}
