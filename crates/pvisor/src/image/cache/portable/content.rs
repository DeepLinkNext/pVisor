//! Authenticated Image Pack slot frames and their bounded decoded cache.
use super::frames::{self, Digest, FrameRef};
use super::*;
use bincode::{Decode, Encode};
use std::sync::OnceLock;

pub(super) const SMALL_FILE_BYTES: u64 = 64 * 1024;
pub(super) const DATA_FRAME_BYTES: usize = 16 * 1024;
// One 64 KiB file must remain readable including its slot-table/codec overhead.
pub(super) const MAX_PACK_FRAME_RAW: usize = SMALL_FILE_BYTES as usize + 8192;

// The enum discriminant is part of the Image Pack V1 wire format.
#[derive(Encode, Decode)]
pub(super) enum Data {
    Slots { offsets: Vec<u32>, bytes: Vec<u8> },
}
pub(super) struct Cached {
    pub(super) value: Data,
    reference: FrameRef,
    /// Large-file reads can touch one slot many times; hash it once per frame load.
    verified_slots: Box<[OnceLock<Digest>]>,
}

/// The `Arc` keeps the decoded frame alive while the caller copies the range.
pub(super) struct Slot {
    frame: Arc<Cached>,
    start: usize,
    end: usize,
}
impl Slot {
    pub(super) fn frame(&self) -> &Arc<Cached> {
        &self.frame
    }

    pub(super) fn new(frame: Arc<Cached>, start: usize, end: usize) -> Self {
        Self { frame, start, end }
    }
}
impl std::ops::Deref for Slot {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        let Data::Slots { bytes, .. } = &self.frame.value;
        &bytes[self.start..self.end]
    }
}
pub(super) struct DataCache {
    entries: LruCache<String, Arc<Cached>>,
    bytes: usize,
}
impl DataCache {
    pub(super) fn new() -> Self {
        Self {
            entries: LruCache::new(NonZeroUsize::new(4096).unwrap()),
            bytes: 0,
        }
    }
    fn get(&mut self, key: &str, reference: &FrameRef) -> anyhow::Result<Option<Arc<Cached>>> {
        let Some(value) = self.entries.get(key) else {
            return Ok(None);
        };
        ensure!(
            &value.reference == reference,
            "inconsistent cached data frame reference"
        );
        Ok(Some(value.clone()))
    }
    fn pop_lru(&mut self) -> Option<(String, Arc<Cached>)> {
        let item = self.entries.pop_lru()?;
        self.bytes -= item.1.retained_bytes();
        Some(item)
    }
    fn put(&mut self, key: String, value: Arc<Cached>) {
        self.remove(&key);
        let bytes = value.retained_bytes();
        while self.bytes + bytes > 8 * 1024 * 1024 || self.entries.len() >= 4096 {
            if self.pop_lru().is_none() {
                return;
            }
        }
        self.bytes += bytes;
        self.entries.put(key, value);
    }
    fn remove(&mut self, key: &str) {
        if let Some(old) = self.entries.pop(key) {
            self.bytes -= old.retained_bytes();
        }
    }
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
impl Cached {
    fn new(value: Data, reference: FrameRef) -> anyhow::Result<Self> {
        let Data::Slots { offsets, bytes } = &value;
        validate_slots(reference.count, offsets, bytes)?;
        let slot_count = offsets.len() - 1;
        Ok(Self {
            value,
            reference,
            verified_slots: (0..slot_count).map(|_| OnceLock::new()).collect(),
        })
    }

    fn retained_bytes(&self) -> usize {
        let Data::Slots { offsets, bytes } = &self.value;
        std::mem::size_of::<Self>()
            + offsets.capacity() * 4
            + bytes.capacity()
            + std::mem::size_of_val(&*self.verified_slots)
    }

