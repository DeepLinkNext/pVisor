//! Bounded, application-independent namespace transaction frames.

extern crate alloc;

use super::{CHUNK_BYTES, Error, Namespace, Operation, Outcome, Record};
use alloc::vec::Vec;

const MAGIC: &[u8; 4] = b"GWN2";
const SEAL: &[u8; 8] = b"COMMIT01";
const HEADER: usize = 32;
const FOOTER: usize = 16;
const NAMESPACE_FRAME: usize = HEADER + 1 + 2 * (8 + 1 + 255) + 1 + 8 + 1 + 8 + FOOTER;
const DATA_OVERHEAD: usize = HEADER + 1 + 8 + 8 + FOOTER;
const MAX_FRAME: usize = DATA_OVERHEAD + CHUNK_BYTES;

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

    pub fn view(&self) -> &Namespace {
        &self.view
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn commit(&mut self, operation: Operation) -> Result<Outcome, WireError> {
        self.commit_with(operation, |_, _| Ok(()))
    }

    /// Publish the encoded transaction after admission, before mutating the namespace.
    pub fn commit_with<E: From<WireError>>(
        &mut self,
        operation: Operation,
        publish: impl FnOnce(usize, &[u8]) -> Result<(), E>,
    ) -> Result<Outcome, E> {
        let outcome = self.view.outcome(&operation).map_err(WireError::from)?;
        if outcome == Outcome::NoChange {
            return Ok(outcome);
        }
        let record = Record {
            baseline: self.view.baseline,
            generation: self.view.generation,
            sequence: self.view.commits.len(),
            operation,
            outcome,
        };
        let encoded = encode(&record)?;
        if encoded.len() > self.capacity.saturating_sub(self.bytes.len()) {
            return Err(WireError::Capacity.into());
        }
        self.bytes
            .try_reserve(encoded.len())
            .map_err(|_| WireError::Capacity)?;
        self.view.reserve().map_err(WireError::from)?;
        publish(self.bytes.len(), &encoded)?;
        self.view.apply_reserved(record);
        self.bytes.extend_from_slice(&encoded);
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
        let (record, length) = decode(&prefix[*cursor..])?;
        view.replay(&record)?;
        *cursor += length;
    }
    Ok(())
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

fn put_key(bytes: &mut Vec<u8>, directory: u64, name: &[u8]) -> Result<(), WireError> {
    let length = u8::try_from(name.len()).map_err(|_| WireError::Invalid)?;
    bytes.extend(directory.to_le_bytes());
    bytes.push(length);
    bytes.extend_from_slice(name);
    Ok(())
}

fn encode(record: &Record) -> Result<Vec<u8>, WireError> {
    let capacity = match &record.operation {
        Operation::Write { data, .. } => DATA_OVERHEAD + data.len(),
        Operation::Resize { .. } => DATA_OVERHEAD,
        _ => NAMESPACE_FRAME,
    };
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| WireError::Capacity)?;
    bytes.extend_from_slice(MAGIC);
    bytes.extend([0; 4]);
    bytes.extend(record.baseline.to_le_bytes());
    bytes.extend(record.generation.to_le_bytes());
    let sequence = u64::try_from(record.sequence).map_err(|_| WireError::Invalid)?;
    bytes.extend(sequence.to_le_bytes());
    match (&record.operation, record.outcome) {
        (
            Operation::Create {
                directory,
                name,
                mode,
            },
            Outcome::Created(object),
        ) => {
            bytes.push(1);
            put_key(&mut bytes, *directory, name)?;
            bytes.extend(object.to_le_bytes());
            bytes.extend(mode.to_le_bytes());
        }
        (Operation::Unlink { directory, name }, Outcome::Unlinked(object)) => {
            bytes.push(2);
            put_key(&mut bytes, *directory, name)?;
            bytes.extend(object.to_le_bytes());
        }
        (
            Operation::Rename {
                from_directory,
                from,
                to_directory,
                to,
                replace,
            },
            Outcome::Renamed { object, replaced },
        ) => {
            bytes.push(3);
            put_key(&mut bytes, *from_directory, from)?;
            put_key(&mut bytes, *to_directory, to)?;
            bytes.push(u8::from(*replace));
            bytes.extend(object.to_le_bytes());
            bytes.push(u8::from(replaced.is_some()));
            if let Some(object) = replaced {
                bytes.extend(object.to_le_bytes());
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
            bytes.push(4);
            bytes.extend(object.to_le_bytes());
            bytes.extend(offset.to_le_bytes());
            bytes.extend_from_slice(data);
        }
        (Operation::Resize { object, size }, Outcome::Data) => {
            bytes.push(5);
            bytes.extend(object.to_le_bytes());
            bytes.extend(size.to_le_bytes());
        }
        _ => return Err(WireError::Invalid),
    }
    let length = (bytes.len() + FOOTER) as u32;
    bytes[4..8].copy_from_slice(&length.to_le_bytes());
    let checksum = checksum(&bytes);
    bytes.extend_from_slice(SEAL);
    bytes.extend(checksum.to_le_bytes());
    Ok(bytes)
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8], WireError> {
    let (part, rest) = bytes.split_at_checked(len).ok_or(WireError::Invalid)?;
    *bytes = rest;
    Ok(part)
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

fn decode(bytes: &[u8]) -> Result<(Record, usize), WireError> {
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
    if &footer[..8] != SEAL || footer[8..] != checksum(body).to_le_bytes() {
        return Err(WireError::Invalid);
    }
    let mut identity = &body[8..HEADER];
    let baseline = word(&mut identity)?;
    let generation = word(&mut identity)?;
    let sequence = usize::try_from(word(&mut identity)?).map_err(|_| WireError::Invalid)?;

    let mut data = &body[HEADER..];
    let opcode = take(&mut data, 1)?[0];
    let (operation, outcome) = match opcode {
        1 => {
            let (directory, name) = key(&mut data)?;
            let object = word(&mut data)?;
            let mode = u16::from_le_bytes(take(&mut data, 2)?.try_into().unwrap());
            (
                Operation::Create {
                    directory,
                    name,
                    mode,
                },
                Outcome::Created(object),
            )
        }
        2 => {
            let (directory, name) = key(&mut data)?;
            (
                Operation::Unlink { directory, name },
                Outcome::Unlinked(word(&mut data)?),
            )
        }
        3 => {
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
                },
                Outcome::Renamed { object, replaced },
            )
        }
        4 => {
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
        5 => (
            Operation::Resize {
                object: word(&mut data)?,
                size: word(&mut data)?,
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
        }
    }

    #[test]
    fn failed_publish_does_not_change_the_namespace_or_advance_sequence() {
        let mut guest = Writer::new(baseline(), MAX_FRAME);
        assert_eq!(
            guest.commit_with(rename(), |_, _| Err(WireError::Invalid)),
            Err(WireError::Invalid)
        );
        assert!(guest.view().records().is_empty());
        assert!(guest.bytes().is_empty());
        assert_eq!(guest.view().lookup(1, b"source"), Ok(Some(10)));
        guest.commit(rename()).unwrap();
        assert_eq!(guest.view().records()[0].sequence, 0);
    }

    #[test]
    fn data_frames_are_bounded_and_follow_created_objects_after_unlink() {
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
            })
            .unwrap()
        else {
            unreachable!();
        };
        for invalid in [
            write(object, 0, CHUNK_BYTES + 1),
            write(object, u64::MAX, 1),
            write(object, super::super::MAX_FILE_BYTES, 1),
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
        guest.commit(write(object, 8, CHUNK_BYTES)).unwrap();
        guest
            .commit(Operation::Resize { object, size: 19 })
            .unwrap();

        let mut host = baseline();
        let mut cursor = 0;
        replay_prefix(&mut host, guest.bytes(), &mut cursor).unwrap();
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
