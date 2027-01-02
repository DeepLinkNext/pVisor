// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::{
    errors::udp::BindError,
    socket::UdpSocket,
    wire::{IpAddress, IpEndpoint, Ipv4Address},
};

use super::{bound::BoundDatagram, observer::DatagramObserver};
use crate::{
    events::IoEvents,
    net::{
        iface::{BoundUdpPort, iter_all_ifaces},
        route,
        socket::{
            ip::common::{bind_config, get_ephemeral_endpoint, map_unspecified_to_localhost},
            util::datagram_common,
        },
    },
    prelude::*,
    process::signal::Pollee,
};

pub(super) struct UnboundDatagram {
    _private: (),
}

impl UnboundDatagram {
    pub(super) fn new() -> Self {
        Self { _private: () }
    }
}

pub(super) struct BindOptions {
    pub(super) can_reuse: bool,
}

impl datagram_common::Unbound for UnboundDatagram {
    type Endpoint = IpEndpoint;
    type BindOptions = BindOptions;

    type Bound = BoundDatagram;

    fn bind(
        &mut self,
        endpoint: &Self::Endpoint,
        pollee: &Pollee,
        options: BindOptions,
    ) -> Result<Self::Bound> {
        let config = bind_config(endpoint, options.can_reuse, false)?;
        let ports = if endpoint.addr == IpAddress::Ipv4(Ipv4Address::UNSPECIFIED) {
            BoundUdpPort::bind_wildcard(iter_all_ifaces().as_slice(), config)?
        } else {
            vec![route::lookup_local_iface(endpoint.addr)?.bind_udp(config)?]
        };
        let mut sockets = Vec::new();
        sockets
            .try_reserve_exact(ports.len())
            .map_err(|_| Errno::ENOBUFS)?;
        for port in ports {
            let socket = UdpSocket::new_bind(port, DatagramObserver::new(pollee.clone())).map_err(
                |(_, err)| match err {
                    BindError::NoBuffers => Errno::ENOBUFS,
                    BindError::InvalidEndpoint => Errno::EINVAL,
                },
            )?;
            sockets.push(socket);
        }

        Ok(BoundDatagram::new(sockets))
    }

    fn bind_ephemeral(
        &mut self,
        remote_endpoint: &Self::Endpoint,
        pollee: &Pollee,
    ) -> Result<Self::Bound> {
        let endpoint = {
            let remote_endpoint = map_unspecified_to_localhost(*remote_endpoint);
            get_ephemeral_endpoint(&remote_endpoint)?
        };
        self.bind(&endpoint, pollee, BindOptions { can_reuse: false })
    }

    fn check_io_events(&self) -> IoEvents {
        IoEvents::OUT
    }
}
