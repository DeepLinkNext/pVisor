// SPDX-License-Identifier: MPL-2.0

//! Read-only metadata of the pinned Image Pack mounted as the rootfs lower.

use core::{num::NonZeroUsize, ops::Range, time::Duration};

use device_id::DeviceId;
use lru::LruCache;
use ostd::{
    io::IoMem,
    mm::{CachePolicy, VmIo},
};
use ruzstd::{decoding::StreamingDecoder, io::Read};
use sha2::{Digest, Sha256};

use crate::{
    fs::{
        file::{InodeMode, InodeType},
        utils::DirentVisitor,
        vfs::inode::Metadata,
    },
    prelude::*,
};

pub(super) const TAG: &str = "pvisor-root-lower";
pub(super) const OBJECT_READ_HANDLE: u64 = u64::MAX;

const GPA: usize = (1 << 32) + (2 << 20);
const MAX_BYTES: usize = 64 * 1024 * 1024;
const RECORD_BYTES: usize = 64;
const DIRENT_BYTES: usize = 12;
const PACKED_FILE_BYTES: usize = 52;
const MAX_FRAME_RAW: usize = 64 * 1024 + 8192;
const MAX_FRAME_ENCODED: usize = MAX_FRAME_RAW + 4096;
const CACHED_FRAMES: NonZeroUsize = NonZeroUsize::new(32).unwrap();

// Format emitted by pvisor/src/image/cache/direct/guest_image.rs.
pub(super) struct ImageIndex {
    memory: IoMem,
    nodes: usize,
    dirents: usize,
    strings: usize,
    len: usize,
    buffered_from_frames: bool,
    frames: Mutex<LruCache<usize, Arc<DecodedFrame>>>,
}

struct DecodedFrame {
    raw: Vec<u8>,
    payload: usize,
    offsets: Vec<u32>,
    digests: Mutex<Vec<Option<[u8; 32]>>>,
}

pub(super) struct PackedFile {
    frame: Arc<DecodedFrame>,
    range: Range<usize>,
}

impl PackedFile {
    pub(super) fn bytes(&self) -> &[u8] {
        &self.frame.raw[self.range.clone()]
    }
}

impl DecodedFrame {
    fn decode(encoded: &[u8], decoded: usize) -> Result<Self> {
        validate_frame_header(encoded, decoded)?;
        let mut decoder = StreamingDecoder::new(encoded).map_err(|_| Errno::EIO)?;
        let mut raw = vec![0; decoded];
        decoder.read_exact(&mut raw).map_err(|_| Errno::EIO)?;
        if decoder.read(&mut [0]).map_err(|_| Errno::EIO)? != 0 || !decoder.into_inner().is_empty()
        {
            return_errno!(Errno::EIO);
        }
        // The authenticated Image Pack Data::Slots frame encodes variant 0,
        // its offsets vector and a final byte vector.
        let config = bincode::config::standard().with_limit::<MAX_FRAME_RAW>();
        let ((variant, offsets, bytes), consumed): ((u32, Vec<u32>, &[u8]), usize) =
            bincode::borrow_decode_from_slice(&raw, config).map_err(|_| Errno::EIO)?;
        if variant != 0
            || consumed != raw.len()
            || offsets.len() < 2
            || offsets.len() > 1025
            || offsets.first() != Some(&0)
            || offsets.last().copied() != Some(bytes.len() as u32)
            || offsets.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return_errno!(Errno::EIO);
        }
        let payload = raw.len() - bytes.len();
        let digests = Mutex::new(vec![None; offsets.len() - 1]);
        Ok(Self {
            raw,
            payload,
            offsets,
            digests,
        })
    }
}

fn validate_frame_header(bytes: &[u8], decoded: usize) -> Result<()> {
    let Some((&descriptor, fields)) = bytes
        .strip_prefix(b"\x28\xb5\x2f\xfd")
        .and_then(<[_]>::split_first)
    else {
        return_errno!(Errno::EIO);
    };
    // Single-segment frames without a dictionary have a window equal to the content size.
    if descriptor & 0x23 != 0x20 {
        return_errno!(Errno::EIO);
    }
    let size_bytes = 1usize << (descriptor >> 6);
    let mut size = [0; 8];
    size[..size_bytes].copy_from_slice(fields.get(..size_bytes).ok_or(Errno::EIO)?);
    if u64::from_le_bytes(size) + if size_bytes == 2 { 256 } else { 0 } != decoded as u64 {
        return_errno!(Errno::EIO);
    }
    Ok(())
}

struct Record {
    bytes: [u8; RECORD_BYTES],
}

impl Record {
    fn word(&self, offset: usize) -> u32 {
        word(&self.bytes, offset)
    }

    fn wide(&self, offset: usize) -> u64 {
        u64::from_le_bytes(self.bytes[offset..offset + 8].try_into().unwrap())
    }

