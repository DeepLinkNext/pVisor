// SPDX-License-Identifier: MPL-2.0

use alloc::{
    collections::btree_map::{BTreeMap, Entry},
    sync::Arc,
    vec::Vec,
};
use core::{
    ops::Deref,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

use aster_softirq::BottomHalfDisabled;
use bitflags::bitflags;
use int_to_c_enum::TryFromInt;
use ostd::sync::{SpinLock, SpinLockGuard};
use smoltcp::{
    iface::{Context, Route},
    wire::{IpAddress, IpEndpoint, Ipv4Cidr, Ipv6Address, Ipv6Cidr},
};

use super::{
    Iface, InterfaceName,
    poll::{PollContext, SocketTableAction},
    poll_iface::PollableIface,
    port::BindPortConfig,
    time::get_network_timestamp,
};
use crate::{
    device::{AnyNetworkDevice, WithDevice},
    errors::BindError,
    ext::Ext,
    iface::ScheduleNextPoll,
    packet::{FreshTxPacket, LinkLayer, NetworkLayer, RxPacket, TxPacket},
    socket::{TcpListenerBg, UdpSocketBg},
    socket_table::{ListenerKey, SocketTable},
};

pub struct IfaceCommon<E: Ext> {
    index: u32,
    name: InterfaceName,
    type_: InterfaceType,
    flags: InterfaceFlags,

    interface: SpinLock<PollableIface<E>, BottomHalfDisabled>,
    used_ports: SpinLock<PortTable, BottomHalfDisabled>,
    sockets: SpinLock<SocketTable<E>, BottomHalfDisabled>,
    sched_poll: E::ScheduleNextPoll,
}

pub(super) struct TxPacketWithDst {
    pub(super) packet: TxPacket<NetworkLayer>,
    pub(super) dst_addr: IpAddress,
}

pub(super) enum PhyProcessResult {
    Ip(RxPacket<NetworkLayer>),
    Ipv4(RxPacket<NetworkLayer>),
    Ipv6(RxPacket<NetworkLayer>),
    Tx(TxPacket<LinkLayer>),
}

pub(super) trait PollPhy {
    fn process(
        &self,
        packet: RxPacket<LinkLayer>,
        iface_cx: &mut Context,
    ) -> Option<PhyProcessResult>;

    fn dispatch(
        &self,
        packet: TxPacketWithDst,
        iface_cx: &mut Context,
    ) -> Option<TxPacket<LinkLayer>>;

    fn alloc_tx_buffer(&self, payload_len: usize) -> Result<FreshTxPacket, ostd::Error>;
}

/// A normalized IP address for binding purposes.
///
/// IPv4 addresses are normalized to IPv4-mapped IPv6 addresses. IPv6 addresses
/// remain unchanged.
///
/// IPv4-mapped IPv6 addresses (`::ffff:x.x.x.x`) should be treated as equivalent
/// to their IPv4 counterparts for binding purposes. This ensures that binding
/// to `192.0.2.1:80` and `::ffff:192.0.2.1:80` are treated as the same.
//
// The socket layer selects the transport before reserving ports.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct NormalizedAddress(Ipv6Address);

impl From<IpAddress> for NormalizedAddress {
    fn from(value: IpAddress) -> Self {
        match value {
            IpAddress::Ipv4(ipv4) => Self(ipv4.to_ipv6_mapped()),
            IpAddress::Ipv6(ipv6) => Self(ipv6),
        }
    }
}

impl<E: Ext> IfaceCommon<E> {
    pub(super) fn new(
        name: InterfaceName,
        type_: InterfaceType,
        flags: InterfaceFlags,
        interface: smoltcp::iface::Interface,
        sched_poll: E::ScheduleNextPoll,
    ) -> Self {
        let index = INTERFACE_INDEX_ALLOCATOR.fetch_add(1, Ordering::Relaxed);

        Self {
            index,
            name,
            type_,
            flags,
            interface: SpinLock::new(PollableIface::new(interface)),
            used_ports: SpinLock::new(PortTable::new()),
            sockets: SpinLock::new(SocketTable::new()),
            sched_poll,
        }
    }

    pub(super) fn index(&self) -> u32 {
        self.index
    }

    pub(super) fn name(&self) -> &InterfaceName {
        &self.name
    }

    pub(super) fn type_(&self) -> InterfaceType {
        self.type_
    }

    pub(super) fn flags(&self) -> InterfaceFlags {
        self.flags
    }

    pub(super) fn ipv4_cidr(&self) -> Option<Ipv4Cidr> {
        self.interface.lock().ipv4_cidr()
    }

    pub(super) fn ipv6_cidr(&self) -> Option<Ipv6Cidr> {
        self.interface.lock().ipv6_cidr()
    }

    pub(super) fn routes(&self) -> Vec<Route> {
        self.interface.lock().routes()
    }

    pub(super) fn sched_poll(&self) -> &E::ScheduleNextPoll {
        &self.sched_poll
    }
}

/// An allocator that allocates a unique index for each interface.
//
// FIXME: This allocator is specific to each network namespace.
static INTERFACE_INDEX_ALLOCATOR: AtomicU32 = AtomicU32::new(1);

// Lock order: `interface` -> `sockets`
impl<E: Ext> IfaceCommon<E> {
    /// Acquires the lock to the interface.
    pub(crate) fn interface(&self) -> SpinLockGuard<'_, PollableIface<E>, BottomHalfDisabled> {
        self.interface.lock()
    }

    /// Acquires the lock to the socket table.
    pub(crate) fn sockets(&self) -> SpinLockGuard<'_, SocketTable<E>, BottomHalfDisabled> {
        self.sockets.lock()
    }
}

