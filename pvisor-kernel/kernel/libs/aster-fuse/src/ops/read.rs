// SPDX-License-Identifier: MPL-2.0

//! `FUSE_READ` reads bytes from an open file handle.
//!
//! The request body contains [`ReadReq`] with the handle, offset, and maximum
//! byte count. The reply body is raw file data, and the operation returns the
//! bytes actually provided by the server.

use bitflags::bitflags;
use ostd::mm::{Infallible, VmReader, VmWriter};

use crate::{
    FuseError, FuseFileHandle, FuseNodeId, FuseOpcode, FuseOperation, FuseResult, ReplyExpectation,
};

pub const MAX_IMAGE_BATCH_FILES: usize = 16;

/// One complete small sibling file. Replies concatenate exactly these lengths.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub struct ImageRead {
    nodeid: FuseNodeId,
    size: u32,
    padding: u32,
}

impl ImageRead {
    pub const fn new(nodeid: FuseNodeId, size: u32) -> Self {
        Self {
            nodeid,
            size,
            padding: 0,
        }
    }
}

pub struct ReadImageBatchOperation<'a>(pub &'a [ImageRead]);

impl FuseOperation for ReadImageBatchOperation<'_> {
    type Output = usize;

    fn opcode(&self) -> FuseOpcode {
        FuseOpcode::ReadImageBatch
    }

    fn body_len(&self) -> usize {
        size_of_val(self.0)
    }

    fn write_body(&mut self, writer: &mut VmWriter<'_, Infallible>) -> FuseResult<()> {
        for file in self.0 {
            writer
                .write_val(file)
                .map_err(|_| FuseError::BufferTooSmall)?;
        }
        Ok(())
    }

    fn reply_expectation(&self) -> ReplyExpectation {
        ReplyExpectation::payload(self.0.iter().map(|file| file.size as usize).sum())
    }

    fn parse_reply(payload_len: usize, _: &mut VmReader<'_, Infallible>) -> FuseResult<usize> {
        Ok(payload_len)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub struct ReadReq {
    /// File handle to read from.
    fh: FuseFileHandle,
    /// File or directory offset to start reading from.
    offset: u64,
    /// Maximum number of bytes to read.
    size: u32,
    /// FUSE-specific read flags.
    read_flags: ReadFlags,
    /// Lock owner for lock-aware reads.
    lock_owner: u64,
    /// POSIX open flags associated with the handle.
    flags: u32,
    padding: u32,
}

impl ReadReq {
    pub const fn new(fh: FuseFileHandle, offset: u64, size: u32, flags: u32) -> Self {
        Self {
            fh,
            offset,
            size,
            read_flags: ReadFlags::empty(),
            lock_owner: 0,
            flags,
            padding: 0,
        }
    }

    pub fn size(&self) -> u32 {
        self.size
    }

    pub(super) fn with_readdirplus_eof(mut self) -> Self {
        self.read_flags.insert(ReadFlags::READDIRPLUS_EOF);
        self
    }
}

bitflags! {
    /// Flags for `FUSE_READ` and `FUSE_READDIR` requests.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.18/source/include/uapi/linux/fuse.h#L536-L539>
    #[repr(C)]
    #[derive(Pod)]
    pub struct ReadFlags: u32 {
        /// `lock_owner` is valid and should be used for lock-aware reads.
        const READ_LOCKOWNER = 1 << 1;
        /// Requests a prefixed end-of-directory flag on a qualified image mount.
        const READDIRPLUS_EOF = 1 << 31;
    }
}

pub struct ReadOperation {
    opcode: FuseOpcode,
    read_req: ReadReq,
    expectation: ReplyExpectation,
}

impl ReadOperation {
    pub fn new(read_req: ReadReq) -> Self {
        Self {
            opcode: FuseOpcode::Read,
            read_req,
            expectation: ReplyExpectation::variable_payload(read_req.size() as usize),
        }
    }

    /// The immutable object's known EOF makes a short reply an I/O error.
    pub fn exact(read_req: ReadReq) -> Self {
        Self {
            opcode: FuseOpcode::Read,
            read_req,
            expectation: ReplyExpectation::payload(read_req.size() as usize),
        }
    }

    /// Reads a range of the enrolled checkpoint journal.
    pub fn wal(req: ReadReq) -> Self {
        Self {
            opcode: FuseOpcode::WalRead,
            ..Self::new(req)
        }
    }
}

impl FuseOperation for ReadOperation {
    type Output = usize;

    fn opcode(&self) -> FuseOpcode {
        self.opcode
    }

    fn body_len(&self) -> usize {
        size_of::<ReadReq>()
    }

    fn write_body(&mut self, writer: &mut VmWriter<'_, Infallible>) -> FuseResult<()> {
        writer
            .write_val(&self.read_req)
            .map_err(|_| FuseError::BufferTooSmall)
    }

    fn reply_expectation(&self) -> ReplyExpectation {
        self.expectation
    }

    fn parse_reply(
        payload_len: usize,
        _reader: &mut VmReader<'_, Infallible>,
    ) -> FuseResult<Self::Output> {
        Ok(payload_len)
    }
}
