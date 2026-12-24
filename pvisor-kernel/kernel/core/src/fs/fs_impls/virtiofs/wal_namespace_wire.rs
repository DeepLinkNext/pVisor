//! Bounded, application-independent namespace transaction frames.

extern crate alloc;

use super::{CHUNK_BYTES, Error, Namespace, Operation, Outcome, Record};
use alloc::vec::Vec;

const MAGIC: &[u8; 4] = b"GWN3";
const SEAL: &[u8; 8] = b"COMMIT01";
const HEADER: usize = 32;
const FOOTER: usize = 16;
pub const PRIVATE_DATA_PAYLOAD_OFFSET: usize = HEADER + 1;
pub const WRITE_PAYLOAD_OFFSET: usize = PRIVATE_DATA_PAYLOAD_OFFSET + 8 + 8;
const DATA_OVERHEAD: usize = WRITE_PAYLOAD_OFFSET + FOOTER;
const WRITE: u8 = 4;
const SOCKET: u8 = 20;
const FIFO: u8 = 21;
const FILE_XATTR: u8 = 22;
pub const MAX_FRAME: usize = DATA_OVERHEAD + CHUNK_BYTES;

#[derive(Debug, Eq, PartialEq)]
pub enum WireError {
    State(Error),
    Truncated,
    Invalid,
    Capacity,
}

impl From<Error> for WireError {
    fn from(error: Error) -> Self {
        Self::State(error)
    }
}

/// Guest admission and append. Its byte limit includes framing, not just names.
pub struct Writer {
    view: Namespace,
    bytes: Vec<u8>,
    capacity: usize,
}

impl Writer {
    pub fn new(view: Namespace, capacity: usize) -> Self {
        Self {
            view,
            bytes: Vec::new(),
            capacity,
        }
    }

    #[cfg(target_os = "none")]
    pub(in super::super) fn take_unlinked_xattrs(
        &mut self,
        object: u64,
    ) -> Option<super::FileXattrs> {
        self.view.file_xattrs.remove(&object)
    }

    pub fn view(&self) -> &Namespace {
        &self.view
    }

