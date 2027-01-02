//! UDP port publication: only an incoming host packet can create a return route.
use super::*;
use smoltcp::wire::{UdpPacket, UdpRepr};
use std::time::Instant as Clock;
use tokio::net::UdpSocket;

const MAX_PAYLOAD: usize = FRAME_MTU - 14 - 20 - 8;
const LIFETIME: StdDuration = StdDuration::from_secs(30);
const FIRST_PORT: u16 = 49152;

pub(super) struct Datagram {
    client: SocketAddr,
    bytes: Vec<u8>,
}

pub(super) async fn receive(
    index: usize,
    port: u16,
    socket: Arc<UdpSocket>,
) -> io::Result<(usize, u16, Arc<UdpSocket>, Datagram)> {
    let mut bytes = vec![0; MAX_PAYLOAD + 1];
    let (len, client) = socket.recv_from(&mut bytes).await?;
    bytes.truncate(len);
    Ok((index, port, socket, Datagram { client, bytes }))
}

struct Route {
    listener: usize,
    socket: Arc<UdpSocket>,
    client: SocketAddr,
    guest_port: u16,
    expires: Clock,
}

pub(super) struct Ingress {
    router: Ipv4Addr,
    guest: Ipv4Addr,
    limit: usize,
    next: u16,
    routes: HashMap<u16, Route>,
}

impl Ingress {
    pub(super) fn new(router: Ipv4Addr, guest: Ipv4Addr, limit: usize) -> Self {
        Self {
            router,
            guest,
            limit: limit.min(1024),
            next: FIRST_PORT,
            routes: HashMap::new(),
        }
    }

    fn route(
        &mut self,
        listener: usize,
        socket: &Arc<UdpSocket>,
        guest_port: u16,
        client: SocketAddr,
    ) -> Option<u16> {
        let now = Clock::now();
        self.routes.retain(|_, r| r.expires > now);
        if let Some((&port, route)) = self
            .routes
            .iter_mut()
            .find(|(_, r)| r.listener == listener && r.client == client)
        {
            route.expires = now + LIFETIME;
            return Some(port);
        }
        if self.routes.len() >= self.limit {
            return None;
        }
        // Never immediately reuse an expired client's port for a different peer.
        loop {
            let port = self.next;
            self.next = port.checked_add(1).unwrap_or(FIRST_PORT);
            if let std::collections::hash_map::Entry::Vacant(slot) = self.routes.entry(port) {
                slot.insert(Route {
                    listener,
                    socket: socket.clone(),
                    client,
                    guest_port,
                    expires: now + LIFETIME,
                });
                return Some(port);
            }
        }
    }

    pub(super) fn forward(
        &mut self,
        listener: usize,
        port: u16,
        socket: &Arc<UdpSocket>,
        datagram: Datagram,
    ) -> Option<Vec<u8>> {
        let Datagram { client, bytes } = datagram;
        if bytes.len() > MAX_PAYLOAD
            || client.port() == 0
            || client.ip().is_unspecified()
            || client.ip().is_multicast()
        {
            return None;
        }
        let source = self.route(listener, socket, port, client)?;
        let checks = ChecksumCapabilities::default();
        let udp = UdpRepr {
            src_port: source,
            dst_port: port,
        };
        let ip = Ipv4Repr {
            src_addr: self.router,
            dst_addr: self.guest,
            next_header: IpProtocol::Udp,
            payload_len: udp.header_len() + bytes.len(),
            hop_limit: 64,
        };
        let mut frame = vec![0; 14 + ip.buffer_len() + ip.payload_len];
        let mut ethernet = EthernetFrame::new_unchecked(frame.as_mut_slice());
        ethernet.set_src_addr(ROUTER_MAC);
        ethernet.set_dst_addr(EthernetAddress(VmNetworkConfig::guest_mac(self.guest)));
        ethernet.set_ethertype(EthernetProtocol::Ipv4);
        let mut packet = Ipv4Packet::new_unchecked(ethernet.payload_mut());
        ip.emit(&mut packet, &checks);
        udp.emit(
            &mut UdpPacket::new_unchecked(packet.payload_mut()),
            &self.router.into(),
            &self.guest.into(),
            bytes.len(),
            |out| out.copy_from_slice(&bytes),
            &checks,
        );
        Some(frame)
    }

    pub(super) fn reply(&self, frame: &[u8]) -> bool {
        if self.routes.is_empty() || frame.len() > FRAME_MTU {
            return false;
        }
        let Ok(ethernet) = EthernetFrame::new_checked(frame) else {
            return false;
        };
        if ethernet.ethertype() != EthernetProtocol::Ipv4
            || ethernet.dst_addr() != ROUTER_MAC
            || ethernet.src_addr() != EthernetAddress(VmNetworkConfig::guest_mac(self.guest))
        {
            return false;
        }
        let Ok(ip) = Ipv4Packet::new_checked(ethernet.payload()) else {
            return false;
        };
        if ip.next_header() != IpProtocol::Udp
            || ip.src_addr() != self.guest
            || ip.dst_addr() != self.router
            || ip.more_frags()
            || ip.frag_offset() != 0
            || ip.version() != 4
            || !ip.verify_checksum()
        {
            return false;
        }
        let Ok(udp) = UdpPacket::new_checked(ip.payload()) else {
            return false;
        };
        let Some(route) = self.routes.get(&udp.dst_port()) else {
            return false;
        };
        if route.expires <= Clock::now()
            || route.guest_port != udp.src_port()
            || usize::from(udp.len()) != ip.payload().len()
            || UdpRepr::parse(
                &udp,
                &self.guest.into(),
                &self.router.into(),
                &ChecksumCapabilities::default(),
            )
            .is_err()
        {
            return false;
        }
        // The return address is exclusively host-derived. A congested socket
        // drops the datagram rather than blocking the VM network worker.
        let _ = route.socket.try_send_to(udp.payload(), route.client);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn client_budget_is_bounded_and_replies_do_not_renew_expired_grants() {
        let mut ingress = Ingress::new(ROUTER_IPV4, GUEST_IPV4, 1);
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let client = socket.local_addr().unwrap();
        let first = ingress.route(0, &socket, 8080, client).unwrap();
        assert_eq!(ingress.route(0, &socket, 8080, client), Some(first));
        assert_eq!(ingress.route(1, &socket, 8080, client), None);
        ingress.routes.get_mut(&first).unwrap().expires = Clock::now();
        let next = ingress.route(1, &socket, 8080, client).unwrap();
        assert_ne!(first, next);
        assert!(!ingress.routes.contains_key(&first));
    }
}
