//! Published endpoints come from the running container, not the requested host port.
use super::*;
use std::num::NonZeroU16;

/// List published ports or show the host address for a guest port.
#[derive(Debug, Args)]
pub(crate) struct PortArgs {
    container: String,
    #[arg(value_parser = guest_port, value_name = "PRIVATE_PORT[/tcp|/udp]")]
    port: Option<GuestPort>,
}

pub(super) type GuestPort = (NonZeroU16, docker::PortProtocol);

pub(super) fn guest_port(text: &str) -> Result<GuestPort, String> {
    let (number, protocol) = match text.split_once('/') {
        None => (text, docker::PortProtocol::Tcp),
        Some((port, "tcp")) => (port, docker::PortProtocol::Tcp),
        Some((port, "udp")) => (port, docker::PortProtocol::Udp),
        _ => return Err("expected /tcp or /udp".into()),
    };
    if number.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(port) = number.parse()
    {
        return Ok((port, protocol));
    }
    Err("expected a guest port 1–65535, for example 8080 or 53/udp".into())
}

pub(super) fn run(args: PortArgs) -> anyhow::Result<i32> {
    let container = Store::discover()?.resolve_container(&args.container)?;
    let ports = match &container {
        docker::Container::Image(instance) => instance.published_ports(),
        docker::Container::Staged(_) => &[],
    };
    write_ports(io::stdout().lock(), ports, args.port)?;
    Ok(0)
}

pub(super) fn display(ports: &[docker::Port]) -> String {
    ports
        .iter()
        .map(|p| format!("{}:{}->{}/{}", p.address, p.host, p.guest, p.protocol))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn write_ports(
    mut out: impl Write,
    ports: &[docker::Port],
    guest: Option<GuestPort>,
) -> anyhow::Result<()> {
    let mut found = false;
    for port in ports {
        if let Some((guest, protocol)) = guest {
            if port.guest != guest.get() || port.protocol != protocol {
                continue;
            }
        } else {
            write!(out, "{}/{} -> ", port.guest, port.protocol)?;
        }
        writeln!(out, "{}:{}", port.address, port.host)?;
        found = true;
    }
    if let Some((guest, protocol)) = guest {
        ensure!(found, "no active port mapping for {guest}/{protocol}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::all(
        None,
        "80/tcp -> 127.0.0.1:3001\n443/tcp -> 0.0.0.0:3002\n80/tcp -> 127.0.0.1:3003\n"
    )]
    #[case::multiple(Some("80"), "127.0.0.1:3001\n127.0.0.1:3003\n")]
    #[case::tcp(Some("443/tcp"), "0.0.0.0:3002\n")]
    fn renders_published_endpoints(#[case] query: Option<&str>, #[case] expected: &str) {
        let ports = ["127.0.0.1:3001:80", "3002:443", "127.0.0.1:3003:80"]
            .map(|text| docker::parse_port_mapping(text).unwrap());
        let mut out = Vec::new();
        write_ports(&mut out, &ports, query.map(|s| guest_port(s).unwrap())).unwrap();
        assert_eq!(out, expected.as_bytes());
    }

    #[test]
    fn protocol_qualifies_a_port_even_when_tcp_and_udp_share_the_number() {
        let tcp = docker::parse_port_mapping("127.0.0.1:9080:80").unwrap();
        let udp = docker::Port {
            protocol: docker::PortProtocol::Udp,
            host: 9081,
            ..tcp.clone()
        };
        let ports = [tcp, udp];
        let mut out = Vec::new();
        write_ports(&mut out, &ports, Some(guest_port("80/udp").unwrap())).unwrap();
        assert_eq!(out, b"127.0.0.1:9081\n");
        assert_eq!(
            display(&ports),
            "127.0.0.1:9080->80/tcp, 127.0.0.1:9081->80/udp"
        );
        assert!(guest_port("80/sctp").is_err());
    }

    #[test]
    fn no_mappings_is_empty_unless_a_specific_port_was_requested() {
        let mut out = Vec::new();
        write_ports(&mut out, &[], None).unwrap();
        assert!(write_ports(&mut out, &[], Some(guest_port("80").unwrap())).is_err());
        assert!(out.is_empty());
    }
}
