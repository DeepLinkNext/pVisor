// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, vec::Vec};

use smoltcp::socket::{
    tcp::SocketBuffer,
    udp::{PacketBuffer, PacketMetadata},
};

pub(super) type RawTcpSocket = smoltcp::socket::tcp::Socket<'static>;
pub type RawUdpSocket = smoltcp::socket::udp::Socket<'static>;

fn buffer<T: Copy>(len: usize, initial: T) -> Option<Vec<T>> {
    let mut slots = Vec::new();
    slots.try_reserve_exact(len).ok()?;
    slots.resize(len, initial);
    Some(slots)
}

pub(super) fn new_tcp_socket() -> Option<Box<RawTcpSocket>> {
    let rx = SocketBuffer::new(buffer(TCP_RECV_BUF_LEN, 0)?);
    let tx = SocketBuffer::new(buffer(TCP_SEND_BUF_LEN, 0)?);
    Some(Box::new(RawTcpSocket::new(rx, tx)))
}

pub(super) fn new_udp_socket() -> Option<Box<RawUdpSocket>> {
    fn packets(len: usize) -> Option<PacketBuffer<'static>> {
        Some(PacketBuffer::new(
            buffer(UDP_METADATA_LEN, PacketMetadata::EMPTY)?,
            buffer(len, 0)?,
        ))
    }
    let rx = packets(UDP_RECV_PAYLOAD_LEN)?;
    let tx = packets(UDP_SEND_PAYLOAD_LEN)?;
    Some(Box::new(RawUdpSocket::new(rx, tx)))
}

// TCP socket buffer sizes:
//
// According to
// <https://github.com/torvalds/linux/blob/9852d85ec9d492ebef56dc5f229416c925758edc/include/net/sock.h#L2798-L2806>
// and
// <https://github.com/torvalds/linux/blob/9852d85ec9d492ebef56dc5f229416c925758edc/net/core/sock.c#L286-L287>,
// it seems that the socket buffer should be 256 packets * 256 bytes/packet = 65536 bytes by
// default. However, the loopback MTU is also 65536 bytes, and having the same size for the socket
// buffer and the MTU will cause the implementation of Nagle's algorithm in smoltcp to behave
// abnormally (see <https://github.com/asterinas/asterinas/pull/1396>). So the socket buffer size
// is increased from 64K to 128K.
//
// TODO: Consider allowing user programs to set the socket buffer length via `setsockopt` system calls.
pub const TCP_RECV_BUF_LEN: usize = 65536 * 2;
pub const TCP_SEND_BUF_LEN: usize = 65536 * 2;

// UDP socket buffer sizes:
pub const UDP_SEND_PAYLOAD_LEN: usize = 65536;
pub const UDP_RECV_PAYLOAD_LEN: usize = 65536;
const UDP_METADATA_LEN: usize = 256;
