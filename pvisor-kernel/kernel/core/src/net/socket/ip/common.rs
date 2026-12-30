// SPDX-License-Identifier: MPL-2.0

use aster_bigtcp::{
    errors::BindError,
    iface::BindPortConfig,
    wire::{IpAddress, IpEndpoint, Ipv4Address, Ipv6Address},
};

use crate::{
    net::{
        iface::{Iface, iter_all_ifaces},
        route,
        socket::util::check_port_privilege,
    },
    prelude::*,
};

fn bind_config(
    endpoint: &IpEndpoint,
    can_reuse: bool,
    reuse_port: bool,
) -> Result<BindPortConfig> {
    // Port zero asks the IP port allocator for an unprivileged ephemeral port.
    if endpoint.port != 0 {
        check_port_privilege(endpoint.port)?;
    }
    Ok(BindPortConfig::with_reuse_port(*endpoint, can_reuse, reuse_port))
}

pub(super) fn resolve_bind_iface_and_config(
    endpoint: &IpEndpoint,
    can_reuse: bool,
    reuse_port: bool,
) -> Result<(Arc<Iface>, BindPortConfig)> {
    let bind_port_config = bind_config(endpoint, can_reuse, reuse_port)?;
    let iface = if endpoint.addr == IpAddress::Ipv4(Ipv4Address::UNSPECIFIED) {
        // Port reservations are per interface. Only a single interface can
        // provide the full wildcard reservation without a cross-interface table.
        let mut ifaces = iter_all_ifaces();
        let iface = ifaces.next().ok_or(Errno::EADDRNOTAVAIL)?;
        if ifaces.next().is_some() {
            return_errno!(Errno::EADDRNOTAVAIL);
        }
        iface.clone()
    } else {
        route::lookup_local_iface(endpoint.addr)?
    };

    Ok((iface, bind_port_config))
}

impl From<BindError> for Error {
    fn from(value: BindError) -> Self {
        match value {
            BindError::Exhausted => {
                Error::with_message(Errno::EAGAIN, "no ephemeral port is available")
            }
            BindError::InUse => {
                Error::with_message(Errno::EADDRINUSE, "the address is already in use")
            }
        }
    }
}

pub(super) fn get_ephemeral_endpoint(remote_endpoint: &IpEndpoint) -> Result<IpEndpoint> {
    let route_dst = remote_endpoint.addr;
    let iface = route::lookup_iface(route_dst)?;

    let source = match route_dst {
        IpAddress::Ipv4(_) => iface
            .ipv4_cidr()
            .map(|cidr| IpAddress::Ipv4(cidr.address()))
            .ok_or_else(|| {
                Error::with_message(
                    Errno::EADDRNOTAVAIL,
                    "the route output iface has no IPv4 address",
                )
            })?,
        IpAddress::Ipv6(_) => iface
            .ipv6_cidr()
            .map(|cidr| IpAddress::Ipv6(cidr.address()))
            .ok_or_else(|| {
                Error::with_message(
                    Errno::EADDRNOTAVAIL,
                    "the route output iface has no IPv6 address",
                )
            })?,
    };

    Ok(IpEndpoint::new(source, 0))
}

/// Maps an unspecified `connect` destination to the loopback address.
///
/// Linux treats `connect` to an unspecified address as connecting to localhost.
///
/// Reference: <https://elixir.bootlin.com/linux/v7.0/source/net/ipv4/route.c#L2803-L2812>.
/// Reference: <https://elixir.bootlin.com/linux/v7.0/source/net/ipv6/tcp_ipv6.c#L171-L181>.
pub(super) fn map_unspecified_to_localhost(mut endpoint: IpEndpoint) -> IpEndpoint {
    endpoint.addr = match endpoint.addr {
        IpAddress::Ipv4(address) if address.is_unspecified() => Ipv4Address::LOCALHOST.into(),
        IpAddress::Ipv6(address) if address.is_unspecified() => Ipv6Address::LOCALHOST.into(),
        address => address,
    };
    endpoint
}
