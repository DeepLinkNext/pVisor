// Copyright 2019 The Chromium OS Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! FUSE request fields and replies shared by the virtio-fs transports.

use std::ffi::{CStr, CString, FromBytesWithNulError, FromVecWithNulError};
use std::io::{self, Write};
use std::mem::size_of;

use super::super::linux_errno::linux_error;
use super::descriptor_utils::{Error as DescriptorError, Writer};
use super::filesystem::{DirEntry, Entry, Extensions, SecContext};
use super::fs_utils::einval;
use super::fuse::{Dirent, EntryOut, ExtHeader, ExtType, FsOptions, OutHeader, Secctx};
use vm_memory::ByteValued;

#[derive(Debug)]
pub enum FsError {
    DecodeMessage(io::Error),
    EncodeMessage(io::Error),
    EventFd(io::Error),
    MissingExtension,
    MissingParameter,
    InvalidCString(FromBytesWithNulError),
    InvalidCString2(FromVecWithNulError),
    InvalidHeaderLength,
    /// Declared and received value lengths differ.
    InvalidXattrSize((u32, usize)),
    QueueReader(DescriptorError),
    QueueWriter(DescriptorError),
}

use FsError as Error;
pub(super) type Result<T> = std::result::Result<T, FsError>;

pub(super) const MAX_BUFFER_SIZE: u32 = 1 << 20;
pub(super) const BUFFER_HEADER_SIZE: u32 = 0x1000;

pub(super) fn reply_ok<T: ByteValued>(
    out: Option<T>,
    data: Option<&[u8]>,
    unique: u64,
    w: Writer,
) -> Result<usize> {
    reply(w, unique, 0, out.as_ref().map(ByteValued::as_slice), data)
}

pub(super) fn reply_error(e: io::Error, unique: u64, w: Writer) -> Result<usize> {
    debug!("reply error unique={unique} errno={:?}", e.raw_os_error());
    reply(
        w,
        unique,
        -e.raw_os_error().unwrap_or(libc::EIO),
        None,
        None,
    )
}

fn reply(
    mut w: Writer,
    unique: u64,
    error: i32,
    out: Option<&[u8]>,
    data: Option<&[u8]>,
) -> Result<usize> {
    let len = size_of::<OutHeader>() + out.map_or(0, <[u8]>::len) + data.map_or(0, <[u8]>::len);
    let header = OutHeader {
        len: len as u32,
        error,
        unique,
    };
    for bytes in [Some(header.as_slice()), out, data].into_iter().flatten() {
        w.write_all(bytes).map_err(Error::EncodeMessage)?;
    }
    debug_assert_eq!(len, w.bytes_written());
    Ok(w.bytes_written())
}

pub(super) fn add_dirent(
    cursor: &mut Writer,
    max: u32,
    d: DirEntry,
    entry: Option<Entry>,
) -> io::Result<usize> {
    let overflow = || linux_error(io::Error::from_raw_os_error(libc::EOVERFLOW));
    let namelen = u32::try_from(d.name.len()).map_err(|_| overflow())?;
    let len = size_of::<Dirent>()
        .checked_add(d.name.len())
        .ok_or_else(overflow)?;
    let padded = len.checked_next_multiple_of(8).ok_or_else(overflow)?;
    let total = padded
        .checked_add(if entry.is_some() {
            size_of::<EntryOut>()
        } else {
            0
        })
        .ok_or_else(overflow)?;
    if (max as usize).saturating_sub(cursor.bytes_written()) < total {
        return Ok(0);
    }
    if let Some(entry) = entry {
        cursor.write_all(EntryOut::from(entry).as_slice())?;
    }
    let dirent = Dirent {
        ino: d.ino,
        off: d.offset,
        namelen,
        type_: d.type_,
    };
    cursor.write_all(dirent.as_slice())?;
    cursor.write_all(d.name)?;
    cursor.write_all(&[0; 8][..padded - len])?;
    Ok(total)
}

