// SPDX-License-Identifier: MPL-2.0

//! `FUSE_UNLINK` removes a non-directory entry from parent directory.
//!
//! The request body contains only the null-terminated child name. Successful
//! replies do not carry a payload.

use ostd::mm::{Infallible, VmReader, VmWriter};

use super::util;
use crate::{FuseError, FuseNodeId, FuseOpcode, FuseOperation, FuseResult, ReplyExpectation};

/// Negotiated unlink followed by a link-count observation on the pinned child.
pub struct UnlinkNlinkOperation<'a>(pub FuseNodeId, pub UnlinkOperation<'a>);

impl FuseOperation for UnlinkNlinkOperation<'_> {
    type Output = Option<usize>;

    fn opcode(&self) -> FuseOpcode {
        FuseOpcode::UnlinkNlink
    }

    fn body_len(&self) -> usize {
        size_of::<u64>() + self.1.body_len()
    }

    fn write_body(&mut self, writer: &mut VmWriter<'_, Infallible>) -> FuseResult<()> {
        writer
            .write_val(&self.0.as_u64())
            .map_err(|_| FuseError::BufferTooSmall)?;
        self.1.write_body(writer)
    }

    fn reply_expectation(&self) -> ReplyExpectation {
        ReplyExpectation::payload(size_of::<u64>())
    }

    fn parse_reply(
        payload_len: usize,
        reader: &mut VmReader<'_, Infallible>,
    ) -> FuseResult<Self::Output> {
        let count: u64 = util::read_payload(payload_len, reader)?;
        // An unavailable observation never authorizes another unlink.
        Ok(u32::try_from(count).ok().map(|n| n as usize))
    }
}

pub struct UnlinkOperation<'a> {
    name: &'a str,
}

impl<'a> UnlinkOperation<'a> {
    pub fn new(name: &'a str) -> Self {
        Self { name }
    }
}

impl FuseOperation for UnlinkOperation<'_> {
    type Output = ();

    fn opcode(&self) -> FuseOpcode {
        FuseOpcode::Unlink
    }

    fn body_len(&self) -> usize {
        util::name_body_len(0, self.name)
    }

    fn write_body(&mut self, writer: &mut VmWriter<'_, Infallible>) -> FuseResult<()> {
        if writer.avail() < self.body_len() {
            return Err(FuseError::BufferTooSmall);
        }

        writer.write(&mut VmReader::from(self.name.as_bytes()));
        writer.write(&mut VmReader::from(util::NAME_TERMINATOR));

        Ok(())
    }

    fn reply_expectation(&self) -> ReplyExpectation {
        ReplyExpectation::HeaderOnly
    }

    fn parse_reply(
        _payload_len: usize,
        _reader: &mut VmReader<'_, Infallible>,
    ) -> FuseResult<Self::Output> {
        Ok(())
    }
}