    pub(super) fn verify_slot(
        &self,
        slot: u32,
        digest: &Digest,
        value: &[u8],
    ) -> anyhow::Result<()> {
        let verified = self
            .verified_slots
            .get(slot as usize)
            .context("pack slot out of range")?;
        ensure!(
            verified.get_or_init(|| frames::digest(value)) == digest,
            "blob slot digest or length mismatch"
        );
        Ok(())
    }
}

impl PortableCache {
    pub(super) fn release_backed_frame(&self, object: &str, reference: &FrameRef, slot: &Slot) {
        let key = format!("{object}:{}", reference.offset);
        let mut cache = self.blobs.lock().unwrap();
        if cache
            .entries
            .peek(&key)
            .is_some_and(|frame| Arc::ptr_eq(frame, slot.frame()))
        {
            cache.remove(&key);
        }
    }

    pub(super) fn load_data_frame(
        &self,
        object: &str,
        object_bytes: u64,
        reference: &FrameRef,
        limit: usize,
    ) -> anyhow::Result<Arc<Cached>> {
        ensure!(
            object_bytes <= MAX_OBJECT as u64,
            "content blob exceeds limit"
        );
        frames::validate(reference, object_bytes, limit)?;
        let key = format!("{object}:{}", reference.offset);
        if let Some(value) = self.blobs.lock().unwrap().get(&key, reference)? {
            return Ok(value);
        }
        let owner = self.flights.acquire(&key)?;
        let _miss = owner.lock().unwrap();
        if let Some(value) = self.blobs.lock().unwrap().get(&key, reference)? {
            return Ok(value);
        }
        let local = self.local_objects.as_ref().map(|root| {
            root.join("frames")
                .join(crate::util::encode_hex(&reference.digest))
        });
        let valid = |bytes: &[u8]| {
            bytes.len() == reference.encoded as usize && frames::digest(bytes) == reference.digest
        };
        let encoded = if let Some(bytes) = local
            .as_ref()
            .map(|p| read_local(p, frames::MAX_FRAME_ENCODED))
            .transpose()?
            .flatten()
            .filter(|v| valid(v))
        {
            bytes
        } else {
            let bytes = self.storage.verified(
                object,
                Some(reference.offset..reference.offset + reference.encoded as u64),
                reference.encoded as usize,
                |bytes| {
                    ensure!(valid(bytes), "cache data digest mismatch");
                    Ok(())
                },
            )?;
            if let Some(path) = local {
                cache_local(&path, &bytes);
            }
            bytes
        };
        let value = frames::unpack_verified(reference, &encoded)?;
        let frame = Arc::new(Cached::new(value, reference.clone())?);
        self.blobs.lock().unwrap().put(key, frame.clone());
        Ok(frame)
    }
}

pub(super) fn validate_slots(count: u64, offsets: &[u32], bytes: &[u8]) -> anyhow::Result<()> {
    ensure!(
        count.checked_add(1) == Some(offsets.len() as u64)
            && offsets.first() == Some(&0)
            && offsets.last().copied().map(|v| v as usize) == Some(bytes.len())
            && offsets.windows(2).all(|w| w[0] < w[1]),
        "invalid slot offsets"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[rstest::rstest]
    fn slot_verification_preserves_cache_accounting() {
        let value = Data::Slots {
            offsets: vec![0, 1, 2],
            bytes: b"ab".to_vec(),
        };
        let (reference, _) = frames::compress(&value, 2).unwrap();
        let frame = Arc::new(Cached::new(value, reference).unwrap());
        let mut cache = DataCache::new();
        cache.put("frame".into(), frame.clone());
        let charge = cache.bytes;
        let first = frames::digest(b"a");
        let second = frames::digest(b"b");
        assert!(frame.verify_slot(0, &second, b"a").is_err());
        frame.verify_slot(0, &first, b"a").unwrap();
        frame.verify_slot(1, &second, b"b").unwrap();
        assert!(frame.verify_slot(1, &first, b"b").is_err());
        assert_eq!(charge, frame.retained_bytes());
        cache.put("frame".into(), frame);
        assert_eq!(cache.bytes, charge);
        cache.pop_lru().unwrap();
        assert_eq!(cache.bytes, 0);
    }
}