pub(super) fn bytes_to_cstr(buf: &[u8]) -> Result<&CStr> {
    CStr::from_bytes_with_nul(buf).map_err(Error::InvalidCString)
}

fn take_object<T: ByteValued>(data: &[u8]) -> Result<(T, &[u8])> {
    let (bytes, remaining) = data
        .split_at_checked(size_of::<T>())
        .ok_or_else(|| Error::DecodeMessage(einval()))?;
    // SAFETY: bytes contains exactly one T; ByteValued permits all bit patterns.
    let object = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<T>()) };
    Ok((object, remaining))
}

fn parse_security_context(count: u32, data: &[u8]) -> Result<Option<SecContext>> {
    match count {
        0 => return Ok(None),
        1 => {}
        _ => return Err(Error::DecodeMessage(einval())),
    }
    let (header, data) = take_object::<Secctx>(data)?;
    if header.size == 0 {
        return Err(Error::DecodeMessage(einval()));
    }
    let name = data
        .split_inclusive(|c| *c == 0)
        .next()
        .ok_or(Error::MissingParameter)?;
    // The label has an explicit length; alignment padding is not part of it.
    let label = data[name.len()..]
        .get(..header.size as usize)
        .ok_or_else(|| Error::DecodeMessage(einval()))?;
    Ok(Some(SecContext {
        name: CString::from_vec_with_nul(name.to_vec()).map_err(Error::InvalidCString2)?,
        secctx: label.to_vec(),
    }))
}

