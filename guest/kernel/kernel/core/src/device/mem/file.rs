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
        file::{MappableObject, PerOpenFileOps, StatusFlags},
        vfs::inode::FileOps,
    },
    prelude::*,
    process::signal::{PollHandle, Pollable},
    util::random,
    vm::vmar::FileMmapRequest,
};

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const WAL_CAPACITY: usize = 1024 * 1024;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
static WAL_WINDOW: Once<Mutex<IoMem>> = Once::new();

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(super) fn init_wal_window() -> Result<()> {
    let memory = IoMem::acquire_with_cache_policy(
        super::wal_window_range(0, PAGE_SIZE + WAL_CAPACITY)?,
        CachePolicy::Writeback,
    )?;
    let expected: u64 = include_str!("../../fs/fs_impls/virtiofs/wal_abi_version")
        .trim()
        .parse()
        .unwrap();
    if u64::from_le(memory.read_once::<u64>(8)?) != expected {
        return_errno_with_message!(Errno::EPROTO, "incompatible root WAL window");
    }
    #[cfg(target_arch = "x86_64")]
    if ostd::boot::boot_info()
        .kernel_cmdline
        .split_ascii_whitespace()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "pvisor_wal_fork=1")
    {
        random::install_fork_seed(
            memory.slice(crate::fs::FORK_SEED_OFFSET..crate::fs::ROOT_MASK_OFFSET),
        );
    }
    WAL_WINDOW.call_once(|| Mutex::new(memory));
    Ok(())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(crate) fn wal_stage_config() -> Option<(u64, u64)> {
    let mut arguments = ostd::boot::boot_info()
        .kernel_cmdline
        .split_ascii_whitespace()
        .take_while(|arg| *arg != "--");
    if !arguments
        .clone()
        .any(|arg| matches!(arg, "PVISOR_ROOT_WAL=1" | "PVISOR_STAGE_WAL=1"))
        || !arguments.clone().any(|arg| arg == "pvisor_wal_stream=1")
    {
        return None;
    }
    let value = arguments.find_map(|arg| arg.strip_prefix("pvisor_wal_stage="))?;
    let (baseline, generation) = value.strip_suffix(",checkpoint")?.split_once(',')?;
    Some((baseline.parse().ok()?, generation.parse().ok()?))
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
pub(crate) fn read_wal_bytes(offset: usize, dst: VmWriter<'_, ostd::mm::Infallible>) -> Result<()> {
    if dst.avail() > WAL_CAPACITY.saturating_sub(offset) {
        return_errno!(Errno::EINVAL);
    }
    let memory = WAL_WINDOW.get().ok_or(Errno::ENODEV)?.lock();
    memory.read(PAGE_SIZE + offset, &mut dst.to_fallible())?;
    Ok(())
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
        }
    }
}

impl Pollable for MemFile {
    fn poll(&self, mask: IoEvents, _poller: Option<&mut PollHandle>) -> IoEvents {
        let mut events = IoEvents::IN | IoEvents::RDNORM;
        if !matches!(self, MemFile::Random) {
            events |= IoEvents::OUT | IoEvents::WRNORM;
        }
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
    fn mappable(&self, _: FileMmapRequest) -> Result<MappableObject<'_>> {
        match self {
            MemFile::Zero => Ok(MappableObject::Zero),
            _ => Err(Error::new(Errno::ENODEV)),
        }
    }

    fn check_seekable(&self) -> Result<()> {
        Ok(())
    }

    fn is_offset_aware(&self) -> bool {
        false
    }
}
