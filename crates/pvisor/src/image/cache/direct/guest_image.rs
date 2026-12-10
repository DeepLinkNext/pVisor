use anyhow::ensure;
use bincode::{Decode, Encode};
use pvisor_overlay_core::{
    backend::{FileType, ImageObjects, MappedImage},
    profile::Profile,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use super::{ContentReader, RemoteFs, io_error};
use crate::image::cache::{
    backend::{ContentObject, GuestChild},
    portable::{ImageFrame, LocalImage, ObjectContent},
    protocol::hash,
};

// The guest reader is in fs/fs_impls/virtiofs/image_index.rs.
const MAGIC: &[u8; 8] = b"PVIMETA1";
const RECORD_BYTES: usize = 64;
const DIRENT_BYTES: usize = 12;
const ALIGNMENT: usize = 16 * 1024;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const PACKED_FILE_BYTES: usize = 52;
const LZ4_BLOCK: u32 = 1 << 31;

struct Objects {
    reader: Arc<ContentReader>,
    entries: Vec<Option<Object>>,
    cache: Option<PathBuf>,
    local: Option<LocalImage>,
}

#[derive(Decode, Encode)]
struct Object {
    inode: u64,
    size: u64,
    path: Vec<u8>,
    content: Option<ObjectContent>,
}

impl ImageObjects for Objects {
    fn read(&self, object: u64, offset: u64, size: u32, sink: &mut dyn Write) -> io::Result<usize> {
        let entry = usize::try_from(object)
            .ok()
            .and_then(|id| id.checked_sub(1))
            .and_then(|index| self.entries.get(index))
            .and_then(Option::as_ref)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))?;
        let cache = self
            .cache
            .as_ref()
            .map(|root| root.join(&hash(&entry.path)[7..]));
        self.reader
            .read_object(
                ContentObject {
                    inode: entry.inode,
                    size: entry.size,
                    path: &entry.path,
                    cache: cache.as_deref(),
                },
                offset,
                size,
                sink,
                self.local.as_ref().zip(entry.content.as_ref()),
            )
            .map_err(io_error)
    }
}

struct Record {
    parent: u32,
    start: u32,
    count: u32,
}

struct BuiltIndex {
    file: tempfile::NamedTempFile,
    len: usize,
    entries: Vec<Option<Object>>,
}

pub(super) fn open(source: &mut RemoteFs) -> anyhow::Result<Option<MappedImage>> {
    if !source.digest.starts_with("pvisor-image-pack:v1:") {
        return Ok(None);
    }

    // Local pools share the cache directory across all pack revisions.
    let revision = hash(source.digest.as_bytes());
    let local = source.client.local_image(&source.digest)?;
    let with_frames = local.is_some()
        && matches!(
            std::env::var("PVISOR_EXPERIMENTAL_IMAGE_BLOBS").as_deref(),
            Ok("1" | "pages")
        );
    let prefix = if with_frames {
        "guest-index-v3-blobs"
    } else {
        "guest-index-v2"
    };
    let path = source.cache.join(format!("{prefix}-{}", &revision[7..]));
    match open_cached(&path, source, local.as_ref()) {
        Ok(Some(image)) => return Ok(Some(image)),
        Ok(None) => {}
        Err(error) => crate::diagnostics::diagnostic(format_args!(
            "pVisor image: rebuilding invalid cached guest index: {error:#}"
        )),
    }
    let profile = Profile::from_env("image-index-build");
    let _generation = profile.span("generate");
    fs::create_dir_all(&source.cache)?;
    let Some(BuiltIndex { file, len, entries }) =
        build(source, local.as_ref(), with_frames, &profile)?
    else {
        return Ok(None);
    };
    let index = open_read_only(file.path())?;
    file.persist(path)?;
    profile.add("mapped_bytes", len as u64);
    Ok(Some(mapped(source, index, len, entries, local)))
}