const IP_LOCAL_PORT_START: u16 = 32768;
const IP_LOCAL_PORT_END: u16 = 60999;

impl<E: Ext> IfaceCommon<E> {
    pub(super) fn bind_tcp(
        &self,
        iface: Arc<dyn Iface<E>>,
        config: BindPortConfig,
    ) -> Result<BoundTcpPort<E>, BindError> {
        // Serialize reusable binds with listen(). Backlog allocation already holds sockets.
        if config.can_reuse()
            && !config.is_backlog()
            && let Some(port) = config.port()
        {
            let sockets = self.sockets();
            let key = ListenerKey::new(config.addr(), port);
            if sockets.listeners_conflict(&key, config.reuse_port()) {
                return Err(BindError::InUse);
            }
        }
        self.bind(iface, config, PortProtocol::Tcp)
            .map(|port| BoundTcpPort(port, Vec::new()))
    }

    pub(super) fn bind_udp(
        &self,
        iface: Arc<dyn Iface<E>>,
        config: BindPortConfig,
    ) -> Result<BoundUdpPort<E>, BindError> {
        self.bind(iface, config, PortProtocol::Udp)
            .map(BoundUdpPort)
    }

    fn bind(
        &self,
        iface: Arc<dyn Iface<E>>,
        config: BindPortConfig,
        protocol: PortProtocol,
    ) -> Result<BoundPort<E>, BindError> {
        let addr = config.addr();
        let reuse_port = config.reuse_port();
        let (port, can_reuse) = self.used_ports.lock().bind(config, protocol)?;
        Ok(BoundPort {
            iface,
            addr,
            port,
            protocol,
            can_reuse: AtomicBool::new(can_reuse),
            reuse_port,
        })
    }

    /// Releases the port so that it can be used again.
    fn release_port(&self, addr: IpAddress, port: u16, can_reuse: bool, protocol: PortProtocol) {
        self.used_ports
            .lock()
            .release(addr, port, can_reuse, protocol);
    }
}

impl<E: Ext> IfaceCommon<E> {
    pub(crate) fn register_udp_socket(&self, socket: Arc<UdpSocketBg<E>>) {
        let mut sockets = self.sockets.lock();
        sockets.insert_udp_socket(socket);
    }

    pub(crate) fn remove_tcp_listener(&self, socket: &Arc<TcpListenerBg<E>>) {
        let mut sockets = self.sockets.lock();
        let removed = sockets.remove_listener(socket);
        debug_assert!(removed.is_some());
    }

    pub(crate) fn remove_udp_socket(&self, socket: &Arc<UdpSocketBg<E>>) {
        let mut sockets = self.sockets.lock();
        let removed = sockets.remove_udp_socket(socket);
        debug_assert!(removed.is_some());
    }
}

impl<E: Ext> IfaceCommon<E> {
    pub(super) fn poll<D: WithDevice>(&self, driver: &D, phy: &dyn PollPhy) {
        driver.with(|device| self.do_poll_and_notify(device, phy));
    }

