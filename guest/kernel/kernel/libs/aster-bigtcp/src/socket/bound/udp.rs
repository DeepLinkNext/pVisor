// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicBool, Ordering};

use aster_softirq::BottomHalfDisabled;
use ostd::sync::SpinLock;
use smoltcp::{
    iface::Context,
    socket::{PollAt, udp::UdpMetadata},
    wire::{IpAddress, IpEndpoint, IpListenEndpoint, IpRepr, UdpRepr},
};

use super::{
    ReceiveBehavior,
    common::{Inner, Socket, SocketBg},
};
use crate::{
    errors::udp::{BindError, SendError},
    ext::Ext,
    iface::{BoundUdpPort, PacketSlice},
    socket::{RawUdpSocket, event::SocketEvents, unbound::new_udp_socket},
};

pub type UdpSocket<E> = Socket<UdpSocketInner, E>;

/// States needed by [`UdpSocketBg`].
pub struct UdpSocketInner {
    socket: SpinLock<Box<RawUdpSocket>, BottomHalfDisabled>,
    need_dispatch: AtomicBool,
    peer: SpinLock<Option<IpEndpoint>, BottomHalfDisabled>,
    port_unreachable: AtomicBool,
}

impl<E: Ext> Inner<E> for UdpSocketInner {
    type BoundPort = BoundUdpPort<E>;
    type Observer = E::UdpEventObserver;

    fn on_drop(this: &Arc<SocketBg<Self, E>>) {
        this.inner.socket.lock().close();

        // A UDP socket can be removed immediately.
        this.bound.iface().common().remove_udp_socket(this);
    }
}

pub(crate) type UdpSocketBg<E> = SocketBg<UdpSocketInner, E>;

impl<E: Ext> UdpSocketBg<E> {
    pub(crate) fn local_port_unreachable(&self, ip: &IpRepr, udp: &UdpRepr) {
        let destination = IpEndpoint::new(ip.dst_addr(), udp.dst_port);
        if *self.inner.peer.lock() == Some(destination) {
            self.inner.port_unreachable.store(true, Ordering::Release);
            self.notify_events(SocketEvents::PORT_UNREACHABLE);
        }
    }

    /// Tries to process an incoming packet and returns whether the packet is processed.
    pub(crate) fn process(
        &self,
        cx: &mut Context,
        ip_repr: &IpRepr,
        udp_repr: &UdpRepr,
        udp_payload: PacketSlice<'_>,
    ) -> bool {
        if !self.accepts(ip_repr, udp_repr) {
            return false;
        }

        let mut socket = self.inner.socket.lock();

        socket.process(
            cx,
            smoltcp::phy::PacketMeta::default(),
            ip_repr,
            udp_repr,
            udp_payload,
        );

        self.notify_events(SocketEvents::CAN_RECV);

        true
    }

    pub(crate) fn is_ipv4_wildcard(&self) -> bool {
        *self.bound.addr() == IpAddress::Ipv4(core::net::Ipv4Addr::UNSPECIFIED)
    }

    fn accepts(&self, ip_repr: &IpRepr, udp_repr: &UdpRepr) -> bool {
        // This must be stricter than `RawUdpSocket::accepts` so that `RawUdpSocket::process` is
        // guaranteed to work correctly if this method returns true.
        //
        // `RawUdpSocket::accepts` accepts all incoming broadcast and multicast packets, which is not
        // what we want.
        udp_repr.dst_port == self.bound.port()
            && (ip_repr.dst_addr() == *self.bound.addr()
                || (self.is_ipv4_wildcard() && matches!(ip_repr.dst_addr(), IpAddress::Ipv4(_))))
    }

    /// Tries to generate an outgoing packet and dispatches the generated packet.
    pub(crate) fn dispatch<D>(&self, cx: &mut Context, dispatch: D)
    where
        D: FnOnce(&mut Context, &IpRepr, &UdpRepr, &[u8]),
    {
        let mut socket = self.inner.socket.lock();

        socket
            .dispatch(cx, |cx, _meta, (ip_repr, udp_repr, udp_payload)| {
                dispatch(cx, &ip_repr, &udp_repr, udp_payload);
                Ok::<(), ()>(())
            })
            .unwrap();

        // For UDP, dequeuing a packet means that we can queue more packets.
        self.notify_events(SocketEvents::CAN_SEND);

        self.inner
            .need_dispatch
            .store(matches!(socket.poll_at(cx), PollAt::Now), Ordering::Relaxed);
    }

