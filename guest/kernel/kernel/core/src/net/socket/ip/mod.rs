// SPDX-License-Identifier: MPL-2.0

mod addr;
mod common;
mod datagram;
mod ioctl;
pub(crate) mod options;
mod stream;
pub(in crate::net) use stream::init_direct_ring;

// RNGK has one network namespace per VM. This threshold does not apply to vsock.
pub(crate) static UNPRIVILEGED_PORT_START: core::sync::atomic::AtomicU16 =
    core::sync::atomic::AtomicU16::new(1024);

pub(crate) use addr::IpAddressFamily;
pub(crate) use datagram::DatagramSocket;
pub(in crate::net) use datagram::observer::DatagramObserver;
pub(in crate::net) use stream::observer::StreamObserver;
pub(crate) use stream::{StreamSocket, options as stream_options};
