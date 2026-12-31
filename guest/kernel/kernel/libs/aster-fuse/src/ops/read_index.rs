// SPDX-License-Identifier: MPL-2.0

//! Aligned `direntplus` records for FUSE and pVisor directory images.

use alloc::{collections::LinkedList, string::String, vec::Vec};

use ostd::mm::{Infallible, VmReader, VmWriter};

use super::util::read_bytes;
use crate::{
    Dirent, EntryReply, FuseError, FuseFileHandle, FuseOpcode, FuseOperation, FuseResult, ReadReq,
    ReplyExpectation,
};

const COMPLETE: u32 = 1;
const MAX_NAME_LEN: usize = 1024;

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct Header {
    next_offset: u64,
    flags: u32,
    padding: u32,
}

pub struct ReadIndexPage {
    pub next_offset: u64,
    pub complete: bool,
    /// False if the page is malformed. Even then, release lookups from decoded records.
    pub valid: bool,
    pub records: DirPlusRecords,
}

/// Store decoded lookups in small batches, including the references that
/// the caller must release on a malformed reply.
pub struct DirPlusRecords(LinkedList<Vec<DirPlusRecord>>);

impl DirPlusRecords {
    fn push(&mut self, record: DirPlusRecord) {
        const COUNT: usize = ostd::mm::PAGE_SIZE / size_of::<DirPlusRecord>();
        if self.0.back().is_none_or(|batch| batch.len() == COUNT) {
            self.0.push_back(Vec::with_capacity(COUNT));
        }
        self.0.back_mut().unwrap().push(record);
    }

    /// Whether the reply supplied no lookups to process.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Borrow records in wire order without consuming their lookup references.
    pub fn iter(&self) -> impl Iterator<Item = &DirPlusRecord> {
        self.0.iter().flatten()
    }
}

impl IntoIterator for DirPlusRecords {
    type Item = DirPlusRecord;
    type IntoIter =
        core::iter::Flatten<alloc::collections::linked_list::IntoIter<Vec<DirPlusRecord>>>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter().flatten()
    }
}

pub struct DirPlusRecord {
    /// Missing for a name which cannot be looked up through this VFS.
    pub name: Option<String>,
    /// READINDEX uses nonzero entry validity to signal a backing lookup;
    /// standard READDIRPLUS does not require a nonzero TTL.
    pub entry: EntryReply,
    /// Wire directory entry when its header was present.
    pub dirent: Option<Dirent>,
}

/// FUSE readdirplus records and the server's exhaustion indication.
pub struct ReaddirplusPage {
    pub next_offset: Option<u64>,
    pub valid: bool,
    pub records: DirPlusRecords,
    pub complete: bool,
}

pub struct ReaddirplusOperation<const WITH_EOF: bool = false>(ReadReq);

impl ReaddirplusOperation<false> {
    pub fn new(request: ReadReq) -> Self {
        Self(request)
    }
}

impl ReaddirplusOperation<true> {
    pub fn with_eof(request: ReadReq) -> Self {
        Self(request.with_readdirplus_eof())
    }
}

impl<const WITH_EOF: bool> FuseOperation for ReaddirplusOperation<WITH_EOF> {
    type Output = ReaddirplusPage;

    fn opcode(&self) -> FuseOpcode {
        FuseOpcode::Readdirplus
    }

    fn body_len(&self) -> usize {
        size_of::<ReadReq>()
    }

    fn write_body(&mut self, writer: &mut VmWriter<'_, Infallible>) -> FuseResult<()> {
        writer
            .write_val(&self.0)
            .map_err(|_| FuseError::BufferTooSmall)
    }

    fn reply_expectation(&self) -> ReplyExpectation {
        ReplyExpectation::variable_payload(self.0.size() as usize)
    }