pub(super) fn get_extensions(
    options: FsOptions,
    skip: usize,
    request: &[u8],
) -> Result<Extensions> {
    let mut extensions = Extensions::default();
    if !options.intersects(FsOptions::SECURITY_CTX | FsOptions::CREATE_SUPP_GROUP) {
        return Ok(extensions);
    }
    let mut buf = request
        .get(skip..)
        .ok_or_else(|| Error::DecodeMessage(einval()))?;
    // A present context with count zero is distinct from a missing extension.
    let mut received = false;
    while !buf.is_empty() {
        let (header, rest) = take_object::<ExtHeader>(buf)?;
        let size = (header.size as usize)
            .checked_sub(size_of::<ExtHeader>())
            .ok_or(Error::InvalidHeaderLength)?;
        let (payload, next) = rest
            .split_at_checked(size)
            .ok_or(Error::InvalidHeaderLength)?;
        match ExtType::try_from(header.ext_type) {
            Ok(ExtType::SecCtx(count))
                if options.contains(FsOptions::SECURITY_CTX) && !received =>
            {
                extensions.secctx = parse_security_context(count, payload)?;
                received = true;
            }
            _ => return Err(Error::DecodeMessage(einval())),
        }
        buf = next;
    }
    if options.contains(FsOptions::SECURITY_CTX) && !received {
        return Err(Error::MissingExtension);
    }
    Ok(extensions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::virtio::descriptor_utils::{create_descriptor_chain, DescriptorType};
    use vm_memory::{Bytes, GuestAddress, GuestMemoryMmap};

    const BUFFER: GuestAddress = GuestAddress(0x100);

    fn writer(memory: &GuestMemoryMmap, size: u32) -> Writer<'_> {
        let chain = create_descriptor_chain(
            memory,
            GuestAddress(0),
            BUFFER,
            vec![(DescriptorType::Writable, size)],
            0,
        )
        .unwrap();
        Writer::new(memory, chain).unwrap()
    }

    #[rstest::rstest]
    fn reply_preserves_header_payload_and_linux_errno() {
        let memory = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 4096)]).unwrap();
        let len = reply_ok(Some(42u32), Some(b"abc"), 7, writer(&memory, 23)).unwrap();
        assert_eq!(len, 23);
        let mut bytes = [0; 23];
        memory.read_slice(&mut bytes, BUFFER).unwrap();
        assert_eq!(&bytes[..4], &23u32.to_le_bytes());
        assert_eq!(&bytes[4..8], &[0; 4]);
        assert_eq!(&bytes[8..16], &7u64.to_le_bytes());
        assert_eq!(&bytes[16..20], &42u32.to_le_bytes());
        assert_eq!(&bytes[20..], b"abc");

        let unsupported = linux_error(io::Error::from_raw_os_error(libc::ENOSYS));
        assert_eq!(
            reply_error(unsupported, 9, writer(&memory, 16)).unwrap(),
            16
        );
        let header: OutHeader = memory.read_obj(BUFFER).unwrap();
        assert_eq!((header.len, header.error, header.unique), (16, -38, 9));
        assert!(matches!(
            reply_ok(None::<u8>, None, 1, writer(&memory, 15)),
            Err(Error::EncodeMessage(_))
        ));
    }

    #[rstest::rstest]
    #[case::padded(b"a")]
    #[case::aligned(b"abcdefgh")]
    fn dirent_budget_includes_alignment(#[case] name: &[u8]) {
        let memory = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 4096)]).unwrap();
        memory.write_slice(&[0xff; 32], BUFFER).unwrap();
        let mut out = writer(&memory, 32);
        let entry = || DirEntry {
            ino: 11,
            offset: 15,
            type_: 8,
            name,
        };
        assert_eq!(add_dirent(&mut out, 31, entry(), None).unwrap(), 0);
        assert_eq!(out.bytes_written(), 0);
        assert_eq!(add_dirent(&mut out, 32, entry(), None).unwrap(), 32);
        let mut bytes = [0; 32];
        memory.read_slice(&mut bytes, BUFFER).unwrap();
        assert_eq!(&bytes[..8], &11u64.to_le_bytes());
        assert_eq!(&bytes[8..16], &15u64.to_le_bytes());
        assert_eq!(&bytes[16..20], &(name.len() as u32).to_le_bytes());
        assert_eq!(&bytes[20..24], &8u32.to_le_bytes());
        assert_eq!(&bytes[24..24 + name.len()], name);
        assert!(bytes[24 + name.len()..].iter().all(|&b| b == 0));
    }

    #[rstest::rstest]
    fn security_context_keeps_binary_labels_and_distinguishes_absence() {
        let options = FsOptions::SECURITY_CTX;
        let mut bytes = b"name\0".to_vec();
        bytes.extend_from_slice(
            ExtHeader {
                size: 24,
                ext_type: 1,
            }
            .as_slice(),
        );
        bytes.extend_from_slice(
            Secctx {
                size: 3,
                padding: 0,
            }
            .as_slice(),
        );
        bytes.extend_from_slice(b"lsm\0a\0b\0");
        let ctx = get_extensions(options, 5, &bytes).unwrap().secctx.unwrap();
        assert_eq!(ctx.name.as_bytes(), b"lsm");
        assert_eq!(ctx.secctx, b"a\0b");
        let empty = ExtHeader {
            size: 8,
            ext_type: 0,
        };
        assert!(get_extensions(options, 0, empty.as_slice())
            .unwrap()
            .secctx
            .is_none());
        assert!(matches!(
            get_extensions(options, 0, &[]),
            Err(Error::MissingExtension)
        ));
        bytes.extend_from_slice(empty.as_slice());
        assert!(matches!(
            get_extensions(options, 5, &bytes),
            Err(Error::DecodeMessage(_))
        ));
    }

    #[rstest::rstest]
    #[case::undersized(7, 0)]
    #[case::truncated(9, 0)]
    #[case::unsupported(8, 32)]
    fn invalid_extensions_are_rejected(#[case] size: u32, #[case] ext_type: u32) {
        let header = ExtHeader { size, ext_type };
        assert!(get_extensions(FsOptions::SECURITY_CTX, 0, header.as_slice()).is_err());
    }
}