    fn type_(&self) -> Result<InodeType> {
        match self.word(20) & 0o170000 {
            0o040000 => Ok(InodeType::Dir),
            0o100000 => Ok(InodeType::File),
            0o120000 => Ok(InodeType::SymLink),
            _ => Err(Errno::EIO.into()),
        }
    }
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

impl ImageIndex {
    pub(super) fn mount(tag: &str) -> Result<Option<Self>> {
        if tag != TAG {
            return Ok(None);
        }
        let mut args = ostd::boot::boot_info()
            .kernel_cmdline
            .split_ascii_whitespace()
            .take_while(|arg| *arg != "--");
        let buffered_from_frames = !args.clone().any(|arg| arg == "pvisor_image_page_cache=1");
        let Some(len) = args.find_map(|arg| arg.strip_prefix("pvisor_image_index=")) else {
            return Ok(None);
        };
        let len = len.parse::<usize>().map_err(|_| Errno::EINVAL)?;
        if !(PAGE_SIZE..=MAX_BYTES).contains(&len) || !len.is_multiple_of(PAGE_SIZE) {
            return_errno!(Errno::EINVAL);
        }
        let memory = IoMem::acquire_with_cache_policy(GPA..GPA + len, CachePolicy::Writeback)?;
        let mut header = [0u8; 16];
        memory.read_bytes(0, &mut header)?;
        if &header[..8] != b"PVIMETA1" {
            return_errno!(Errno::EIO);
        }
        let nodes = word(&header, 8) as usize;
        let dirents = 16 + nodes * RECORD_BYTES;
        let strings = dirents + word(&header, 12) as usize * DIRENT_BYTES;
        if nodes == 0 || strings > len {
            return_errno!(Errno::EIO);
        }
        let image = Self {
            memory,
            nodes,
            dirents,
            strings,
            len,
            buffered_from_frames,
            frames: Mutex::new(LruCache::new(CACHED_FRAMES)),
        };
        if image.record(1)?.type_()? != InodeType::Dir {
            return_errno!(Errno::EIO);
        }
        Ok(Some(image))
    }

    pub(super) fn nodes(&self) -> usize {
        self.nodes
    }

    pub(super) fn read_packed_at(
        &self,
        id: u64,
        offset: usize,
        writer: &mut VmWriter,
    ) -> Result<Option<usize>> {
        if !self.buffered_from_frames {
            return Ok(None);
        }
        let Some(file) = self.packed_file(id)? else {
            return Ok(None);
        };
        let bytes = file.bytes().get(offset..).unwrap_or_default();
        match VmReader::from(bytes).to_fallible().read_fallible(writer) {
            Ok(n) | Err((_, n @ 1..)) => Ok(Some(n)),
            Err((err, _)) => Err(err.into()),
        }
    }

    pub(super) fn packed_file(&self, id: u64) -> Result<Option<PackedFile>> {
        let record = self.record(id)?;
        let descriptor = record.word(60) as usize;
        if descriptor == 0 {
            return Ok(None);
        }
        if record.type_()? != InodeType::File
            || descriptor < self.strings
            || descriptor + PACKED_FILE_BYTES > self.len
        {
            return_errno!(Errno::EIO);
        }
        let mut wire = [0; PACKED_FILE_BYTES];
        self.memory.read_bytes(descriptor, &mut wire)?;
        let offset = word(&wire, 0) as usize;
        let encoded = word(&wire, 4) as usize;
        let decoded = word(&wire, 8) as usize;
        let slot = word(&wire, 12) as usize;
        let count = word(&wire, 16) as usize;
        if offset < self.strings
            || offset + encoded > descriptor
            || !(1..=MAX_FRAME_ENCODED).contains(&encoded)
            || !(1..=MAX_FRAME_RAW).contains(&decoded)
            || slot >= count
            || count > 1024
        {
            return_errno!(Errno::EIO);
        }
        let cached = self.frames.lock().get(&offset).cloned();
        let frame = if let Some(cached) = cached {
            cached
        } else {
            let mut bytes = vec![0; encoded];
            self.memory.read_bytes(offset, &mut bytes)?;
            let frame = Arc::new(DecodedFrame::decode(&bytes, decoded)?);
            self.frames.lock().put(offset, frame.clone());
            frame
        };
        if frame.offsets.len() != count + 1 || frame.raw.len() != decoded {
            return_errno!(Errno::EIO);
        }
        let range = frame.payload + frame.offsets[slot] as usize
            ..frame.payload + frame.offsets[slot + 1] as usize;
        if range.len() as u64 != record.wide(0) {
            return_errno!(Errno::EIO);
        }
        let digest = {
            let mut digests = frame.digests.lock();
            *digests[slot].get_or_insert_with(|| Sha256::digest(&frame.raw[range.clone()]).into())
        };
        if digest[..] != wire[20..] {
            return_errno!(Errno::EIO);
        }
        Ok(Some(PackedFile { frame, range }))
    }

