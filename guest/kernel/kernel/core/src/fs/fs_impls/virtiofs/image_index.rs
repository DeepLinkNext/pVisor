// SPDX-License-Identifier: MPL-2.0

//! Read-only metadata for a pinned Image Pack or an unpacked OCI lower.

use core::{ops::Range, time::Duration};

use super::clean_pages::CleanPages;
use crate::{
    fs::{
        file::{InodeMode, InodeType},
        utils::DirentVisitor,
        vfs::inode::Metadata,
    },
    prelude::*,
    vm::page_cache::Vmo,
};
use device_id::DeviceId;
use hashbrown::HashMap;
use ostd::{
    io::IoMem,
    mm::{CachePolicy, VmIo},
};

pub(super) const TAG: &str = "pvisor-root-lower";
const STAGE_TAG: &str = "pvisor-stage";
pub(super) const OBJECT_READ_HANDLE: u64 = u64::MAX;

const IMAGE_INDEX_OFFSET: usize = 2 << 20;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const RECORD_BYTES: usize = 64;
const DIRENT_BYTES: usize = 12;
const PACKED_FILE_BYTES: usize = 20;
const MAX_FRAME_RAW: usize = 64 * 1024 + 8192;
const MAX_FRAME_ENCODED: usize = MAX_FRAME_RAW + 4096;
const CACHED_FRAMES: usize = 32;
const ZSTD_FRAME: u32 = 1 << 31;

// Format emitted by pvisor/src/image/cache/direct/guest_image.rs.
pub(super) struct ImageIndex {
    memory: IoMem,
    unpacked_oci: bool,
    stage_inodes: bool,
    nodes: usize,
    dirents: usize,
    strings: usize,
    len: usize,
    frames: RwMutex<FrameCache>,
    clean: CleanPages<(Weak<Vmo>, CachedImagePage)>,
}

type FrameKey = (usize, usize, usize);
type FrameLoad = Mutex<Option<Result<Arc<DecodedFrame>>>>;

struct FrameCache {
    decoded: VecDeque<(FrameKey, Arc<DecodedFrame>)>,
    loading: HashMap<FrameKey, Arc<FrameLoad>>,
    input: Vec<u8>,
}

impl FrameCache {
    fn get(&self, key: FrameKey) -> Option<Arc<DecodedFrame>> {
        self.decoded
            .iter()
            .find(|(candidate, _)| *candidate == key)
            .map(|(_, frame)| frame.clone())
    }
}

pub(super) struct CachedImagePage {
    pub(super) index: usize,
    pub(super) paddr: usize,
}

pub(super) struct PackedDescriptor {
    offset: usize,
    encoded: usize,
    decoded: usize,
    slot: usize,
    count: usize,
}

#[derive(Default)]
struct DecodedFrame {
    raw: Vec<u8>,
    payload: usize,
    offsets: Vec<u32>,
    decoder: ruzstd::decoding::FrameDecoder,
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
    fn decode(&mut self, encoded: &[u8], decoded: usize) -> Result<()> {
        zstd_window_size(encoded)?;
        resize_buffer(&mut self.raw, decoded)?;
        if self
            .decoder
            .decode_all(encoded, &mut self.raw)
            .map_err(|_| Errno::EIO)?
            != decoded
        {
            return_errno!(Errno::EIO);
        }

        // An Image Pack Slots frame is a variant, a vector of offsets and a byte vector.
        let config = bincode::config::standard().with_limit::<MAX_FRAME_RAW>();
        let mut wire = self.raw.as_slice();
        let (variant, consumed) =
            bincode::decode_from_slice::<u32, _>(wire, config).map_err(|_| Errno::EIO)?;
        wire = &wire[consumed..];
        let (count, consumed) =
            bincode::decode_from_slice::<u64, _>(wire, config).map_err(|_| Errno::EIO)?;
        wire = &wire[consumed..];
        if variant != 0 || !(2..=1025).contains(&count) {
            return_errno!(Errno::EIO);
        }
        let count = count as usize;
        self.offsets.clear();
        self.offsets.try_reserve(count).map_err(|_| Errno::ENOMEM)?;
        for _ in 0..count {
            let (offset, consumed) =
                bincode::decode_from_slice::<u32, _>(wire, config).map_err(|_| Errno::EIO)?;
            self.offsets.push(offset);
            wire = &wire[consumed..];
        }
        let (bytes, consumed) =
            bincode::borrow_decode_from_slice::<&[u8], _>(wire, config).map_err(|_| Errno::EIO)?;
        if consumed != wire.len()
            || self.offsets.first() != Some(&0)
            || self.offsets.last().copied() != Some(bytes.len() as u32)
            || self.offsets.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return_errno!(Errno::EIO);
        }
        self.payload = self.raw.len() - bytes.len();
        Ok(())
    }
}

