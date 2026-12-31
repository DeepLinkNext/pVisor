// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::{
    errors::udp::{RecvError, SendError},
    wire::IpEndpoint,
};

use crate::{
    events::IoEvents,
    net::{
        iface::{BoundUdpPort, Iface, UdpSocket},
        socket::util::{RecvFlags, RecvOutput, SendFlags, datagram_common},
    },
    prelude::*,
    util::{MultiRead, MultiWrite},
};

pub(super) struct BoundDatagram {
    bound_socket: UdpSocket,
    remote_endpoint: Option<IpEndpoint>,
}

impl BoundDatagram {
    pub(super) fn new(bound_socket: UdpSocket) -> Self {
        Self {
            bound_socket,
            remote_endpoint: None,
        }
    }

    pub(super) fn iface(&self) -> &Arc<Iface> {
        self.bound_socket.iface()
    }

    pub(super) fn bound_port(&self) -> &BoundUdpPort {
        self.bound_socket.bound_port()
    }

    pub(super) fn take_error(&self) -> Option<Error> {
        self.bound_socket
            .take_port_unreachable()
            .then(|| Error::new(Errno::ECONNREFUSED))
    }
}

impl datagram_common::Bound for BoundDatagram {
    type Endpoint = IpEndpoint;

    fn local_endpoint(&self) -> Self::Endpoint {
        self.bound_socket.local_endpoint()
    }

    fn remote_endpoint(&self) -> Option<&Self::Endpoint> {
        self.remote_endpoint.as_ref()
    }

    fn set_remote_endpoint(&mut self, endpoint: &Self::Endpoint) {
        self.bound_socket.set_peer(*endpoint);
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
        let result = self
            .bound_socket
            .recv(flags.receive_behavior(), |packet, meta| {
                let len = limit.min(packet.len());
                data.try_reserve_exact(len)
                    .map_err(|_| Error::new(Errno::ENOMEM))?;
                data.extend_from_slice(&packet[..len]);
                Ok::<_, Error>((meta.endpoint, packet.len()))
            });

        match result {
            Ok(result) => {
                let (endpoint, len) = result?;
                let copied = writer.write(&mut VmReader::from(data.as_slice()))?;
                Ok((RecvOutput::new_for_packet(flags, copied, len), endpoint))
            }
            Err(RecvError::Exhausted) => {
                return_errno_with_message!(Errno::EAGAIN, "the receive buffer is empty")
            }
            Err(RecvError::Truncated) => {
                unreachable!("`recv` should never fail with `RecvError::Truncated`")
            }
        }
    }

    fn try_send(
        &self,
        reader: &mut dyn MultiRead,
        remote: &Self::Endpoint,
        _flags: SendFlags,
    ) -> Result<usize> {
        // Finish the fallible copy before reserving a packet in the socket.
        let len = reader.sum_lens();
        if len
            > self
                .bound_socket
                .raw_with(|socket| socket.payload_send_capacity())
        {
            return_errno!(Errno::EMSGSIZE);
        }
        let mut data = Vec::new();
        data.try_reserve_exact(len)
            .map_err(|_| Error::new(Errno::ENOMEM))?;
        data.resize(len, 0);
        reader.read(&mut VmWriter::from(data.as_mut_slice()))?;
        let result = self
            .bound_socket
            .send(len, *remote, |buf| buf.copy_from_slice(&data));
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
        self.bound_socket.raw_with(|socket| {
            let mut events = IoEvents::empty();

            if socket.can_recv() {
                events |= IoEvents::IN;
            }

            if socket.can_send() {
                events |= IoEvents::OUT;
            }

            if self.bound_socket.has_port_unreachable() {
                events |= IoEvents::ERR;
            }

            events
        })
    }
}
