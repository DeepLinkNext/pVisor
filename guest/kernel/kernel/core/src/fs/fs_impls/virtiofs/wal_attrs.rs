// SPDX-License-Identifier: MPL-2.0
//! Shared by the WAL decoder and the host's pinned stage index encoder.

pub(crate) const CHUNK_BYTES: usize = 16 * 1024;
// Leave room for a full-length name in one bounded WAL frame.
pub(crate) const FILE_XATTR_MAX: usize = CHUNK_BYTES - 255;

pub(crate) fn supported_file_xattr(name: &[u8]) -> bool {
    name.len() > 5
        && name.len() <= 255
        && name.starts_with(b"user.")
        && !name.contains(&0)
        && !name.starts_with(b"user.pvisor.")
        && !name.starts_with(b"user.overlay.")
        && !name.starts_with(b"user.fuseoverlayfs.")
        && name != b"user.containers.override_stat"
}