    /// Streamed frames are already owned by the journal. Reuse the last
    /// payload only after its page-cache update has consumed it.
    pub fn recycle_stream_payload(&mut self) -> Vec<u8> {
        match self.view.drain_records().next_back().map(|r| r.operation) {
            Some(Operation::Write { data, .. } | Operation::PrivateData { data }) => data,
            _ => Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[cfg(test)]
    pub fn commit(&mut self, operation: Operation) -> Result<Outcome, WireError> {
        self.append(operation, |_| Ok(()))
    }

    /// Transfer one complete frame to an append-only owner before applying it.
    pub fn commit_stream<E: From<WireError>>(
        &mut self,
        operation: Operation,
        stage: impl FnOnce(&[u8]) -> Result<(), E>,
    ) -> Result<Outcome, E> {
        drop(self.view.drain_records());
        self.bytes.clear();
        self.append(operation, stage)
    }

    /// Admit the internal rename and the destination directory time restoration
    /// together. Neither frame may reach a sync boundary on its own.
    pub(in super::super) fn commit_copy_up<E: From<WireError>>(
        &mut self,
        operation: Operation,
        atime: core::time::Duration,
        mtime: core::time::Duration,
        stage: impl FnOnce(&[u8]) -> Result<(), E>,
    ) -> Result<Outcome, E> {
        let Operation::Rename {
            to_directory,
            whiteout: None,
            ..
        } = &operation
        else {
            return Err(WireError::Invalid.into());
        };
        let restore = Operation::SetTimes {
            object: to_directory.checked_sub(1).ok_or(WireError::Invalid)?,
            atime,
            mtime,
        };
        let outcome = self.view.outcome(&operation).map_err(WireError::from)?;
        if !matches!(outcome, Outcome::Renamed { replaced: None, .. }) {
            return Err(WireError::Invalid.into());
        }
        let restored = self.view.outcome(&restore).map_err(WireError::from)?;
        drop(self.view.drain_records());
        self.bytes.clear();
        self.view.reserve(2).map_err(WireError::from)?;
        let rename = Record {
            baseline: self.view.baseline,
            generation: self.view.generation,
            sequence: self.view.record_count(),
            operation,
            outcome,
        };
        let times = Record {
            sequence: rename.sequence + 1,
            operation: restore,
            outcome: restored,
            ..rename
        };
        let result = encode(&rename, &mut self.bytes, self.capacity)
            .and_then(|()| encode(&times, &mut self.bytes, self.capacity))
            .map_err(E::from)
            .and_then(|()| stage(&self.bytes));
        if let Err(error) = result {
            self.bytes.clear();
            return Err(error);
        }
        self.view.apply_reserved(rename);
        self.view.apply_reserved(times);
        Ok(outcome)
    }

    fn append<E: From<WireError>>(
        &mut self,
        operation: Operation,
        before_apply: impl FnOnce(&[u8]) -> Result<(), E>,
    ) -> Result<Outcome, E> {
        let outcome = self.view.outcome(&operation).map_err(WireError::from)?;
        if outcome == Outcome::NoChange {
            return Ok(outcome);
        }
        let record = Record {
            baseline: self.view.baseline,
            generation: self.view.generation,
            sequence: self.view.record_count(),
            operation,
            outcome,
        };
        let start = self.bytes.len();
        self.view.reserve(1).map_err(WireError::from)?;
        let result = encode(&record, &mut self.bytes, self.capacity)
            .map_err(E::from)
            .and_then(|()| before_apply(&self.bytes[start..]));
        if let Err(error) = result {
            self.bytes.truncate(start);
            return Err(error);
        }
        self.view.apply_reserved(record);
        Ok(outcome)
    }
}

/// Consumer of the producer's published prefix, not of an in-progress tail.
/// Each frame is atomic. If a later frame is invalid, the preceding validated
/// frames remain in the view and `cursor` stays at the rejected frame.
pub fn replay_prefix(
    view: &mut Namespace,
    prefix: &[u8],
    cursor: &mut usize,
) -> Result<(), WireError> {
    if *cursor > prefix.len() {
        return Err(WireError::Truncated);
    }
    while *cursor < prefix.len() {
        let (record, length) = decode(&prefix[*cursor..], true)?;
        view.replay(record)?;
        *cursor += length;
    }
    Ok(())
}

/// Apply a frame from the host's immutable, previously accepted prefix.
/// Each replica still checks the wire structure and namespace transition.
#[cfg(not(target_os = "none"))]
pub(in super::super) fn replay_verified_frame(
    view: &mut Namespace,
    frame: &[u8],
) -> Result<(), WireError> {
    let (record, length) = decode(frame, false)?;
    if length != frame.len() {
        return Err(WireError::Invalid);
    }
    view.replay(record)?;
    Ok(())
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

/// Replace only an entire, still-private WRITE frame. Identity, sequence,
/// length and namespace effect remain unchanged.
pub(in super::super) fn replace_write(
    frame: &mut [u8],
    object: u64,
    offset: u64,
    data: &[u8],
) -> bool {
    if data.is_empty()
        || data.len() > CHUNK_BYTES
        || frame.len() != DATA_OVERHEAD + data.len()
        || frame[HEADER] != WRITE
        || frame[HEADER + 1..HEADER + 9] != object.to_le_bytes()
        || frame[HEADER + 9..WRITE_PAYLOAD_OFFSET] != offset.to_le_bytes()
    {
        return false;
    }
    let (body, footer) = frame.split_at_mut(frame.len() - FOOTER);
    body[WRITE_PAYLOAD_OFFSET..].copy_from_slice(data);
    footer[SEAL.len()..].copy_from_slice(&checksum(body).to_le_bytes());
    true
}

fn put_key(bytes: &mut Vec<u8>, directory: u64, name: &[u8]) -> Result<(), WireError> {
    let length = u8::try_from(name.len()).map_err(|_| WireError::Invalid)?;
    bytes.extend(directory.to_le_bytes());
    bytes.push(length);
    bytes.extend_from_slice(name);
    Ok(())
}

fn encode(record: &Record, bytes: &mut Vec<u8>, capacity: usize) -> Result<(), WireError> {
    let payload = match &record.operation {
        Operation::FileXattr { name, value, .. }
        | Operation::DirectoryXattr { name, value, .. } => {
            10 + name.len() + value.as_ref().map_or(0, Vec::len)
        }
        Operation::Exchange { from, to, .. } => 34 + from.len() + to.len(),
        Operation::Create { name, owner, .. } | Operation::Mkdir { name, owner, .. } => {
            9 + name.len() + 8 + 2 + 8 * usize::from(owner.is_some())
        }
        Operation::Whiteout { name, .. } => 9 + name.len() + 8,
        Operation::Socket { name, .. } | Operation::Fifo { name, .. } => 9 + name.len() + 8 + 2 + 8,
        Operation::SetAttrs { .. } => 18,
        Operation::SetTimes { .. } => 32,
        Operation::Symlink { name, target, .. } => 9 + name.len() + 16 + target.len(),
        Operation::Link { name, .. } => 9 + name.len() + 8,
        Operation::Chmod { .. } => 10,
        Operation::Unlink { name, .. } | Operation::Rmdir { name, .. } => 9 + name.len() + 8,
        Operation::Rename {
            from, to, whiteout, ..
        } => {
            let Outcome::Renamed { replaced, .. } = record.outcome else {
                return Err(WireError::Invalid);
            };
            9 + from.len()
                + 9
                + to.len()
                + 1
                + 8
                + 1
                + 8 * usize::from(replaced.is_some())
                + 8 * usize::from(whiteout.is_some())
        }
        Operation::Write { data, .. } => 16 + data.len(),
        Operation::Resize { .. } => 16,
        Operation::PrivateData { data } => data.len(),
    };
    let length = HEADER + 1 + payload + FOOTER;
    let start = bytes.len();
    if length > capacity.saturating_sub(start) {
        return Err(WireError::Capacity);
    }
    bytes.try_reserve(length).map_err(|_| WireError::Capacity)?;
    bytes.extend_from_slice(MAGIC);
    bytes.extend((length as u32).to_le_bytes());
    bytes.extend(record.baseline.to_le_bytes());
    bytes.extend(record.generation.to_le_bytes());
    let sequence = u64::try_from(record.sequence).map_err(|_| WireError::Invalid)?;
    bytes.extend(sequence.to_le_bytes());
    match (&record.operation, record.outcome) {
        (
            Operation::FileXattr {
                object: directory,
                name,
                value,
            }
            | Operation::DirectoryXattr {
                directory,
                name,
                value,
            },
            Outcome::Data,
        ) => {
            bytes.push(if matches!(record.operation, Operation::FileXattr { .. }) {
                FILE_XATTR
            } else {
                15
            });
            put_key(bytes, *directory, name)?;
            bytes.push(u8::from(value.is_some()));
            if let Some(data) = value {
                bytes.extend_from_slice(data);
            }
        }
        (
            Operation::Exchange {
                from_directory,
                from,
                to_directory,
                to,
            },
            Outcome::Renamed {
                object,
                replaced: Some(other),
            },
        ) => {
            bytes.push(16);
            put_key(bytes, *from_directory, from)?;
            put_key(bytes, *to_directory, to)?;
            bytes.extend(object.to_le_bytes());
            bytes.extend(other.to_le_bytes());
        }
        (
            Operation::Socket {
                directory,
                name,
                mode,
                owner,
            }
            | Operation::Fifo {
                directory,
                name,
                mode,
                owner,
            },
            Outcome::Created(object),
        ) => {
            bytes.push(if matches!(record.operation, Operation::Fifo { .. }) {
                FIFO
            } else {
                SOCKET
            });
            put_key(bytes, *directory, name)?;
            bytes.extend(object.to_le_bytes());
            bytes.extend(mode.to_le_bytes());
            bytes.extend(owner.0.to_le_bytes());
            bytes.extend(owner.1.to_le_bytes());
        }
        (Operation::Whiteout { directory, name }, Outcome::Created(object)) => {
            bytes.push(14);
            put_key(bytes, *directory, name)?;
            bytes.extend(object.to_le_bytes());
        }
        (
            Operation::Create {
                directory,
                name,
                mode,
                owner,
            }
            | Operation::Mkdir {
                directory,
                name,
                mode,
                owner,
            },
            Outcome::Created(object),
        ) => {
            bytes.push(
                match (matches!(record.operation, Operation::Mkdir { .. }), owner) {
                    (false, None) => 1,
                    (true, None) => 6,
                    (false, Some(_)) => 12,
                    (true, Some(_)) => 13,
                },
            );
            put_key(bytes, *directory, name)?;
            bytes.extend(object.to_le_bytes());
            bytes.extend(mode.to_le_bytes());
            if let Some((uid, gid)) = owner {
                bytes.extend(uid.to_le_bytes());
                bytes.extend(gid.to_le_bytes());
            }
        }
        (
            Operation::Unlink { directory, name } | Operation::Rmdir { directory, name },
            Outcome::Unlinked(object),
        ) => {
            bytes.push(if matches!(record.operation, Operation::Rmdir { .. }) {
                7
            } else {
                2
            });
            put_key(bytes, *directory, name)?;
            bytes.extend(object.to_le_bytes());
        }
        (
            Operation::Rename {
                from_directory,
                from,
                to_directory,
                to,
                replace,
                whiteout,
            },
            Outcome::Renamed { object, replaced },
        ) => {
            bytes.push(if whiteout.is_some() { 19 } else { 3 });
            put_key(bytes, *from_directory, from)?;
            put_key(bytes, *to_directory, to)?;
            bytes.push(u8::from(*replace));
            bytes.extend(object.to_le_bytes());
            bytes.push(u8::from(replaced.is_some()));
            if let Some(object) = replaced {
                bytes.extend(object.to_le_bytes());
            }
            if let Some(id) = whiteout {
                bytes.extend(id.to_le_bytes());
            }
        }
        (
            Operation::Write {
                object,
                offset,
                data,
            },
            Outcome::Data,
        ) => {
            bytes.push(WRITE);
            bytes.extend(object.to_le_bytes());
            bytes.extend(offset.to_le_bytes());
            bytes.extend_from_slice(data);
        }
        (
            Operation::Symlink {
                directory,
                name,
                target,
                owner,
            },
            Outcome::Created(object),
        ) => {
            bytes.push(9);
            put_key(bytes, *directory, name)?;
            bytes.extend(object.to_le_bytes());
            bytes.extend(owner.0.to_le_bytes());
            bytes.extend(owner.1.to_le_bytes());
            bytes.extend_from_slice(target.as_bytes());
        }
        (
            Operation::Link {
                directory,
                name,
                object,
            },
            Outcome::Data,
        ) => {
            bytes.push(10);
            put_key(bytes, *directory, name)?;
            bytes.extend(object.to_le_bytes());
        }
        (
            Operation::SetAttrs {
                object,
                uid,
                gid,
                mode,
            },
            Outcome::Data,
        ) => {
            bytes.push(11);
            bytes.extend(object.to_le_bytes());
            bytes.extend(uid.to_le_bytes());
            bytes.extend(gid.to_le_bytes());
            bytes.extend(mode.to_le_bytes());
        }
        (
            Operation::SetTimes {
                object,
                atime,
                mtime,
            },
            Outcome::Data,
        ) => {
            bytes.push(18);
            bytes.extend(object.to_le_bytes());
            for time in [atime, mtime] {
                bytes.extend(time.as_secs().to_le_bytes());
                bytes.extend(time.subsec_nanos().to_le_bytes());
            }
        }
        (Operation::Chmod { object, mode }, Outcome::Data) => {
            bytes.push(8);
            bytes.extend(object.to_le_bytes());
            bytes.extend(mode.to_le_bytes());
        }
        (Operation::Resize { object, size }, Outcome::Data) => {
            bytes.push(5);
            bytes.extend(object.to_le_bytes());
            bytes.extend(size.to_le_bytes());
        }
        (Operation::PrivateData { data }, Outcome::Data) => {
            bytes.push(17);
            bytes.extend_from_slice(data);
        }
        _ => return Err(WireError::Invalid),
    }
    debug_assert_eq!(bytes.len() - start + FOOTER, length);
    let checksum = checksum(&bytes[start..]);
    bytes.extend_from_slice(SEAL);
    bytes.extend(checksum.to_le_bytes());
    Ok(())
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8], WireError> {
    let (part, rest) = bytes.split_at_checked(len).ok_or(WireError::Invalid)?;
    *bytes = rest;
    Ok(part)
}

fn id(bytes: &mut &[u8]) -> Result<u32, WireError> {
    Ok(u32::from_le_bytes(take(bytes, 4)?.try_into().unwrap()))
}

fn word(bytes: &mut &[u8]) -> Result<u64, WireError> {
    Ok(u64::from_le_bytes(take(bytes, 8)?.try_into().unwrap()))
}

fn flag(bytes: &mut &[u8]) -> Result<bool, WireError> {
    match take(bytes, 1)?[0] {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(WireError::Invalid),
    }
}

fn key(bytes: &mut &[u8]) -> Result<(u64, Vec<u8>), WireError> {
    let directory = word(bytes)?;
    let length = take(bytes, 1)?[0] as usize;
    Ok((directory, take(bytes, length)?.to_vec()))
}

fn timestamp(data: &mut &[u8]) -> Result<core::time::Duration, WireError> {
    let secs = word(data)?;
    let nanos = id(data)?;
    if nanos >= 1_000_000_000 {
        return Err(WireError::Invalid);
    }
    Ok(core::time::Duration::new(secs, nanos))
}

fn decode(bytes: &[u8], verify_checksum: bool) -> Result<(Record, usize), WireError> {
    let header = bytes.get(..HEADER).ok_or(WireError::Truncated)?;
    if &header[..4] != MAGIC {
        return Err(WireError::Invalid);
    }
    let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    if !(HEADER + FOOTER + 1..=MAX_FRAME).contains(&length) {
        return Err(WireError::Invalid);
    }
    let frame = bytes.get(..length).ok_or(WireError::Truncated)?;
    let (body, footer) = frame.split_at(length - FOOTER);
    if &footer[..8] != SEAL || (verify_checksum && footer[8..] != checksum(body).to_le_bytes()) {
        return Err(WireError::Invalid);
    }
    let mut identity = &body[8..HEADER];
    let baseline = word(&mut identity)?;
    let generation = word(&mut identity)?;
    let sequence = usize::try_from(word(&mut identity)?).map_err(|_| WireError::Invalid)?;

    let mut data = &body[HEADER..];
    let opcode = take(&mut data, 1)?[0];
    let (operation, outcome) = match opcode {
        15 | FILE_XATTR => {
            let (directory, name) = key(&mut data)?;
            let value = flag(&mut data)?.then(|| core::mem::take(&mut data).to_vec());
            (
                if opcode == FILE_XATTR {
                    Operation::FileXattr {
                        object: directory,
                        name,
                        value,
                    }
                } else {
                    Operation::DirectoryXattr {
                        directory,
                        name,
                        value,
                    }
                },
                Outcome::Data,
            )
        }
        16 => {
            let (from_directory, from) = key(&mut data)?;
            let (to_directory, to) = key(&mut data)?;
            (
                Operation::Exchange {
                    from_directory,
                    from,
                    to_directory,
                    to,
                },
                Outcome::Renamed {
                    object: word(&mut data)?,
                    replaced: Some(word(&mut data)?),
                },
            )
        }
        14 => {
            let (directory, name) = key(&mut data)?;
            (
                Operation::Whiteout { directory, name },
                Outcome::Created(word(&mut data)?),
            )
        }
        11 => (
            Operation::SetAttrs {
                object: word(&mut data)?,
                uid: id(&mut data)?,
                gid: id(&mut data)?,
                mode: u16::from_le_bytes(take(&mut data, 2)?.try_into().unwrap()),
            },
            Outcome::Data,
        ),
        1 | 6 | 12 | 13 | SOCKET | FIFO => {
            let (directory, name) = key(&mut data)?;
            let object = word(&mut data)?;
            let mode = u16::from_le_bytes(take(&mut data, 2)?.try_into().unwrap());
            let owner = if matches!(opcode, 12 | 13 | SOCKET | FIFO) {
                Some((id(&mut data)?, id(&mut data)?))
            } else {
                None
            };
            (
                if opcode == FIFO {
                    Operation::Fifo {
                        directory,
                        name,
                        mode,
                        owner: owner.ok_or(WireError::Invalid)?,
                    }
                } else if opcode == SOCKET {
                    Operation::Socket {
                        directory,
                        name,
                        mode,
                        owner: owner.ok_or(WireError::Invalid)?,
                    }
                } else if matches!(opcode, 6 | 13) {
                    Operation::Mkdir {
                        directory,
                        name,
                        mode,
                        owner,
                    }
                } else {
                    Operation::Create {
                        directory,
                        name,
                        mode,
                        owner,
                    }
                },
                Outcome::Created(object),
            )
        }
        2 | 7 => {
            let (directory, name) = key(&mut data)?;
            (
                if opcode == 7 {
                    Operation::Rmdir { directory, name }
                } else {
                    Operation::Unlink { directory, name }
                },
                Outcome::Unlinked(word(&mut data)?),
            )
        }
        18 => (
            Operation::SetTimes {
                object: word(&mut data)?,
                atime: timestamp(&mut data)?,
                mtime: timestamp(&mut data)?,
            },
            Outcome::Data,
        ),
        3 | 19 => {
            let (directory, name) = key(&mut data)?;
            let (to_directory, to) = key(&mut data)?;
            let replace = flag(&mut data)?;
            let object = word(&mut data)?;
            let replaced = if flag(&mut data)? {
                Some(word(&mut data)?)
            } else {
                None
            };
            (
                Operation::Rename {
                    from_directory: directory,
                    from: name,
                    to_directory,
                    to,
                    replace,
                    whiteout: (opcode == 19).then(|| word(&mut data)).transpose()?,
                },
                Outcome::Renamed { object, replaced },
            )
        }
        WRITE => {
            let object = word(&mut data)?;
            let offset = word(&mut data)?;
            let payload = core::mem::take(&mut data).to_vec();
            (
                Operation::Write {
                    object,
                    offset,
                    data: payload,
                },
                Outcome::Data,
            )
        }
        9 => {
            let (directory, name) = key(&mut data)?;
            let object = word(&mut data)?;
            let owner = (id(&mut data)?, id(&mut data)?);
            let target = core::str::from_utf8(core::mem::take(&mut data))
                .map_err(|_| WireError::Invalid)?
                .into();
            (
                Operation::Symlink {
                    directory,
                    name,
                    target,
                    owner,
                },
                Outcome::Created(object),
            )
        }
        10 => {
            let (directory, name) = key(&mut data)?;
            (
                Operation::Link {
                    directory,
                    name,
                    object: word(&mut data)?,
                },
                Outcome::Data,
            )
        }
        8 => (
            Operation::Chmod {
                object: word(&mut data)?,
                mode: u16::from_le_bytes(take(&mut data, 2)?.try_into().unwrap()),
            },
            Outcome::Data,
        ),
        5 => (
            Operation::Resize {
                object: word(&mut data)?,
                size: word(&mut data)?,
            },
            Outcome::Data,
        ),
        17 => (
            Operation::PrivateData {
                data: core::mem::take(&mut data).to_vec(),
            },
            Outcome::Data,
        ),
        _ => return Err(WireError::Invalid),
    };
    if !data.is_empty() {
        return Err(WireError::Invalid);
    }
    Ok((
        Record {
            baseline,
            generation,
            sequence,
            operation,
            outcome,
        },
        length,
    ))
}

#[cfg(test)]
mod tests {
    use super::alloc::vec;
    use super::*;

    fn baseline() -> Namespace {
        Namespace::new(
            17,
            27,
            vec![1, 2],
            vec![(1, b"source".to_vec(), 10), (2, b"target".to_vec(), 20)],
            64,
        )
        .unwrap()
    }

    fn rename() -> Operation {
        Operation::Rename {
            from_directory: 1,
            from: b"source".to_vec(),
            to_directory: 2,
            to: b"target".to_vec(),
            replace: true,
            whiteout: None,
        }
    }

    #[rstest::rstest]
    #[case::socket(20)]
    #[case::fifo(21)]
    fn endpoint_frame_is_metadata_only(#[case] opcode: u8) {
        let endpoint = |mode, owner| match opcode {
            20 => Operation::Socket {
                directory: 2,
                name: b"s".to_vec(),
                mode,
                owner,
            },
            21 => Operation::Fifo {
                directory: 2,
                name: b"s".to_vec(),
                mode,
                owner,
            },
            _ => unreachable!(),
        };
        let mut writer = Writer::new(baseline(), MAX_FRAME);
        for invalid in [endpoint(0o4600, (1, 2)), endpoint(0o600, (u32::MAX, 2))] {
            assert_eq!(
                writer.commit(invalid),
                Err(WireError::State(Error::InvalidData))
            );
        }
        assert!(writer.bytes().is_empty());
        let op = endpoint(0o660, (41, 42));
        assert_eq!(writer.commit(op.clone()), Ok(Outcome::Created(21)));
        let frame = writer.bytes().to_vec();
        assert_eq!(
            &frame[HEADER..frame.len() - FOOTER],
            &[
                opcode, 2, 0, 0, 0, 0, 0, 0, 0, 1, b's', 21, 0, 0, 0, 0, 0, 0, 0, 0xb0, 1, 41, 0,
                0, 0, 42, 0, 0, 0,
            ]
        );
        assert_eq!(decode(&frame, true).unwrap().0.operation(), &op);
        for invalid in [
            Operation::Write {
                object: 21,
                offset: 0,
                data: vec![1],
            },
            Operation::Link {
                directory: 2,
                name: b"alias".to_vec(),
                object: 21,
            },
        ] {
            assert!(writer.commit(invalid).is_err());
        }
        assert_eq!(writer.bytes(), frame);
        assert_eq!(writer.view().lookup(2, b"alias"), Ok(None));
    }

    #[test]
    fn copy_up_retries_both_frames_and_preserves_the_parent_times() {
        use core::time::Duration;
        let namespace = |limit| {
            Namespace::new(
                17,
                27,
                vec![1, 2],
                vec![(1, b"dir".to_vec(), 1), (1, b"temp".to_vec(), 2)],
                limit,
            )
            .unwrap()
        };
        let publish = Operation::Rename {
            from_directory: 1,
            from: b"temp".to_vec(),
            to_directory: 2,
            to: b"file".to_vec(),
            replace: true,
            whiteout: None,
        };
        let atime = Duration::from_nanos(11);
        let mtime = Duration::from_nanos(29);
        let mut writer = Writer::new(namespace(2), MAX_FRAME);
        let mut rejected = Vec::new();
        assert_eq!(
            writer.commit_copy_up(publish.clone(), atime, mtime, |bytes| {
                rejected.extend_from_slice(bytes);
                Err(WireError::Capacity)
            }),
            Err(WireError::Capacity)
        );
        assert!(writer.bytes().is_empty());
        assert_eq!(writer.view().lookup(1, b"temp"), Ok(Some(2)));
        assert_eq!(writer.view().record_count(), 0);
        for (limit, capacity) in [(1, MAX_FRAME), (2, rejected.len() - 1)] {
            let mut short = Writer::new(namespace(limit), capacity);
            assert!(
                short
                    .commit_copy_up::<WireError>(publish.clone(), atime, mtime, |_| unreachable!())
                    .is_err()
            );
            assert!(short.bytes().is_empty());
            assert_eq!(short.view().record_count(), 0);
            assert_eq!(short.view().lookup(2, b"file"), Ok(None));
        }
        writer
            .commit_copy_up::<WireError>(publish, atime, mtime, |bytes| {
                assert_eq!(bytes, rejected);
                Ok(())
            })
            .unwrap();
        let mut host = namespace(2);
        replay_prefix(&mut host, writer.bytes(), &mut 0).unwrap();
        assert_eq!(host.lookup(2, b"file"), Ok(Some(2)));
        assert_eq!(host.records(), writer.view().records());
        assert_eq!(
            host.records()[1].operation(),
            &Operation::SetTimes {
                object: 1,
                atime,
                mtime
            }
        );
    }

    #[test]
    fn rename_and_whiteout_share_one_admission_and_replay_boundary() {
        let mut op = rename();
        let Operation::Rename { whiteout, .. } = &mut op else {
            unreachable!()
        };
        *whiteout = Some(21);
        let mut writer = Writer::new(baseline(), MAX_FRAME);
        let mut frame = Vec::new();
        let rejected = writer.commit_stream(op.clone(), |bytes| {
            frame.extend_from_slice(bytes);
            Err(WireError::Capacity)
        });
        assert_eq!(rejected, Err(WireError::Capacity));
        assert_eq!(writer.view().lookup(1, b"source"), Ok(Some(10)));
        assert_eq!(writer.view().lookup(2, b"target"), Ok(Some(20)));
        assert_eq!(writer.view().next_object(), 21);
        let mut short = Writer::new(baseline(), frame.len() - 1);
        assert_eq!(short.commit(op.clone()), Err(WireError::Capacity));
        assert!(short.bytes().is_empty());
        assert_eq!(short.view().lookup(1, b"source"), Ok(Some(10)));
        assert_eq!(short.view().lookup(2, b"target"), Ok(Some(20)));
        for cut in 1..frame.len() {
            let mut host = baseline();
            let mut cursor = 0;
            assert!(replay_prefix(&mut host, &frame[..cut], &mut cursor).is_err());
            assert_eq!(cursor, 0);
            assert_eq!(host.lookup(1, b"source"), Ok(Some(10)));
            assert_eq!(host.lookup(2, b"target"), Ok(Some(20)));
        }
        writer.commit(op).unwrap();
        assert_eq!(writer.bytes(), frame);
        let mut host = baseline();
        replay_prefix(&mut host, &frame, &mut 0).unwrap();
        assert_eq!(host.record_count(), 1);
        assert_eq!(host.lookup(1, b"source"), Ok(Some(21)));
        assert_eq!(host.lookup(2, b"target"), Ok(Some(10)));
        assert_eq!(host.next_object(), 22);
    }

    #[test]
    fn private_tail_overwrite_retains_sequence_and_replays_latest_bytes() {
        let mut view = baseline();
        view.admit_baseline_writes([10]);
        let mut writer = Writer::new(view, 2 * MAX_FRAME);
        let write = |value| Operation::Write {
            object: 10,
            offset: 17,
            data: vec![value; 4096],
        };
        writer.commit(write(1)).unwrap();
        let mut frame = writer.bytes().to_vec();
        let replacement = [2; 4096];
        assert!(!replace_write(&mut frame, 20, 17, &replacement));
        assert!(!replace_write(&mut frame, 10, 18, &replacement));
        assert!(!replace_write(&mut frame, 10, 17, &replacement[..4095]));
        assert_eq!(frame, writer.bytes());
        assert!(replace_write(&mut frame, 10, 17, &replacement));
        let mut host = baseline();
        host.admit_baseline_writes([10]);
        replay_prefix(&mut host, &frame, &mut 0).unwrap();
        assert_eq!(host.records()[0].operation(), &write(2));
        let mut expected = Writer::new(host, MAX_FRAME);
        expected.commit(write(3)).unwrap();
        writer.commit(write(3)).unwrap();
        assert_eq!(&writer.bytes()[frame.len()..], expected.bytes());
    }

    #[test]
    fn recycling_does_not_change_stream_bytes_or_sequence() {
        let mut stream = Writer::new(baseline(), MAX_FRAME);
        let mut reference = Writer::new(baseline(), 4 * MAX_FRAME);
        let mut log = Vec::new();
        for len in [CHUNK_BYTES, 64, 4096, 1] {
            let mut data = stream.recycle_stream_payload();
            if !log.is_empty() {
                assert!(data.capacity() >= CHUNK_BYTES);
            }
            data.resize(len, 0);
            data.fill(len as u8);
            let op = Operation::PrivateData { data };
            reference.commit(op.clone()).unwrap();
            stream
                .commit_stream(op, |bytes| {
                    log.extend_from_slice(bytes);
                    Ok::<_, WireError>(())
                })
                .unwrap();
            assert_eq!(log, reference.bytes());
        }
    }

    #[test]
    fn stream_admission_retries_the_same_frame_and_sequence() {
        let mut writer = Writer::new(baseline(), MAX_FRAME);
        let mut rejected = Vec::new();
        assert_eq!(
            writer.commit_stream(rename(), |frame| {
                rejected.extend_from_slice(frame);
                Err(WireError::Capacity)
            }),
            Err(WireError::Capacity)
        );
        assert_eq!(writer.view().record_count(), 0);
        assert!(writer.bytes().is_empty());
        assert_eq!(writer.view().lookup(1, b"source"), Ok(Some(10)));

        let mut log = Vec::new();
        writer
            .commit_stream(rename(), |frame| {
                assert_eq!(frame, &rejected);
                log.extend_from_slice(frame);
                Ok::<_, WireError>(())
            })
            .unwrap();
        writer
            .commit_stream(
                Operation::Unlink {
                    directory: 2,
                    name: b"target".to_vec(),
                },
                |frame| {
                    log.extend_from_slice(frame);
                    Ok::<_, WireError>(())
                },
            )
            .unwrap();
        assert_eq!(writer.view().record_count(), 2);
        assert_eq!(writer.view().records().len(), 1);
        let mut replay = baseline();
        replay_prefix(&mut replay, &log, &mut 0).unwrap();
        assert_eq!(replay.lookup(2, b"target"), Ok(None));
        assert_eq!(replay.record_count(), 2);
    }

    #[test]
    fn directory_transactions_preserve_identity_and_reject_invalid_moves() {
        let view = || Namespace::new(7, 2, vec![1], vec![], 20).unwrap();
        let mkdir = |directory, name: &[u8]| Operation::Mkdir {
            directory,
            name: name.into(),
            mode: 0o751,
            owner: None,
        };
        let rename = |source, dest, from: &[u8], to: &[u8]| Operation::Rename {
            from_directory: source,
            to_directory: dest,
            from: from.into(),
            to: to.into(),
            replace: true,
            whiteout: None,
        };
        let rmdir = |dir, name: &[u8]| Operation::Rmdir {
            directory: dir,
            name: name.into(),
        };
        let mut writer = Writer::new(view(), 4096);
        assert_eq!(writer.commit(mkdir(1, b"outer")), Ok(Outcome::Created(1)));
        assert_eq!(writer.commit(mkdir(2, b"inner")), Ok(Outcome::Created(2)));
        let before = writer.bytes().len();
        assert_eq!(
            writer.commit(rename(1, 3, b"outer", b"cycle")),
            Err(Error::InvalidData.into())
        );
        assert_eq!(
            writer.commit(rmdir(1, b"outer")),
            Err(Error::NotEmpty.into())
        );
        assert_eq!(
            writer.commit(Operation::Unlink {
                directory: 1,
                name: b"outer".to_vec()
            }),
            Err(Error::IsDir.into())
        );
        assert_eq!(writer.bytes().len(), before);
        writer.commit(rename(2, 1, b"inner", b"moved")).unwrap();
        writer.commit(rmdir(1, b"outer")).unwrap();
        assert_eq!(
            writer.commit(mkdir(2, b"stale")),
            Err(Error::UnknownDirectory.into())
        );
        writer
            .commit(Operation::Chmod {
                object: 2,
                mode: 0o550,
            })
            .unwrap();
        let mut host = view();
        let mut cursor = 0;
        replay_prefix(&mut host, writer.bytes(), &mut cursor).unwrap();
        assert_eq!(host.lookup(1, b"moved"), Ok(Some(2)));
        assert_eq!(host.records(), writer.view().records());
        let mut full = Writer::new(view(), before - 1);
        full.commit(mkdir(1, b"outer")).unwrap();
        assert_eq!(full.commit(mkdir(2, b"inner")), Err(WireError::Capacity));
        assert_eq!(full.view().lookup(2, b"inner"), Ok(None));
    }

    #[test]
    fn links_preserve_identity_and_validate_target_and_budget_before_commit() {
        let link = |object, name: &[u8]| Operation::Link {
            directory: 1,
            name: name.into(),
            object,
        };
        let symlink = |target: &str| Operation::Symlink {
            directory: 1,
            name: b"sym".into(),
            target: target.into(),
            owner: (123, 456),
        };
        let mut writer = Writer::new(baseline(), MAX_FRAME);
        for target in ["", "embedded\0nul", &"x".repeat(4096)] {
            assert_eq!(
                writer.commit(symlink(target)),
                Err(Error::InvalidData.into())
            );
        }
        assert!(writer.bytes().is_empty());
        let target = "x".repeat(4095);
        assert_eq!(writer.commit(symlink(&target)), Ok(Outcome::Created(21)));
        let mut short = Writer::new(baseline(), writer.bytes().len() - 1);
        assert_eq!(short.commit(symlink(&target)), Err(WireError::Capacity));
        assert_eq!(short.view().lookup(1, b"sym"), Ok(None));
        assert_eq!(
            writer.commit(link(21, b"alias")),
            Err(Error::Missing.into())
        );
        assert_eq!(
            writer.commit(Operation::Chmod {
                object: 21,
                mode: 0o600
            }),
            Err(Error::InvalidData.into())
        );
        writer.commit(link(10, b"alias")).unwrap();
        for name in [b"source".as_slice(), b"alias"] {
            writer
                .commit(Operation::Unlink {
                    directory: 1,
                    name: name.into(),
                })
                .unwrap();
        }
        assert_eq!(writer.commit(link(10, b"gone")), Err(Error::Missing.into()));
        let mut host = baseline();
        replay_prefix(&mut host, writer.bytes(), &mut 0).unwrap();
        assert_eq!(host.records(), writer.view().records());
        assert_eq!(host.lookup(1, b"alias"), Ok(None));
    }

    #[test]
    fn ownership_is_one_frame_and_invalid_updates_leave_it_unpublished() {
        let update = |object, uid, mode| Operation::SetAttrs {
            object,
            uid,
            gid: 7654,
            mode,
        };
        let mut writer = Writer::new(baseline(), MAX_FRAME);
        for invalid in [
            update(11, 9876, 0o700),
            update(10, u32::MAX, 0o700),
            update(10, 9876, 0o4755),
            update(10, 9876, 0o2755),
        ] {
            assert_eq!(writer.commit(invalid), Err(Error::InvalidData.into()));
        }
        assert!(writer.bytes().is_empty());
        writer.commit(update(10, 9876, 0o600)).unwrap();
        let mut short = Writer::new(baseline(), writer.bytes().len() - 1);
        assert_eq!(
            short.commit(update(10, 9876, 0o600)),
            Err(WireError::Capacity)
        );
        assert!(short.bytes().is_empty());
        let mut host = baseline();
        let mut cursor = 0;
        assert!(
            replay_prefix(
                &mut host,
                &writer.bytes()[..writer.bytes().len() - 1],
                &mut cursor
            )
            .is_err()
        );
        assert_eq!(cursor, 0);
        replay_prefix(&mut host, writer.bytes(), &mut cursor).unwrap();
        assert_eq!(host.records().len(), 1);
        assert_eq!(host.records()[0].operation(), &update(10, 9876, 0o600));
    }

    #[test]
    fn streamed_batches_replay_only_the_new_prefix_and_retry_a_rejected_frame() {
        let mut guest = Writer::new(baseline(), MAX_FRAME);
        let mut host = baseline();
        let mut cursor = 0;
        let mut prefix = Vec::new();
        let mut append = |frame: &[u8]| {
            prefix.extend_from_slice(frame);
            Ok::<_, WireError>(())
        };
        guest.commit_stream(rename(), &mut append).unwrap();
        guest
            .commit_stream(
                Operation::Create {
                    directory: 1,
                    name: b"next".to_vec(),
                    mode: 0o600,
                    owner: None,
                },
                append,
            )
            .unwrap();
        assert_eq!(guest.view().lookup(2, b"target"), Ok(Some(10)));
        assert_eq!(host.lookup(2, b"target"), Ok(Some(20)));
        replay_prefix(&mut host, &prefix, &mut cursor).unwrap();
        assert_eq!(cursor, prefix.len());
        assert_eq!(host.lookup(2, b"target"), Ok(Some(10)));
        assert_eq!(host.lookup(1, b"next"), Ok(Some(21)));
        assert_eq!(host.record_count(), 2);

        guest
            .commit_stream(
                Operation::Unlink {
                    directory: 1,
                    name: b"next".to_vec(),
                },
                |frame| {
                    prefix.extend_from_slice(frame);
                    Ok::<_, WireError>(())
                },
            )
            .unwrap();
        let previous_end = cursor;
        assert_eq!(
            replay_prefix(&mut host, &prefix[..prefix.len() - 1], &mut cursor),
            Err(WireError::Truncated),
        );
        assert_eq!(cursor, previous_end);
        assert_eq!(host.record_count(), 2);
        assert_eq!(host.lookup(1, b"next"), Ok(Some(21)));
        assert_eq!(guest.view().lookup(1, b"next"), Ok(None));

        replay_prefix(&mut host, &prefix, &mut cursor).unwrap();
        assert_eq!(cursor, prefix.len());
        assert_eq!(host.record_count(), guest.view().record_count());
        assert_eq!(host.lookup(1, b"next"), Ok(None));
    }

    #[test]
    fn private_data_preserves_payload_without_admitting_unlinked_objects() {
        let mut guest = Writer::new(baseline(), 2 * MAX_FRAME);
        let write = |object, offset, len| Operation::Write {
            object,
            offset,
            data: vec![7; len],
        };
        assert_eq!(
            guest.commit(write(10, 0, 1)),
            Err(WireError::State(Error::InvalidData))
        );
        let Outcome::Created(object) = guest
            .commit(Operation::Create {
                directory: 1,
                name: b"new".to_vec(),
                mode: 0o640,
                owner: None,
            })
            .unwrap()
        else {
            unreachable!();
        };
        for invalid in [
            write(object, 0, CHUNK_BYTES + 1),
            write(object, u64::MAX, 1),
            write(object, super::super::MAX_FILE_BYTES, 1),
            Operation::PrivateData { data: vec![] },
            Operation::PrivateData {
                data: vec![7; CHUNK_BYTES + 1],
            },
        ] {
            assert_eq!(
                guest.commit(invalid),
                Err(WireError::State(Error::InvalidData))
            );
        }
        guest
            .commit(Operation::Unlink {
                directory: 1,
                name: b"new".to_vec(),
            })
            .unwrap();
        let end = guest.bytes().len();
        for invalid in [
            write(object, 8, 1),
            Operation::Resize { object, size: 19 },
            Operation::SetAttrs {
                object,
                uid: 7,
                gid: 8,
                mode: 0o600,
            },
        ] {
            assert_eq!(guest.commit(invalid), Err(Error::InvalidData.into()));
            assert_eq!(guest.bytes().len(), end);
        }
        let data = vec![7; CHUNK_BYTES];
        let operation = Operation::PrivateData { data: data.clone() };
        assert_eq!(guest.commit(operation), Ok(Outcome::Data));
        let payload = end + PRIVATE_DATA_PAYLOAD_OFFSET;
        assert_eq!(&guest.bytes()[payload..payload + data.len()], data);

        let mut host = baseline();
        let mut cursor = 0;
        replay_prefix(&mut host, &guest.bytes()[..end], &mut cursor).unwrap();
        assert_eq!(
            replay_prefix(
                &mut host,
                &guest.bytes()[..guest.bytes().len() - 1],
                &mut cursor
            ),
            Err(WireError::Truncated)
        );
        assert_eq!(cursor, end);
        replay_prefix(&mut host, guest.bytes(), &mut cursor).unwrap();
        assert_eq!(cursor, guest.bytes().len());
        assert_eq!(host.lookup(1, b"new"), Ok(None));
        assert_eq!(host.records(), guest.view().records());
    }

    #[test]
    fn baseline_data_requires_eligibility_in_both_views() {
        let mut initial = baseline();
        initial.admit_baseline_writes([10]);
        let mut guest = Writer::new(initial, MAX_FRAME);
        let write = Operation::Write {
            object: 10,
            offset: 12,
            data: b"patch".to_vec(),
        };
        assert_eq!(guest.commit(write), Ok(Outcome::Data));
        let mut host = baseline();
        let mut cursor = 0;
        assert_eq!(
            replay_prefix(&mut host, guest.bytes(), &mut cursor),
            Err(WireError::State(Error::InvalidData))
        );
        assert_eq!(cursor, 0);
        host.admit_baseline_writes([10]);
        replay_prefix(&mut host, guest.bytes(), &mut cursor).unwrap();
        assert_eq!(host.lookup(1, b"source"), Ok(Some(10)));
    }

    #[test]
    fn capacity_accounts_for_full_frame_before_namespace_mutation() {
        let mut sized = Writer::new(baseline(), MAX_FRAME);
        sized.commit(rename()).unwrap();
        let size = sized.bytes().len();
        let mut too_small = Writer::new(baseline(), size - 1);
        assert_eq!(too_small.commit(rename()), Err(WireError::Capacity));
        assert_eq!(too_small.view().lookup(1, b"source"), Ok(Some(10)));
        assert_eq!(too_small.view().lookup(2, b"target"), Ok(Some(20)));
        assert!(too_small.bytes().is_empty());
        assert!(too_small.view().records().is_empty());
        assert_eq!(
            Writer::new(baseline(), size).commit(rename()),
            Ok(sized.view().records()[0].outcome)
        );
    }

    #[test]
    fn every_short_prefix_and_a_corrupt_frame_leave_previous_view_intact() {
        let mut guest = Writer::new(baseline(), MAX_FRAME * 2);
        guest
            .commit(Operation::Create {
                directory: 1,
                name: b"\xff".to_vec(),
                mode: 0o644,
                owner: None,
            })
            .unwrap();
        let first = guest.bytes().len();
        guest.commit(rename()).unwrap();
        for end in first + 1..guest.bytes().len() {
            let mut host = baseline();
            let mut cursor = 0;
            assert_eq!(
                replay_prefix(&mut host, &guest.bytes()[..end], &mut cursor),
                Err(WireError::Truncated)
            );
            assert_eq!(cursor, first);
            assert_eq!(host.lookup(1, b"\xff"), Ok(Some(21)));
            assert_eq!(host.lookup(2, b"target"), Ok(Some(20)));
        }
        let mut damaged = guest.bytes().to_vec();
        damaged[first + HEADER] ^= 1;
        let mut host = baseline();
        let mut cursor = 0;
        assert_eq!(
            replay_prefix(&mut host, &damaged, &mut cursor),
            Err(WireError::Invalid)
        );
        assert_eq!(cursor, first);
        replay_prefix(&mut host, guest.bytes(), &mut cursor).unwrap();
        assert_eq!(host.lookup(1, b"source"), Ok(None));
        assert_eq!(host.lookup(2, b"target"), Ok(Some(10)));
        assert_eq!(cursor, guest.bytes().len());
    }
}