    /// Returns whether the socket _may_ generate an outgoing packet.
    ///
    /// The check is intended to be lock-free and fast, but may have false positives.
    pub(crate) fn need_dispatch(&self) -> bool {
        self.inner.need_dispatch.load(Ordering::Relaxed)
    }
}

impl<E: Ext> UdpSocket<E> {
    /// Binds to a specified endpoint.
    ///
    /// Returns the reserved port on failure, without registering the socket.
    /// Polling the iface is _not_ required after this method succeeds.
    pub fn new_bind(
        bound: BoundUdpPort<E>,
        observer: E::UdpEventObserver,
    ) -> Result<Self, (BoundUdpPort<E>, BindError)> {
        let local_endpoint = {
            let mut endpoint = bound.endpoint();

            // This is the address used to send packets. Source addresses can never be the broadcast
            // address, even if it is the address that the socket binds to.
            let interface = bound.iface().common().interface();
            endpoint.addr = interface.map_broadcast_to_local(endpoint.addr);

            endpoint
        };

        let socket = {
            let Some(mut socket) = new_udp_socket() else {
                return Err((bound, BindError::NoBuffers));
            };

            let listen = IpListenEndpoint {
                addr: (!local_endpoint.addr.is_unspecified()).then_some(local_endpoint.addr),
                port: local_endpoint.port,
            };
            if socket.bind(listen).is_err() {
                return Err((bound, BindError::InvalidEndpoint));
            }

            socket
        };

        let inner = UdpSocketInner {
            socket: SpinLock::new(socket),
            need_dispatch: AtomicBool::new(false),
            peer: SpinLock::new(None),
            port_unreachable: AtomicBool::new(false),
        };

        let socket = Self::new(bound, inner);
        socket.init_observer(observer);
        socket
            .iface()
            .common()
            .register_udp_socket(socket.inner().clone());

        Ok(socket)
    }

    /// Sets the peer whose local delivery failures belong to this connected socket.
    pub fn set_peer(&self, peer: IpEndpoint) {
        *self.0.inner.peer.lock() = Some(peer);
    }

    /// Checks the pending error without consuming it for poll.
    pub fn has_port_unreachable(&self) -> bool {
        self.0.inner.port_unreachable.load(Ordering::Acquire)
    }

    /// Consumes a pending port error once, shared by send, receive and SO_ERROR.
    pub fn take_port_unreachable(&self) -> bool {
        self.0.inner.port_unreachable.swap(false, Ordering::AcqRel)
    }

    /// Sends some data.
    ///
    /// Polling the iface is _always_ required after this method succeeds.
    pub fn send<F, R>(
        &self,
        size: usize,
        meta: impl Into<UdpMetadata>,
        f: F,
    ) -> Result<R, SendError>
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut socket = self.0.inner.socket.lock();

        if size > socket.payload_send_capacity() {
            return Err(SendError::TooLarge);
        }

        let buffer = socket.send(size, meta)?;
        let result = f(buffer);

        // A zero-length datagram queues a packet even when send_queue() is zero.
        self.0.inner.need_dispatch.store(true, Ordering::Relaxed);

        Ok(result)
    }

    /// Receives some data.
    ///
    /// Polling the iface is _not_ required after this method succeeds.
    pub fn recv<CopyFn, R>(
        &self,
        behavior: ReceiveBehavior,
        copy_fn: CopyFn,
    ) -> Result<R, smoltcp::socket::udp::RecvError>
    where
        CopyFn: FnOnce(&[u8], UdpMetadata) -> R,
    {
        let mut socket = self.0.inner.socket.lock();

        let (data, meta) = match behavior {
            ReceiveBehavior::Recv => socket.recv()?,
            ReceiveBehavior::Peek => {
                let (data, meta) = socket.peek()?;
                (data, *meta)
            }
        };
        let result = copy_fn(data, meta);

        Ok(result)
    }

    /// Calls `f` with an immutable reference to the associated [`RawUdpSocket`].
    //
    // NOTE: If a mutable reference is required, add a method above that correctly updates the next
    // polling time.
    pub fn raw_with<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&RawUdpSocket) -> R,
    {
        let socket = self.0.inner.socket.lock();
        f(&socket)
    }
}
