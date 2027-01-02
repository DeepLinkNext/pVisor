// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::{
    errors::udp::{RecvError, SendError},
    wire::IpEndpoint,
};

use crate::{
    events::IoEvents,
    net::{
        iface::{Iface, UdpSocket},
        route,
        socket::util::{RecvFlags, RecvOutput, SendFlags, datagram_common},
    },
    prelude::*,
    util::{MultiRead, MultiWrite},
};

pub(super) struct BoundDatagram {
    // smoltcp queues are drained by their owning interface. All queues notify
    // the same pollee and share one logical port.
    sockets: Vec<UdpSocket>,
    remote_endpoint: Option<IpEndpoint>,
}

impl BoundDatagram {
    pub(super) fn new(sockets: Vec<UdpSocket>) -> Self {
        debug_assert!(!sockets.is_empty());
        Self {
            sockets,
            remote_endpoint: None,
        }
    }

    pub(super) fn single_iface(&self) -> Option<&Arc<Iface>> {
        (self.sockets.len() == 1).then(|| self.sockets[0].iface())
    }

    pub(super) fn set_can_reuse(&self, reuse: bool) {
        for socket in &self.sockets {
            socket.bound_port().set_can_reuse(reuse);
        }
    }

    pub(super) fn take_error(&self) -> Option<Error> {
        self.sockets
            .iter()
            .any(UdpSocket::take_port_unreachable)
            .then(|| Error::new(Errno::ECONNREFUSED))
    }
}

impl datagram_common::Bound for BoundDatagram {
    type Endpoint = IpEndpoint;

    fn local_endpoint(&self) -> Self::Endpoint {
        self.sockets[0].local_endpoint()
    }

    fn remote_endpoint(&self) -> Option<&Self::Endpoint> {
        self.remote_endpoint.as_ref()
    }

    fn set_remote_endpoint(&mut self, endpoint: &Self::Endpoint) {
        for socket in &self.sockets {
            socket.set_peer(*endpoint);
        }
        self.remote_endpoint = Some(*endpoint);
    }

    fn try_recv(
        &self,
        writer: &mut dyn MultiWrite,
        flags: RecvFlags,
    ) -> Result<(RecvOutput, Self::Endpoint)> {
        // recv holds the UDP spinlock across the callback. Snapshot only the
        // requested prefix and fault in the destination after dropping it.
        let limit = writer.sum_lens();
        let mut data = Vec::new();
        for socket in &self.sockets {
            let result = socket.recv(flags.receive_behavior(), |packet, meta| {
                let len = limit.min(packet.len());
                data.try_reserve_exact(len)
                    .map_err(|_| Error::new(Errno::ENOMEM))?;
                data.extend_from_slice(&packet[..len]);
                Ok::<_, Error>((meta.endpoint, packet.len()))
            });

            let (endpoint, len) = match result {
                Ok(result) => result?,
                Err(RecvError::Exhausted) => continue,
                Err(RecvError::Truncated) => unreachable!("`recv` cannot truncate packets"),
            };
            let copied = writer.write(&mut VmReader::from(data.as_slice()))?;
            return Ok((RecvOutput::new_for_packet(flags, copied, len), endpoint));
        }
        return_errno_with_message!(Errno::EAGAIN, "the receive buffer is empty")
    }

    fn try_send(
        &self,
        reader: &mut dyn MultiRead,
        remote: &Self::Endpoint,
        _flags: SendFlags,
    ) -> Result<usize> {
        let socket = if self.sockets.len() == 1 {
            &self.sockets[0]
        } else {
            let iface = route::lookup_iface(remote.addr)?;
            self.sockets
                .iter()
                .find(|s| Arc::ptr_eq(s.iface(), &iface))
                .ok_or(Errno::ENETUNREACH)?
        };
        // Finish the fallible copy before reserving a packet in the socket.
        let len = reader.sum_lens();
        if len > socket.raw_with(|socket| socket.payload_send_capacity()) {
            return_errno!(Errno::EMSGSIZE);
        }
        let mut data = Vec::new();
        data.try_reserve_exact(len)
            .map_err(|_| Error::new(Errno::ENOMEM))?;
        data.resize(len, 0);
        reader.read(&mut VmWriter::from(data.as_mut_slice()))?;
        let result = socket.send(len, *remote, |buf| buf.copy_from_slice(&data));
        match result {
            Ok(()) => Ok(len),
            Err(SendError::TooLarge) => {
                return_errno_with_message!(Errno::EMSGSIZE, "the message is too large");
            }
            Err(SendError::Unaddressable) => {
                return_errno_with_message!(Errno::EINVAL, "the destination address is invalid");
            }
            Err(SendError::BufferFull) => {
                return_errno_with_message!(Errno::EAGAIN, "the send buffer is full");
            }
        }
    }

    fn check_io_events(&self) -> IoEvents {
        let mut events = IoEvents::empty();
        for bound in &self.sockets {
            bound.raw_with(|socket| {
                if socket.can_recv() {
                    events |= IoEvents::IN;
                }
                if socket.can_send() {
                    events |= IoEvents::OUT;
                }
            });
            if bound.has_port_unreachable() {
                events |= IoEvents::ERR;
            }
        }
        events
    }
}