    fn record(&self, id: u64) -> Result<Record> {
        if id == 0 || id > self.nodes as u64 {
            return_errno!(Errno::EIO);
        }
        let mut bytes = [0u8; RECORD_BYTES];
        self.memory
            .read_bytes(16 + (id as usize - 1) * RECORD_BYTES, &mut bytes)?;
        Ok(Record { bytes })
    }

    fn directory(&self, id: u64) -> Result<Record> {
        let record = self.record(id)?;
        if record.type_()? != InodeType::Dir {
            return_errno!(Errno::ENOTDIR);
        }
        if record.word(40) as usize + record.word(44) as usize
            > (self.strings - self.dirents) / DIRENT_BYTES
        {
            return_errno!(Errno::EIO);
        }
        Ok(record)
    }

    fn string(&self, offset: u32, output: &mut [u8]) -> Result<()> {
        let offset = self.strings + offset as usize;
        if offset + output.len() > self.len {
            return_errno!(Errno::EIO);
        }
        self.memory.read_bytes(offset, output)?;
        Ok(())
    }

    fn entry<'a>(&self, slot: usize, name: &'a mut [u8; 255]) -> Result<(u64, &'a str)> {
        let mut bytes = [0u8; DIRENT_BYTES];
        self.memory
            .read_bytes(self.dirents + slot * DIRENT_BYTES, &mut bytes)?;
        let id = u64::from(word(&bytes, 0));
        let len = word(&bytes, 8) as usize;
        let output = name
            .get_mut(..len)
            .filter(|name| !name.is_empty())
            .ok_or(Errno::EIO)?;
        self.string(word(&bytes, 4), output)?;
        Ok((id, core::str::from_utf8(output).map_err(|_| Errno::EIO)?))
    }

    pub(super) fn lookup(&self, parent: u64, name: &str) -> Result<Option<u64>> {
        let dir = self.directory(parent)?;
        let mut first = dir.word(40) as usize;
        let mut end = first + dir.word(44) as usize;
        let mut scratch = [0u8; 255];
        while first < end {
            let middle = first + (end - first) / 2;
            let (id, candidate) = self.entry(middle, &mut scratch)?;
            match candidate.cmp(name) {
                core::cmp::Ordering::Less => first = middle + 1,
                core::cmp::Ordering::Greater => end = middle,
                core::cmp::Ordering::Equal => return Ok(Some(id)),
            }
        }
        Ok(None)
    }

    pub(super) fn metadata(&self, id: u64, device: DeviceId) -> Result<Metadata> {
        let record = self.record(id)?;
        let size = record.wide(0) as usize;
        let nanos = record.word(16);
        if nanos >= 1_000_000_000 {
            return_errno!(Errno::EIO);
        }
        let time = Duration::new(record.wide(8), nanos);
        Ok(Metadata {
            ino: id,
            size,
            optimal_block_size: PAGE_SIZE,
            nr_sectors_allocated: size.div_ceil(512),
            last_access_at: time,
            last_modify_at: time,
            last_meta_change_at: time,
            type_: record.type_()?,
            mode: InodeMode::from_bits_truncate(record.word(20) as _),
            nr_hard_links: record.word(32) as usize,
            uid: record.word(24).into(),
            gid: record.word(28).into(),
            container_dev_id: device,
            self_dev_id: None,
            birth_at: None,
        })
    }

    pub(super) fn symlink(&self, id: u64) -> Result<String> {
        let record = self.record(id)?;
        if record.type_()? != InodeType::SymLink || record.word(52) > 16384 {
            return_errno!(Errno::EIO);
        }
        let mut target = vec![0; record.word(52) as usize];
        self.string(record.word(48), &mut target)?;
        String::from_utf8(target).map_err(|_| Errno::EIO.into())
    }

    pub(super) fn readdir(
        &self,
        id: u64,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        let dir = self.directory(id)?;
        let mut scratch = [0u8; 255];
        let mut emitted = 0;
        for cookie in offset..2 + dir.word(44) as usize {
            let (ino, name, type_) = match cookie {
                0 => (id, ".", InodeType::Dir),
                1 => (u64::from(dir.word(36)), "..", InodeType::Dir),
                _ => {
                    let (id, name) =
                        self.entry(dir.word(40) as usize + cookie - 2, &mut scratch)?;
                    (id, name, self.record(id)?.type_()?)
                }
            };
            if let Err(error) = visitor.visit(name, ino, type_, cookie + 1) {
                return if emitted == 0 {
                    Err(error)
                } else {
                    Ok(emitted)
                };
            }
            emitted += 1;
        }
        Ok(emitted)
    }
}
