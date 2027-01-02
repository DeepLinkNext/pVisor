// SPDX-License-Identifier: MPL-2.0

use ostd::mm::{Infallible, VmReader, VmWriter};

use crate::{FuseError, FuseFileHandle, FuseOpcode, FuseOperation, FuseResult, ReplyExpectation};

/// Linux `fuse_fallocate_in`, restricted to allocation with optional KEEP_SIZE.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
pub struct FallocateReq {
    fh: FuseFileHandle,
    offset: u64,
    length: u64,
    mode: u32,
    padding: u32,
}

pub struct FallocateOperation(FallocateReq);

impl FallocateOperation {
    pub fn new(fh: FuseFileHandle, offset: u64, length: u64, keep_size: bool) -> Self {
        Self(FallocateReq {
            fh,
            offset,
            length,
            mode: u32::from(keep_size),
            padding: 0,
        })
    }
}

impl FuseOperation for FallocateOperation {
    type Output = ();

    fn opcode(&self) -> FuseOpcode {
        FuseOpcode::Fallocate
    }

    fn body_len(&self) -> usize {
        size_of::<FallocateReq>()
    }

    fn write_body(&mut self, writer: &mut VmWriter<'_, Infallible>) -> FuseResult<()> {
        writer
            .write_val(&self.0)
            .map_err(|_| FuseError::BufferTooSmall)
    }

    fn reply_expectation(&self) -> ReplyExpectation {
        ReplyExpectation::HeaderOnly
    }

    fn parse_reply(_len: usize, _reader: &mut VmReader<'_, Infallible>) -> FuseResult<()> {
        Ok(())
    }
}
