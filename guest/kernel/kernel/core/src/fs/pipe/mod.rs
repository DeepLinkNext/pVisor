// SPDX-License-Identifier: MPL-2.0

//! Pipes implementation.
//!
//! This module provides both anonymous and named pipes for inter-process communication.

use crate::prelude::*;
pub(super) use anon_pipe::AnonPipeInode;
pub(crate) use anon_pipe::new_file_pair;
pub(super) use common::{Pipe, PipeHandle};

mod anon_pipe;
mod common;

pub(crate) fn capacity(
    file: &dyn super::file::FileLike,
    requested: Option<u32>,
    ctx: &Context,
) -> Result<usize> {
    file.downcast_ref::<super::file::InodeHandle>()
        .ok_or(Errno::EBADF)?
        .downcast_open_file::<PipeHandle>()?
        .ok_or(Errno::EBADF)?
        .capacity(requested, ctx)
}