fn open_read_only(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

fn open_cached(
    path: &Path,
    source: &RemoteFs,
    local: Option<&LocalImage>,
) -> anyhow::Result<Option<MappedImage>> {
    let mut index = match open_read_only(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = index.metadata()?;
    // SAFETY: geteuid has no parameters or memory preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_file() && metadata.uid() == uid && metadata.mode() & 0o277 == 0,
        "unsafe cached guest image index"
    );
    ensure!(
        metadata.len() >= ALIGNMENT as u64 + 8 && metadata.len() <= 2 * MAX_BYTES as u64 + 8,
        "invalid cached guest image index size"
    );
    let mut header = [0; 16];
    index.read_exact(&mut header)?;
    ensure!(&header[..8] == MAGIC, "invalid cached image index format");
    let count = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    index.seek(SeekFrom::End(-8))?;
    let mut len = [0; 8];
    index.read_exact(&mut len)?;
    let len = usize::try_from(u64::from_le_bytes(len))?;
    ensure!(
        (ALIGNMENT..=MAX_BYTES).contains(&len)
            && len.is_multiple_of(ALIGNMENT)
            && len as u64 + 8 < metadata.len()
            && count > 0
            && 16 + count * RECORD_BYTES <= len,
        "invalid cached image index layout"
    );
    index.seek(SeekFrom::Start(len as u64))?;
    let mut table = Vec::new();
    (&mut index)
        .take(metadata.len() - len as u64 - 8)
        .read_to_end(&mut table)?;
    let config = bincode::config::standard().with_limit::<MAX_BYTES>();
    let ((revision, entries), consumed): ((String, Vec<Option<Object>>), _) =
        bincode::decode_from_slice(&table, config)?;
    ensure!(
        revision == source.digest
            && entries.len() == count
            && consumed == table.len()
            && entries
                .iter()
                .flatten()
                .all(|entry| entry.content.is_some() == local.is_some()),
        "invalid image object table"
    );
    Ok(Some(mapped(source, index, len, entries, local.cloned())))
}

fn mapped(
    source: &RemoteFs,
    index: File,
    len: usize,
    entries: Vec<Option<Object>>,
    local: Option<LocalImage>,
) -> MappedImage {
    MappedImage {
        index: Arc::new(index),
        len,
        objects: Arc::new(Objects {
            reader: source.reader.clone(),
            entries,
            cache: local.is_none().then(|| source.cache.clone()),
            local,
        }),
    }
}

fn build(
    source: &mut RemoteFs,
    local: Option<&LocalImage>,
    with_frames: bool,
    profile: &Profile,
) -> anyhow::Result<Option<BuiltIndex>> {
    let mut nodes = vec![(source.node(1)?.clone(), None)];
    let mut records = vec![Record {
        parent: 1,
        start: 0,
        count: 0,
    }];
    let mut aliases = HashMap::from([(nodes[0].0.object_id, 1u32)]);
    let mut dirents = Vec::new();
    let mut strings = Vec::new();
    let mut position = 0;
    while position < nodes.len() {
        let node = &nodes[position].0;
        if node.attr.kind == FileType::Directory {
            let available = (MAX_BYTES - dirents.len()) / DIRENT_BYTES;
            let Some(mut children) = source.guest_children(node, available, local)? else {
                return Ok(None);
            };
            children
                .sort_unstable_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
            records[position].start = u32::try_from(dirents.len() / DIRENT_BYTES)?;
            records[position].count = u32::try_from(children.len())?;
            for GuestChild {
                name,
                node: child,
                content,
            } in children
            {
                let name = name.as_bytes();
                if name.len() > 255
                    || std::str::from_utf8(name).is_err()
                    || !matches!(
                        child.attr.kind,
                        FileType::Directory | FileType::RegularFile | FileType::Symlink
                    )
                {
                    return Ok(None);
                }
                let id = if let Some(id) = aliases.get(&child.object_id) {
                    if child.attr.kind == FileType::Directory {
                        return Ok(None);
                    }
                    *id
                } else {
                    let id = u32::try_from(nodes.len() + 1)?;
                    aliases.insert(child.object_id, id);
                    nodes.push((child, content));
                    records.push(Record {
                        parent: u32::try_from(position + 1)?,
                        start: 0,
                        count: 0,
                    });
                    id
                };
                dirents.extend_from_slice(&id.to_le_bytes());
                dirents.extend_from_slice(&u32::try_from(strings.len())?.to_le_bytes());
                dirents.extend_from_slice(&u32::try_from(name.len())?.to_le_bytes());
                strings.extend_from_slice(name);
            }
        }
        if 16 + nodes.len() * RECORD_BYTES + dirents.len() + strings.len() > MAX_BYTES {
            return Ok(None);
        }
        position += 1;
    }

    let mut file = tempfile::NamedTempFile::new_in(&source.cache)?;
    let len = {
        let mut writer = io::BufWriter::new(file.as_file_mut());
        writer.write_all(MAGIC)?;
        writer.write_all(&u32::try_from(nodes.len())?.to_le_bytes())?;
        writer.write_all(&u32::try_from(dirents.len() / DIRENT_BYTES)?.to_le_bytes())?;
        for ((node, _), record) in nodes.iter().zip(records) {
            let attr = &node.attr;
            let Ok(time) = attr.mtime.duration_since(UNIX_EPOCH) else {
                return Ok(None);
            };
            let (link_offset, link_len) = match node.target.as_deref() {
                Some(target) if std::str::from_utf8(target).is_ok() => {
                    let offset = u32::try_from(strings.len())?;
                    strings.extend_from_slice(target);
                    (offset, u32::try_from(target.len())?)
                }
                Some(_) => return Ok(None),
                None => (0, 0),
            };
            writer.write_all(&attr.size.to_le_bytes())?;
            writer.write_all(&time.as_secs().to_le_bytes())?;
            for value in [
                time.subsec_nanos(),
                attr.kind.mode() | u32::from(attr.perm),
                attr.uid,
                attr.gid,
                attr.nlink,
                record.parent,
                record.start,
                record.count,
                link_offset,
                link_len,
                attr.rdev,
                0,
            ] {
                writer.write_all(&value.to_le_bytes())?;
            }
        }
        writer.write_all(&dirents)?;
        writer.write_all(&strings)?;
        writer.flush()?;
        (16 + nodes.len() * RECORD_BYTES + dirents.len() + strings.len())
            .next_multiple_of(ALIGNMENT)
    };
    if len > MAX_BYTES {
        return Ok(None);
    }
    let entries: Vec<_> = nodes
        .into_iter()
        .map(|(node, content)| {
            (node.attr.kind == FileType::RegularFile).then_some(Object {
                inode: node.attr.ino,
                size: node.attr.size,
                path: node.path,
                content,
            })
        })
        .collect();
    let table = bincode::encode_to_vec((&source.digest, &entries), bincode::config::standard())?;
    if table.len() > MAX_BYTES {
        return Ok(None);
    }
    let len = if with_frames {
        let _frames = profile.span("pack_frames");
        append_packed_frames(file.as_file_mut(), len, source, &entries, profile)?
    } else {
        len
    };
    file.as_file_mut().seek(SeekFrom::Start(len as u64))?;
    file.write_all(&table)?;
    file.write_all(&(len as u64).to_le_bytes())?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o400))?;
    file.as_file().sync_all()?;
    Ok(Some(BuiltIndex { file, len, entries }))
}