    fn do_poll_and_notify(&self, device: &mut dyn AnyNetworkDevice, phy: &dyn PollPhy) {
        let next_poll = self.do_poll(device, phy);
        device.notify_poll_end();
        self.sched_poll.schedule_next_poll(next_poll);
    }

    fn do_poll(&self, device: &mut dyn AnyNetworkDevice, phy: &dyn PollPhy) -> Option<u64> {
        let mut interface = self.interface();
        interface.context_mut().now = get_network_timestamp();

        let mut sockets = self.sockets.lock();
        let mut socket_actions = Vec::new();

        let mut context = PollContext::new(
            self.index,
            interface.as_mut(),
            &sockets,
            &mut socket_actions,
        );
        context.poll_ingress(device, phy);
        context.poll_egress(device, phy);

        // Insert new connections and remove dead connections.
        for action in socket_actions.into_iter() {
            match action {
                SocketTableAction::AddTcpConn(new_tcp_conn) => {
                    let res = sockets.insert_connection(new_tcp_conn);
                    debug_assert!(res.is_ok());
                }
                SocketTableAction::DelTcpConn(dead_conn_key) => {
                    sockets.remove_dead_tcp_connection(&dead_conn_key);
                }
            }
        }

        // Note that only TCP connections can have timers set, so as far as the time to poll is
        // concerned, we only need to consider TCP connections.
        interface.next_poll_at_ms()
    }
}

/// A port bound to an iface.
///
/// When dropped, the port is automatically released.
pub struct BoundPort<E: Ext> {
    iface: Arc<dyn Iface<E>>,
    addr: IpAddress,
    port: u16,
    protocol: PortProtocol,
    can_reuse: AtomicBool,
    reuse_port: bool,
}

impl<E: Ext> BoundPort<E> {
    /// Returns a reference to the iface.
    pub fn iface(&self) -> &Arc<dyn Iface<E>> {
        &self.iface
    }

    /// Returns the port number.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns the bound IP address.
    pub fn addr(&self) -> &IpAddress {
        &self.addr
    }

    /// Returns the bound endpoint.
    pub fn endpoint(&self) -> IpEndpoint {
        IpEndpoint::new(self.addr, self.port)
    }

    /// Returns this socket's address reuse flag, not the aggregate port state.
    pub fn can_reuse(&self) -> bool {
        self.can_reuse.load(Ordering::Relaxed)
    }

    /// Returns whether this bound port enabled SO_REUSEPORT.
    pub fn reuse_port(&self) -> bool {
        self.reuse_port
    }

    /// Sets whether the port can be reused.
    pub fn set_can_reuse(&self, can_reuse: bool) {
        let iface_common = self.iface.common();
        let mut used_ports = iface_common.used_ports.lock();

        // Check after locking `used_ports` to avoid race conditions.
        if self.can_reuse.load(Ordering::Relaxed) == can_reuse {
            return;
        }

        let key = PortKey {
            addr: NormalizedAddress::from(self.addr),
            port: self.port,
            protocol: self.protocol,
        };
        used_ports.set_can_reuse(key, can_reuse);

        self.can_reuse.store(can_reuse, Ordering::Relaxed);
    }
}

// A wildcard uses the same port on every interface. No socket is published
// until all reservations succeed. Dropping a partial set rolls back a conflict.
fn bind_wildcard<E: Ext, P: Deref<Target = BoundPort<E>>>(
    ifaces: &[Arc<dyn Iface<E>>],
    config: BindPortConfig,
    bind: impl Fn(&Arc<dyn Iface<E>>, BindPortConfig) -> Result<P, BindError>,
) -> Result<Vec<P>, BindError> {
    let (first, rest) = ifaces.split_first().ok_or(BindError::Exhausted)?;
    let addr = config.addr();
    let reuse = config.can_reuse();
    let reuse_port = config.reuse_port();
    let requested = config.port().unwrap_or(0);
    let mut ports = Vec::with_capacity(ifaces.len());
    let mut start = None;
    'candidate: for _ in IP_LOCAL_PORT_START..=IP_LOCAL_PORT_END {
        let primary = bind(
            first,
            BindPortConfig::with_reuse_port(IpEndpoint::new(addr, requested), reuse, reuse_port),
        )?;
        let endpoint = primary.endpoint();
        if start == Some(endpoint.port) {
            break;
        }
        start.get_or_insert(endpoint.port);
        ports.push(primary);
        for iface in rest {
            let config = BindPortConfig::with_reuse_port(endpoint, reuse, reuse_port);
            match bind(iface, config) {
                Ok(port) => ports.push(port),
                Err(BindError::InUse) if requested == 0 => {
                    ports.clear();
                    continue 'candidate;
                }
                Err(err) => return Err(err),
            }
        }
        return Ok(ports);
    }
    Err(BindError::Exhausted)
}