    fn parse_reply(
        payload_len: usize,
        reader: &mut VmReader<'_, Infallible>,
    ) -> FuseResult<Self::Output> {
        reader.limit(payload_len);
        let eof = if WITH_EOF {
            Some(
                reader
                    .read_val::<u64>()
                    .map_err(|_| FuseError::MalformedResponse)?,
            )
        } else {
            None
        };
        let mut page = parse_records(reader, false)?;
        if let Some(eof) = eof {
            page.complete = eof == 1;
            page.valid &= eof <= 1 && (page.complete || page.next_offset.is_some());
        } else {
            page.complete = payload_len == 0;
        }
        Ok(page)
    }
}

pub struct ReadIndexOperation(ReadReq);

impl ReadIndexOperation {
    pub fn new(offset: u64, size: u32) -> Self {
        Self(ReadReq::new(FuseFileHandle::new(0), offset, size, 0))
    }
}

impl FuseOperation for ReadIndexOperation {
    type Output = ReadIndexPage;

    fn opcode(&self) -> FuseOpcode {
        FuseOpcode::ReadIndex
    }

    fn body_len(&self) -> usize {
        size_of::<ReadReq>()
    }

    fn write_body(&mut self, writer: &mut VmWriter<'_, Infallible>) -> FuseResult<()> {
        writer
            .write_val(&self.0)
            .map_err(|_| FuseError::BufferTooSmall)
    }

    fn reply_expectation(&self) -> ReplyExpectation {
        ReplyExpectation::variable_payload(self.0.size() as usize)
    }

    fn parse_reply(
        payload_len: usize,
        reader: &mut VmReader<'_, Infallible>,
    ) -> FuseResult<Self::Output> {
        reader.limit(payload_len);
        let header = reader
            .read_val::<Header>()
            .map_err(|_| FuseError::MalformedResponse)?;
        let records = parse_records(reader, true)?;
        Ok(ReadIndexPage {
            next_offset: header.next_offset,
            complete: header.flags & COMPLETE != 0,
            valid: records.valid
                && header.flags & !COMPLETE == 0
                && header.padding == 0
                && records
                    .next_offset
                    .is_none_or(|offset| offset == header.next_offset),
            records: records.records,
        })
    }
}

fn parse_records(
    reader: &mut VmReader<'_, Infallible>,
    read_index: bool,
) -> FuseResult<ReaddirplusPage> {
    let mut page = ReaddirplusPage {
        next_offset: None,
        valid: true,
        records: DirPlusRecords(LinkedList::new()),
        complete: false,
    };
    let mut name_buf = [0; MAX_NAME_LEN];
    while reader.remain() != 0 {
        let Ok(entry) = reader.read_val::<EntryReply>() else {
            page.valid = false;
            break;
        };
        let Ok(dirent) = reader.read_val::<Dirent>() else {
            page.valid = false;
            page.records.push(DirPlusRecord {
                name: None,
                entry,
                dirent: None,
            });
            break;
        };
        let len = dirent.namelen() as usize;
        let padded_len = len.saturating_add(7) & !7;
        if len == 0 || len > name_buf.len() || padded_len > reader.remain() {
            page.valid = false;
            page.records.push(DirPlusRecord {
                name: None,
                entry,
                dirent: Some(dirent),
            });
            break;
        }

        read_bytes(reader, &mut name_buf[..len])?;
        reader.skip(padded_len - len);
        let bytes = &name_buf[..len];
        let dot = bytes == b"." || bytes == b"..";
        let name = if bytes.contains(&0) || bytes.contains(&b'/') {
            page.valid = false;
            None
        } else if dot {
            None
        } else {
            match core::str::from_utf8(bytes) {
                Ok(name) => Some(String::from(name)),
                Err(_) => {
                    if !read_index {
                        page.valid = false;
                    }
                    None
                }
            }
        };
        // Standard FUSE uses opaque cookies, unlike the READINDEX ordinal.
        if dirent.off() == 0
            || page.next_offset.is_some_and(|offset| {
                dirent.off() == offset || (read_index && dirent.off() < offset)
            })
        {
            page.valid = false;
        }
        page.next_offset = Some(dirent.off());
        // Standard FUSE does not transfer lookup references for dot entries.
        if read_index || !dot {
            page.records.push(DirPlusRecord {
                name,
                entry,
                dirent: Some(dirent),
            });
        }
    }
    Ok(page)
}