struct PackedFile {
    record: usize,
    slot: u32,
    digest: [u8; 32],
}

fn append_packed_frames(
    file: &mut File,
    mut cursor: usize,
    source: &RemoteFs,
    entries: &[Option<Object>],
    profile: &Profile,
) -> anyhow::Result<usize> {
    let mut frames = BTreeMap::<[u8; 32], (ImageFrame, Vec<PackedFile>)>::new();
    for (record, object) in entries.iter().enumerate() {
        let Some(object) = object.as_ref().filter(|o| (1..=65536).contains(&o.size)) else {
            continue;
        };
        let Some((frame, slot, digest)) = object
            .content
            .as_ref()
            .and_then(ObjectContent::packed_frame)
        else {
            continue;
        };
        let (key, encoded, decoded, count) = frame.descriptor();
        let key = *key;
        ensure!(u64::from(slot) < count, "invalid packed image file slot");
        let (existing, files) = frames.entry(key).or_insert_with(|| (frame, Vec::new()));
        ensure!(
            existing.descriptor() == (&key, encoded, decoded, count),
            "inconsistent packed frame references"
        );
        files.push(PackedFile {
            record,
            slot,
            digest,
        });
    }
    file.seek(SeekFrom::Start(cursor as u64))?;
    let mut decoder = zstd::bulk::Decompressor::new()?;
    let mut raw = Vec::new();
    let mut block = Vec::new();
    for (frame, files) in frames.into_values() {
        let (_, encoded, decoded, count) = frame.descriptor();
        // Every slot must belong to the selected revision before exposing the frame.
        let slots = files.iter().map(|file| file.slot).collect::<BTreeSet<_>>();
        if slots.len() as u64 != count {
            continue;
        }
        let compressed = source.client.image_frame_bytes(&frame)?;
        ensure!(
            compressed.len() == encoded as usize,
            "incorrect Image Pack frame size"
        );
        let bytes = {
            let _transcode = profile.span("transcode_frames");
            raw.resize(decoded as usize, 0);
            ensure!(
                decoder.decompress_to_buffer(&compressed, raw.as_mut_slice())? == raw.len(),
                "incorrect decoded Image Pack frame size"
            );
            block.resize(lz4_flex::block::get_maximum_output_size(raw.len()), 0);
            lz4_flex::block::compress_into(&raw, &mut block)?
        };
        let next = cursor + bytes + files.len() * PACKED_FILE_BYTES;
        if next > MAX_BYTES {
            continue;
        }
        file.write_all(&block[..bytes])?;
        let frame_offset = cursor as u32;
        cursor += bytes;
        let block_length = u32::try_from(bytes)? | LZ4_BLOCK;
        for entry in files {
            // Byte 60 of each metadata record is reserved for this descriptor.
            let record_field = 16 + entry.record * RECORD_BYTES + 60;
            file.write_all_at(&(cursor as u32).to_le_bytes(), record_field as u64)?;
            for value in [
                frame_offset,
                block_length,
                decoded,
                entry.slot,
                count as u32,
            ] {
                file.write_all(&value.to_le_bytes())?;
            }
            file.write_all(&entry.digest)?;
            cursor += PACKED_FILE_BYTES;
        }
    }
    Ok(cursor.next_multiple_of(ALIGNMENT))
}