impl<E: Ext> BoundUdpPort<E> {
    /// Reserve one IPv4 wildcard port across the supplied interfaces.
    /// Returns one port per interface in input order, or releases all reservations.
    pub fn bind_wildcard(
        ifaces: &[Arc<dyn Iface<E>>],
        config: BindPortConfig,
    ) -> Result<Vec<Self>, BindError> {
        bind_wildcard(ifaces, config, |iface, config| iface.bind_udp(config))
    }
}

impl<E: Ext> BoundTcpPort<E> {
    /// Reserve one wildcard port for a shared listener. Interfaces must be in
    /// increasing index order, which is also the socket table lock order.
    pub fn bind_wildcard(
        ifaces: &[Arc<dyn Iface<E>>],
        config: BindPortConfig,
    ) -> Result<Self, BindError> {
        assert!(
            ifaces
                .windows(2)
                .all(|pair| pair[0].index() < pair[1].index())
        );
        let mut ports =
            bind_wildcard(ifaces, config, |iface, config| iface.bind_tcp(config))?.into_iter();
        let mut primary = ports.next().unwrap();
        primary.1 = ports.map(|port| port.0).collect();
        Ok(primary)
    }

    /// Interfaces covered by this reservation, in lock order.
    pub fn ifaces(&self) -> impl Iterator<Item = &Arc<dyn Iface<E>>> {
        core::iter::once(self.iface()).chain(self.1.iter().map(BoundPort::iface))
    }

    /// Narrow an outbound wildcard bind to a reserved interface. On a route
    /// mismatch, return false without releasing any reservations.
    pub fn select_iface(&mut self, iface: &Arc<dyn Iface<E>>) -> bool {
        if !Arc::ptr_eq(self.iface(), iface) {
            let Some(selected) = self.1.iter_mut().find(|p| Arc::ptr_eq(p.iface(), iface)) else {
                return false;
            };
            core::mem::swap(&mut self.0, selected);
        }
        self.1.clear();
        true
    }

    /// Apply address reuse to all reservations held by a wildcard listener.
    pub fn set_can_reuse(&self, can_reuse: bool) {
        self.0.set_can_reuse(can_reuse);
        for port in &self.1 {
            port.set_can_reuse(can_reuse);
        }
    }

    /// Ensures that the bound address is a unicast address.
    ///
    /// The bound address will be converted to a unicast address belonging to the local interface if
    /// it is a broadcast or wildcard address.
    pub(crate) fn ensure_unicast(&mut self, interface: &PollableIface<E>) {
        let new_addr = if self.addr == IpAddress::Ipv4(core::net::Ipv4Addr::UNSPECIFIED) {
            let Some(cidr) = interface.ipv4_cidr() else {
                return;
            };
            IpAddress::Ipv4(cidr.address())
        } else {
            interface.map_broadcast_to_local(self.addr)
        };
        if new_addr == self.addr {
            return;
        }

        // Lock order: `interface` -> `used_ports`
        let iface_common = self.0.iface.common();
        let mut used_ports = iface_common.used_ports.lock();

        let can_reuse = self.can_reuse.load(Ordering::Relaxed);

        used_ports.acquire(new_addr, self.port, can_reuse, self.protocol);
        used_ports.release(self.addr, self.port, can_reuse, self.protocol);
        self.0.addr = new_addr;
    }
}

impl<E: Ext> Drop for BoundPort<E> {
    fn drop(&mut self) {
        self.iface.common().release_port(
            self.addr,
            self.port,
            *self.can_reuse.get_mut(),
            self.protocol,
        );
    }
}

/// A TCP port and any additional reservations for a wildcard listener.
pub struct BoundTcpPort<E: Ext>(BoundPort<E>, Vec<BoundPort<E>>);
/// A UDP port bound to an iface.
pub struct BoundUdpPort<E: Ext>(BoundPort<E>);