fn resize_buffer(buffer: &mut Vec<u8>, length: usize) -> Result<()> {
    buffer
        .try_reserve_exact(length.saturating_sub(buffer.len()))
        .map_err(|_| Errno::ENOMEM)?;
    buffer.resize(length, 0);
    Ok(())
}

struct Record {
    bytes: [u8; RECORD_BYTES],
    stage_inodes: bool,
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
            0o010000 if self.stage_inodes => Ok(InodeType::NamedPipe),
            0o140000 if self.stage_inodes => Ok(InodeType::Socket),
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

fn zstd_window_size(encoded: &[u8]) -> Result<usize> {
    let descriptor = *encoded.get(4).ok_or(Errno::EIO)?;
    if encoded.get(..4) != Some(&[0x28, 0xb5, 0x2f, 0xfd]) || descriptor & 0x18 != 0 {
        return_errno!(Errno::EIO);
    }

    let single_segment = descriptor & 0x20 != 0;
    let mut cursor = 5;
    let window = if single_segment {
        None
    } else {
        let descriptor = *encoded.get(cursor).ok_or(Errno::EIO)?;
        cursor += 1;
        let base = 1u64 << (10 + (descriptor >> 3));
        Some(base + (base / 8) * u64::from(descriptor & 7))
    };

    cursor += match descriptor & 3 {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    let content_size_bytes = match (descriptor >> 6, single_segment) {
        (0, false) => 0,
        (0, true) => 1,
        (1, _) => 2,
        (2, _) => 4,
        _ => 8,
    };
    let content_size = if content_size_bytes == 0 {
        None
    } else {
        let end = cursor.checked_add(content_size_bytes).ok_or(Errno::EIO)?;
        let bytes = encoded.get(cursor..end).ok_or(Errno::EIO)?;
        let mut value = [0u8; 8];
        value[..content_size_bytes].copy_from_slice(bytes);
        let value = u64::from_le_bytes(value) + u64::from(content_size_bytes == 2) * 256;
        Some(value)
    };
    let window = if single_segment {
        content_size.ok_or(Errno::EIO)?
    } else {
        window.ok_or(Errno::EIO)?
    };
    if window == 0 || window > MAX_FRAME_RAW as u64 {
        return_errno!(Errno::EIO);
    }
    Ok(window as usize)
}

impl ImageIndex {
    pub(super) fn mount(tag: &str) -> Result<Option<Self>> {
        if tag != TAG && tag != STAGE_TAG {
            return Ok(None);
        }
        let mut args = ostd::boot::boot_info()
            .kernel_cmdline
            .split_ascii_whitespace()
            .take_while(|arg| *arg != "--");
        let key = if tag == STAGE_TAG {
            "pvisor_stage_index="
        } else {
            "pvisor_image_index="
        };
        let Some(len) = args.find_map(|arg| arg.strip_prefix(key)) else {
            return Ok(None);
        };
        let len = len.parse::<usize>().map_err(|_| Errno::EINVAL)?;
        if !(PAGE_SIZE..=MAX_BYTES).contains(&len) || !len.is_multiple_of(PAGE_SIZE) {
            return_errno!(Errno::EINVAL);
        }
        let range = crate::device::wal_window_range(IMAGE_INDEX_OFFSET, len)?;
        let memory = IoMem::acquire_with_cache_policy(range, CachePolicy::Writeback)?;
        let mut header = [0u8; 16];
        memory.read_bytes(0, &mut header)?;
        let unpacked_oci = match &header[..8] {
            b"PVSTGIM1" if tag == STAGE_TAG => true,
            b"PVIMETA1" if tag == TAG => false,
            b"PVIOCIM1" => true,
            _ => return_errno!(Errno::EIO),
        };
        let nodes = word(&header, 8) as usize;
        let dirents = 16 + nodes * RECORD_BYTES;
        let strings = dirents + word(&header, 12) as usize * DIRENT_BYTES;
        if nodes == 0 || strings > len {
            return_errno!(Errno::EIO);
        }
        let mut decoded = VecDeque::new();
        decoded
            .try_reserve_exact(CACHED_FRAMES)
            .map_err(|_| Errno::ENOMEM)?;
        let image = Self {
            memory,
            unpacked_oci,
            stage_inodes: &header[..8] == b"PVSTGIM1",
            nodes,
            dirents,
            strings,
            len,
            frames: RwMutex::new(FrameCache {
                decoded,
                loading: HashMap::new(),
                input: Vec::new(),
            }),
            clean: CleanPages::new(),
        };
        if image.record(1)?.type_()? != InodeType::Dir {
            return_errno!(Errno::EIO);
        }
        Ok(Some(image))
    }

    pub(super) fn nodes(&self) -> usize {
        self.nodes
    }

    pub(super) fn unpacked_oci(&self) -> bool {
        self.unpacked_oci
    }

    pub(super) fn packed_descriptor(&self, id: u64) -> Result<Option<Box<PackedDescriptor>>> {
        let record = self.record(id)?;
        let descriptor = record.word(60) as usize;
        if descriptor == 0 {
            return Ok(None);
        }
        if self.unpacked_oci
            || record.type_()? != InodeType::File
            || descriptor < self.strings
            || descriptor + PACKED_FILE_BYTES > self.len
        {
            return_errno!(Errno::EIO);
        }
        let mut wire = [0; PACKED_FILE_BYTES];
        self.memory.read_bytes(descriptor, &mut wire)?;
        let offset = word(&wire, 0) as usize;
        let length = word(&wire, 4);
        if length & ZSTD_FRAME == 0 {
            return Ok(None);
        }
        let encoded = (length & !ZSTD_FRAME) as usize;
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
        let packed = Box::try_new(PackedDescriptor {
            offset,
            encoded,
            decoded,
            slot,
            count,
        })
        .map_err(|_| Errno::ENOMEM)?;
        Ok(Some(packed))
    }

    pub(super) fn remember_pages(
        &self,
        pages: impl ExactSizeIterator<Item = (Weak<Vmo>, CachedImagePage)>,
    ) -> Result<()> {
        self.clean.remember(pages, |(owner, page)| {
            owner
                .upgrade()
                .is_none_or(|vmo| vmo.reclaim_immutable_page(page.index, page.paddr))
        })
    }

    pub(super) fn packed_file(
        &self,
        descriptor: &PackedDescriptor,
        size: usize,
    ) -> Result<PackedFile> {
        let frame = self.decoded_frame(descriptor)?;
        if frame.offsets.len() != descriptor.count + 1 || frame.raw.len() != descriptor.decoded {
            return_errno!(Errno::EIO);
        }
        let slot = descriptor.slot;
        let range = frame.payload + frame.offsets[slot] as usize
            ..frame.payload + frame.offsets[slot + 1] as usize;
        if range.len() != size {
            return_errno!(Errno::EIO);
        }
        Ok(PackedFile { frame, range })
    }

    fn decoded_frame(&self, descriptor: &PackedDescriptor) -> Result<Arc<DecodedFrame>> {
        let key = (descriptor.offset, descriptor.encoded, descriptor.decoded);
        if let Some(frame) = self.frames.read().get(key) {
            return Ok(frame);
        }
        let load = {
            let mut frames = self.frames.write();
            if let Some(frame) = frames.get(key) {
                return Ok(frame);
            }
            if let Some(load) = frames.loading.get(&key) {
                load.clone()
            } else {
                frames.loading.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
                let load = Arc::try_new(Mutex::new(None)).map_err(|_| Errno::ENOMEM)?;
                frames.loading.insert(key, load.clone());
                load
            }
        };
        let mut result = load.lock();
        if let Some(result) = result.as_ref() {
            return result.clone();
        }
        let (mut input, reusable) = {
            let mut frames = self.frames.write();
            let recycled = (frames.decoded.len() == CACHED_FRAMES)
                .then(|| frames.decoded.pop_front().unwrap().1);
            (core::mem::take(&mut frames.input), recycled)
        };
        let decoded: Result<_> = (|| {
            resize_buffer(&mut input, descriptor.encoded)?;
            self.memory.read_bytes(descriptor.offset, &mut input)?;
            let mut frame = reusable
                .and_then(|frame| Arc::try_unwrap(frame).ok())
                .unwrap_or_default();
            frame.decode(&input, descriptor.decoded)?;
            Ok(Arc::try_new(frame).map_err(|_| Errno::ENOMEM)?)
        })();
        *result = Some(decoded.clone());
        let mut frames = self.frames.write();
        if input.capacity() > frames.input.capacity() {
            frames.input = input;
        }
        if let Ok(frame) = &decoded {
            if frames.decoded.len() == CACHED_FRAMES {
                frames.decoded.pop_front();
            }
            frames.decoded.push_back((key, frame.clone()));
        }
        frames.loading.remove(&key);
        decoded
    }

    fn record(&self, id: u64) -> Result<Record> {
        if id == 0 || id > self.nodes as u64 {
            return_errno!(Errno::EIO);
        }
        let mut bytes = [0u8; RECORD_BYTES];
        self.memory
            .read_bytes(16 + (id as usize - 1) * RECORD_BYTES, &mut bytes)?;
        Ok(Record {
            bytes,
            stage_inodes: self.stage_inodes,
        })
    }

    // PVSTGIM1 regular files use the symlink string slot for length-prefixed attributes.
    pub(super) fn read_xattr(
        &self,
        id: u64,
        name: Option<&str>,
        out: &mut VmWriter,
    ) -> Result<usize> {
        use super::wal_namespace::{FILE_XATTR_MAX, Namespace};
        if !self.stage_inodes {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let record = self.record(id)?;
        let mut len = 0;
        let copy = out.avail() != 0;
        if record.type_()? == InodeType::File {
            let mut pos = record.word(48);
            let end = pos.checked_add(record.word(52)).ok_or(Errno::EIO)?;
            if end as usize > self.len - self.strings {
                return_errno!(Errno::EIO);
            }
            while pos < end {
                let mut header = [0; 4];
                if end - pos < 4 {
                    return_errno!(Errno::EIO);
                }
                self.string(pos, &mut header)?;
                pos += 4;
                let key_len = u16::from_le_bytes([header[0], header[1]]) as usize;
                let size = u16::from_le_bytes([header[2], header[3]]) as usize;
                if key_len > 255 || size > FILE_XATTR_MAX || key_len + size > (end - pos) as usize {
                    return_errno!(Errno::EIO);
                }
                let mut key = [0; 256];
                self.string(pos, &mut key[..key_len])?;
                pos += key_len as u32;
                if !Namespace::supported_file_xattr(&key[..key_len]) {
                    return_errno!(Errno::EIO);
                }
                if let Some(name) = name {
                    if name.as_bytes() == &key[..key_len] {
                        if out.avail() != 0 {
                            if out.avail() < size {
                                return_errno!(Errno::ERANGE);
                            }
                            let mut value = Vec::new();
                            resize_buffer(&mut value, size)?;
                            self.string(pos, &mut value)?;
                            out.write_fallible(&mut VmReader::from(value.as_slice()))?;
                        }
                        return Ok(size);
                    }
                } else {
                    len += key_len + 1;
                    if copy {
                        if out.avail() < key_len + 1 {
                            return_errno!(Errno::ERANGE);
                        }
                        out.write_fallible(&mut VmReader::from(&key[..=key_len]))?;
                    }
                }
                pos += size as u32;
            }
        }
        if name.is_some() {
            return_errno!(Errno::ENODATA);
        }
        Ok(len)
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
        let type_ = record.type_()?;
        Ok(Metadata {
            ino: id,
            size,
            optimal_block_size: PAGE_SIZE,
            nr_sectors_allocated: if self.unpacked_oci {
                record.word(56) as usize
            } else if type_ == InodeType::File {
                size.div_ceil(4096) * 8
            } else {
                0
            },
            last_access_at: time,
            last_modify_at: time,
            last_meta_change_at: time,
            type_,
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

#[cfg(test)]
mod tests {
    use super::zstd_window_size;

    #[test]
    fn accepts_bounded_single_segment_and_windowed_frames() {
        assert_eq!(
            zstd_window_size(&[0x28, 0xb5, 0x2f, 0xfd, 0x20, 3]).unwrap(),
            3
        );
        assert_eq!(
            zstd_window_size(&[0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00]).unwrap(),
            1024
        );
    }

    #[test]
    fn rejects_invalid_or_unbounded_frame_headers_before_decode() {
        assert!(zstd_window_size(&[0x28, 0xb5, 0x2f, 0xfd, 0x20]).is_err());
        assert!(zstd_window_size(&[0, 0, 0, 0, 0x20, 3]).is_err());
        assert!(zstd_window_size(&[0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x38]).is_err());
    }
}
