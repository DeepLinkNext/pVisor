//! Optional RNGK metadata for hash-pinned, standalone Image Pack publications.
use super::*;
use crate::{
    docker::{CachedImage, Image},
    image::{
        cache::{CacheClient, portable, storage::Storage},
        oci::digest_hex,
    },
};
use anyhow::Context;
use pvisor_journal::api::{DurableFiles, Persistence};
use serde::{Deserialize, Serialize};

const KEY: &str = "guest-index-v1.zst";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    #[serde(flatten)]
    image: Image,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guest_index_v1: Option<Descriptor>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    sha256: String,
    bytes: usize,
    decoded_sha256: String,
    decoded_bytes: usize,
}

pub(crate) fn encode(image: Image, pool: &Path) -> anyhow::Result<Vec<u8>> {
    let guest_index_v1 = if portable::legacy_handle(&image.cache.handle) {
        None
    } else {
        generate(&image.cache.handle, pool)?
    };
    Ok(serde_json::to_vec(&Publication {
        image,
        guest_index_v1,
    })?)
}

fn generate(handle: &str, pool: &Path) -> anyhow::Result<Option<Descriptor>> {
    let temp = tempfile::tempdir()?;
    let mut source = RemoteFs::new(
        CacheClient::configured_pool(pool, true)?,
        handle.into(),
        temp.path().into(),
        None,
        false,
    )?;
    let local = source.client.local_image(handle)?;
    let Some(built) = build(&mut source, local.as_ref(), false, &Profile::default())? else {
        return Ok(None);
    };
    // The private object table and its local content references never leave the publisher.
    let mut bytes = vec![0; built.len];
    built.file.as_file().read_exact_at(&mut bytes, 0)?;
    objects(&bytes)?;
    let encoded = zstd::bulk::compress(&bytes, 3)?;
    if encoded.len() > MAX_BYTES {
        return Ok(None);
    }
    fs::write(pool.join(KEY), &encoded)?;
    Ok(Some(Descriptor {
        sha256: hash(&encoded),
        bytes: encoded.len(),
        decoded_sha256: hash(&bytes),
        decoded_bytes: bytes.len(),
    }))
}

fn pin_path(scratch: &Path, publication: &str) -> PathBuf {
    scratch.join(format!("guest-publication-{publication}.json"))
}

fn parse(template: &[u8]) -> anyhow::Result<Publication> {
    ensure!(
        template.len() <= portable::MAX_CONTROL,
        "oversized guest publication"
    );
    let publication: Publication = serde_json::from_slice(template)?;
    if let Some(index) = &publication.guest_index_v1 {
        digest_hex(&index.sha256)?;
        digest_hex(&index.decoded_sha256)?;
        ensure!(
            portable::immutable_handle(&publication.image.cache.handle)
                && !portable::legacy_handle(&publication.image.cache.handle)
                && (1..=MAX_BYTES).contains(&index.bytes)
                && (ALIGNMENT..=MAX_BYTES).contains(&index.decoded_bytes)
                && index.decoded_bytes.is_multiple_of(ALIGNMENT),
            "invalid published guest index descriptor"
        );
    }
    Ok(publication)
}

pub(crate) fn decode(template: &[u8], scratch: &Path) -> anyhow::Result<Image> {
    let publication = parse(template)?;
    if publication.guest_index_v1.is_some() {
        Persistence::atomic_write(&pin_path(scratch, &hash(template)[7..]), template, 0o600)?;
    }
    Ok(publication.image)
}

fn index_path(cache: &Path, digest: &str) -> anyhow::Result<PathBuf> {
    Ok(cache.join(format!("published-guest-v1-{}", digest_hex(digest)?)))
}

// Fetch on the host before the runner drops network access. A legacy or
// externally named root has no pinned extension and uses the local builder.
pub(crate) fn prepare(cached: &CachedImage, scratch: &Path) -> anyhow::Result<Option<String>> {
    let Some(address) = cached.repository.as_deref() else {
        return Ok(None);
    };
    let publication = address
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    if publication.len() != 64 || !publication.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let Some(template) =
        portable::read_local(&pin_path(scratch, publication), portable::MAX_CONTROL)?
    else {
        return Ok(None);
    };
    ensure!(
        &hash(&template)[7..] == publication,
        "guest publication identity mismatch"
    );
    let pin = parse(&template)?;
    ensure!(
        pin.image.cache.handle == cached.handle,
        "guest index revision mismatch"
    );
    let desc = pin
        .guest_index_v1
        .context("missing guest index descriptor")?;
    let cache = scratch.join("unused-block-cache");
    let path = index_path(&cache, &desc.decoded_sha256)?;
    if let Some(bytes) = portable::read_local(&path, MAX_BYTES)?
        && hash(&bytes) == desc.decoded_sha256
    {
        return Ok(Some(desc.decoded_sha256));
    }
    let locations: Vec<_> = cached
        .repository
        .iter()
        .chain(&cached.mirrors)
        .cloned()
        .collect();
    let encoded = Storage::mirrors(&locations)?.verified(KEY, None, desc.bytes, |bytes| {
        ensure!(
            bytes.len() == desc.bytes && hash(bytes) == desc.sha256,
            "guest index digest mismatch"
        );
        Ok(())
    })?;
    let bytes = zstd::bulk::decompress(&encoded, desc.decoded_bytes)?;
    ensure!(
        bytes.len() == desc.decoded_bytes && hash(&bytes) == desc.decoded_sha256,
        "invalid decoded guest index"
    );
    fs::create_dir_all(&cache)?;
    Persistence::atomic_write(&path, &bytes, 0o400)?;
    Ok(Some(desc.decoded_sha256))
}