impl<E: Ext> Deref for BoundTcpPort<E> {
    type Target = BoundPort<E>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl<E: Ext> Deref for BoundUdpPort<E> {
    type Target = BoundPort<E>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct PortKey {
    port: u16,
    protocol: PortProtocol,
    addr: NormalizedAddress,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum PortProtocol {
    Tcp,
    Udp,
}

struct PortState {
    nsocket: usize,
    /// The number of sockets that have enabled address reuse on this port.
    nreuse: usize,
}

impl PortState {
    pub(self) fn new(can_reuse: bool) -> Self {
        let nreuse = if can_reuse { 1 } else { 0 };
        Self { nsocket: 1, nreuse }
    }

    pub(self) fn can_reuse(&self) -> bool {
        self.nsocket == self.nreuse
    }
}

struct PortTable {
    used_ports: BTreeMap<PortKey, PortState>,
    next_ephemeral_port: u16,
}

impl PortTable {
    fn overlaps_wildcard(&self, key: PortKey, reuse: bool) -> bool {
        if key.addr.0.to_ipv4_mapped().is_none() {
            return false;
        }
        let any = PortKey {
            addr: NormalizedAddress(core::net::Ipv4Addr::UNSPECIFIED.to_ipv6_mapped()),
            ..key
        };
        if key != any {
            return self
                .used_ports
                .get(&any)
                .is_some_and(|s| !reuse || !s.can_reuse());
        }
        let last = PortKey {
            addr: NormalizedAddress(core::net::Ipv4Addr::BROADCAST.to_ipv6_mapped()),
            ..key
        };
        self.used_ports
            .range(any..=last)
            .any(|(_, s)| !reuse || !s.can_reuse())
    }

    fn new() -> Self {
        Self {
            used_ports: BTreeMap::new(),
            next_ephemeral_port: IP_LOCAL_PORT_START,
        }
    }

    fn bind(
        &mut self,
        config: BindPortConfig,
        protocol: PortProtocol,
    ) -> Result<(u16, bool), BindError> {
        let config_can_reuse = config.can_reuse();
        let addr = NormalizedAddress::from(config.addr());

        let port = if let Some(port) = config.port() {
            port
        } else {
            match self.alloc_ephemeral_port(addr, protocol, config_can_reuse) {
                Some(port) => port,
                None => return Err(BindError::Exhausted),
            }
        };

        let key = PortKey {
            addr,
            port,
            protocol,
        };
        if !config.is_backlog() && self.overlaps_wildcard(key, config_can_reuse) {
            return Err(BindError::InUse);
        }
        let entry = self.used_ports.entry(key);
        match entry {
            Entry::Occupied(mut occupied) => {
                let port_state = occupied.get_mut();
                let can_reuse = config.is_backlog() || (port_state.can_reuse() & config_can_reuse);
                if can_reuse {
                    port_state.nsocket += 1;
                    if config_can_reuse {
                        port_state.nreuse += 1;
                    }
                } else {
                    return Err(BindError::InUse);
                }
            }
            Entry::Vacant(vacant) => {
                let port_state = PortState::new(config_can_reuse);
                vacant.insert(port_state);
            }
        };

        Ok((port, config_can_reuse))
    }

    /// Allocates an ephemeral port.
    ///
    /// We follow the port range that many Linux kernels use by default, which is 32768-60999.
    ///
    /// Each allocation starts scanning from the port immediately
    /// after the last successfully allocated ephemeral port.
    /// This ensures that a recently released port is not immediately
    /// reused by a new socket, which avoids potential port conflicts.
    ///
    /// See <https://en.wikipedia.org/wiki/Ephemeral_port>.
    fn alloc_ephemeral_port(
        &mut self,
        addr: NormalizedAddress,
        protocol: PortProtocol,
        _can_reuse: bool,
    ) -> Option<u16> {
        const fn next_ephemeral_port_after(port: u16) -> u16 {
            if port >= IP_LOCAL_PORT_END {
                IP_LOCAL_PORT_START
            } else {
                port + 1
            }
        }

        let mut key = PortKey {
            addr,
            port: 0,
            protocol,
        };
        let start_port = self.next_ephemeral_port;
        let mut port = start_port;
        loop {
            key.port = port;
            if !self.used_ports.contains_key(&key) && !self.overlaps_wildcard(key, false) {
                self.next_ephemeral_port = next_ephemeral_port_after(port);
                return Some(port);
            }

            port = next_ephemeral_port_after(port);
            if port == start_port {
                break;
            }
        }

        // FIXME: If `can_reuse` is `true`, we should also check all in-use ephemeral ports
        // to see if any can be reused instead of directly returning `None`.

        None
    }

    fn acquire(&mut self, addr: IpAddress, port: u16, can_reuse: bool, protocol: PortProtocol) {
        let key = PortKey {
            addr: NormalizedAddress::from(addr),
            port,
            protocol,
        };
        match self.used_ports.entry(key) {
            Entry::Occupied(mut occupied) => {
                let port_state = occupied.get_mut();
                port_state.nsocket += 1;
                if can_reuse {
                    port_state.nreuse += 1;
                }
            }
            Entry::Vacant(vacant) => {
                vacant.insert(PortState::new(can_reuse));
            }
        }
    }

    fn release(&mut self, addr: IpAddress, port: u16, can_reuse: bool, protocol: PortProtocol) {
        let key = PortKey {
            addr: NormalizedAddress::from(addr),
            port,
            protocol,
        };
        let Entry::Occupied(mut occupied) = self.used_ports.entry(key) else {
            return;
        };

        let port_state = occupied.get_mut();
        port_state.nsocket -= 1;
        if can_reuse {
            port_state.nreuse -= 1;
        }
        if port_state.nsocket == 0 {
            occupied.remove();
        }
    }

    fn set_can_reuse(&mut self, key: PortKey, can_reuse: bool) {
        let Some(port_state) = self.used_ports.get_mut(&key) else {
            return;
        };

        if can_reuse {
            port_state.nreuse += 1;
        } else {
            port_state.nreuse -= 1;
        }
    }
}

/// Interface type.
///
/// Reference: <https://elixir.bootlin.com/linux/v6.0.18/source/include/uapi/linux/if_arp.h#L30>
#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub enum InterfaceType {
    // Arp protocol hardware identifiers
    /// from KA9Q: NET/ROM pseudo
    NETROM = 0,
    /// Ethernet 10Mbps
    ETHER = 1,
    /// Experimental Ethernet
    EETHER = 2,

    // Dummy types for non ARP hardware
    /// IPIP tunnel
    TUNNEL = 768,
    /// IP6IP6 tunnel
    TUNNEL6 = 769,
    /// Frame Relay Access Device
    FRAD = 770,
    /// SKIP vif
    SKIP = 771,
    /// Loopback device
    LOOPBACK = 772,
    /// Localtalk device
    LOCALTALK = 773,
    // TODO: This enum is not exhaustive
}

bitflags! {
    /// Interface flags.
    ///
    /// Reference: <https://elixir.bootlin.com/linux/v6.0.18/source/include/uapi/linux/if.h#L82>
    pub struct InterfaceFlags: u32 {
        /// Interface is up
        const UP				= 1<<0;
        /// Broadcast address valid
        const BROADCAST			= 1<<1;
        /// Turn on debugging
        const DEBUG			    = 1<<2;
        /// Loopback net
        const LOOPBACK			= 1<<3;
        /// Interface is has p-p link
        const POINTOPOINT		= 1<<4;
        /// Avoid use of trailers
        const NOTRAILERS		= 1<<5;
        /// Interface RFC2863 OPER_UP
        const RUNNING			= 1<<6;
        /// No ARP protocol
        const NOARP			    = 1<<7;
        /// Receive all packets
        const PROMISC			= 1<<8;
        /// Receive all multicast packets
        const ALLMULTI			= 1<<9;
        /// Master of a load balancer
        const MASTER			= 1<<10;
        /// Slave of a load balancer
        const SLAVE			    = 1<<11;
        /// Supports multicast
        const MULTICAST			= 1<<12;
        /// Can set media type
        const PORTSEL			= 1<<13;
        /// Auto media select active
        const AUTOMEDIA			= 1<<14;
        /// Dialup device with changing addresses
        const DYNAMIC			= 1<<15;
        /// Driver signals L1 up
        const LOWER_UP			= 1<<16;
        /// Driver signals dormant
        const DORMANT			= 1<<17;
        /// Echo sent packets
        const ECHO			    = 1<<18;
    }
}
