// SPDX-License-Identifier: MPL-2.0

mod iface;
mod route;
pub(crate) mod socket;
pub(crate) mod uts_ns;

pub(crate) fn tcp_listener_endpoints() -> alloc::vec::Vec<aster_bigtcp::wire::IpEndpoint> {
    // A wildcard listener is registered on every interface but has one procfs row.
    iface::iter_all_ifaces()
        .enumerate()
        .flat_map(|(index, iface)| {
            iface
                .tcp_listener_endpoints()
                .into_iter()
                .filter(move |endpoint| index == 0 || !endpoint.addr.is_unspecified())
        })
        .collect()
}

pub(crate) fn init() {
    iface::init();
    route::init();
    socket::netlink::init();
    socket::vsock::init();
    socket::ip::init_direct_ring();
}

/// Lazy init should be called after spawning init thread.
pub(crate) fn init_in_first_kthread() {
    iface::init_in_first_kthread();
}