pub(super) fn open(source: &RemoteFs, digest: &str) -> anyhow::Result<MappedImage> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(index_path(&source.cache, digest)?)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.mode() & 0o277 == 0 && meta.len() <= MAX_BYTES as u64,
        "invalid published index cache file"
    );
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_BYTES && hash(&bytes) == digest,
        "guest index changed"
    );
    let entries = objects(&bytes)?;
    file.rewind()?;
    Ok(mapped(source, file, bytes.len(), entries, None))
}

fn word(bytes: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

// Reconstruct relative paths from the same breadth-first records the guest sees.
// Never deserialize a publisher's private cache or use its inode numbers as keys.
fn objects(bytes: &[u8]) -> anyhow::Result<Vec<Option<Object>>> {
    ensure!(
        bytes.starts_with(MAGIC)
            && bytes.len() <= MAX_BYTES
            && bytes.len().is_multiple_of(ALIGNMENT),
        "invalid guest index header"
    );
    let count = word(bytes, 8);
    let slots = word(bytes, 12);
    ensure!(
        count > 0 && count <= (bytes.len() - 16) / RECORD_BYTES,
        "invalid guest record count"
    );
    let start = 16 + count * RECORD_BYTES;
    ensure!(
        slots <= (bytes.len() - start) / DIRENT_BYTES,
        "invalid guest index layout"
    );
    let strings = &bytes[start + slots * DIRENT_BYTES..];
    let mut paths = vec![Vec::<u8>::new()];
    let mut entries = Vec::with_capacity(count);
    let mut remaining = MAX_BYTES;
    let mut next = 0;
    for id in 1..=count {
        let record = &bytes[16 + (id - 1) * RECORD_BYTES..16 + id * RECORD_BYTES];
        let kind = word(record, 20) & 0o170000;
        ensure!(
            id <= paths.len()
                && word(record, 60) == 0
                && word(record, 16) < 1_000_000_000
                && (id != 1 || (kind == 0o040000 && word(record, 36) == 1)),
            "invalid guest index record"
        );
        let path = std::mem::take(&mut paths[id - 1]);
        if kind == 0o100000 {
            entries.push(Some(Object {
                inode: (1 << 63) | id as u64,
                size: u64::from_le_bytes(record[..8].try_into().unwrap()),
                path,
                content: None,
            }));
            continue;
        }
        entries.push(None);
        if kind == 0o120000 {
            let target = strings
                .get(word(record, 48)..)
                .and_then(|s| s.get(..word(record, 52)))
                .context("invalid guest symlink")?;
            ensure!(
                !target.contains(&0) && std::str::from_utf8(target).is_ok(),
                "invalid guest symlink target"
            );
            continue;
        }
        ensure!(
            kind == 0o040000 && word(record, 40) == next && word(record, 44) <= slots - next,
            "invalid guest directory"
        );
        let mut previous: &[u8] = &[];
        for _ in 0..word(record, 44) {
            let at = start + next * DIRENT_BYTES;
            next += 1;
            let child = word(bytes, at);
            let name = strings
                .get(word(bytes, at + 4)..)
                .and_then(|s| s.get(..word(bytes, at + 8)))
                .context("invalid guest name offset")?;
            ensure!(
                name > previous
                    && name.len() <= 255
                    && name != b"."
                    && name != b".."
                    && !name.contains(&0)
                    && !name.contains(&b'/')
                    && std::str::from_utf8(name).is_ok(),
                "invalid guest name"
            );
            previous = name;
            ensure!(
                child > 0 && child <= count && child <= paths.len() + 1,
                "invalid guest object ID"
            );
            let record = &bytes[16 + (child - 1) * RECORD_BYTES..16 + child * RECORD_BYTES];
            if child <= paths.len() {
                ensure!(
                    word(record, 20) & 0o170000 != 0o040000,
                    "guest directory alias"
                );
                continue;
            }
            ensure!(word(record, 36) == id, "invalid guest parent");
            let len = path.len() + usize::from(!path.is_empty()) + name.len();
            remaining = remaining
                .checked_sub(len)
                .context("guest paths exceed limit")?;
            let mut full = Vec::with_capacity(len);
            full.extend_from_slice(&path);
            if !path.is_empty() {
                full.push(b'/');
            }
            full.extend_from_slice(name);
            paths.push(full);
        }
    }
    ensure!(next == slots, "unreachable guest directory entries");
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0; ALIGNMENT];
        bytes[..8].copy_from_slice(MAGIC);
        let dir = 16 + 2 * RECORD_BYTES;
        for (offset, value) in [
            (8, 2u32),
            (12, 2),
            (16 + 20, 0o040755),
            (16 + 36, 1),
            (16 + 44, 2),
            (80 + 20, 0o100644),
            (80 + 36, 1),
            (dir, 2),
            (dir + 8, 1),
            (dir + 12, 2),
            (dir + 16, 1),
            (dir + 20, 1),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[dir + 24..dir + 26].copy_from_slice(b"ab");
        bytes
    }

    #[rstest::rstest]
    fn hardlinks_keep_the_first_path() {
        let entries = objects(&fixture()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].as_ref().unwrap().path, b"a");
    }

    #[rstest::rstest]
    #[case::bad_magic(0, 0)]
    #[case::overflow(8, u32::MAX)]
    #[case::truncated_directory(12, 1)]
    #[case::directory_cycle(144, 1)]
    #[case::missing_object(144, 3)]
    #[case::name_offset(148, u32::MAX)]
    #[case::wrong_parent(116, 2)]
    #[case::inline_payload(140, 1)]
    #[case::traversal(168,u32::from_le_bytes(*b".b\0\0"))]
    fn rejects_malformed_index(#[case] offset: usize, #[case] value: u32) {
        let mut bytes = fixture();
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(objects(&bytes).is_err());
    }
}
