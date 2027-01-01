//! Published TCP endpoints come from the running container, not the requested host port.
use super::*;
use std::num::NonZeroU16;

/// List published TCP ports or show the host address for a guest port.
#[derive(Debug, Args)]
pub(crate) struct PortArgs {
    container: String,
    #[arg(value_parser = guest_port, value_name = "PRIVATE_PORT[/tcp]")]
    port: Option<NonZeroU16>,
}

pub(super) fn guest_port(text: &str) -> Result<NonZeroU16, String> {
    let number = text.strip_suffix("/tcp").unwrap_or(text);
    if number.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(port) = number.parse()
    {
        return Ok(port);
    }
    Err("expected a TCP guest port 1–65535, for example 8080 or 8080/tcp".into())
}

pub(super) fn run(args: PortArgs) -> anyhow::Result<i32> {
    let container = Store::discover()?.resolve_container(&args.container)?;
    let ports = match &container {
        docker::Container::Image(instance) => published(instance),
        docker::Container::Staged(_) => &[],
    };
    write_ports(io::stdout().lock(), ports, args.port)?;
    Ok(0)
}

pub(super) fn published(instance: &docker::Instance) -> &[docker::Port] {
    if instance.state == "running" {
        &instance.config.ports
    } else {
        &[]
    }
}

pub(super) fn display(ports: &[docker::Port]) -> String {
    ports
        .iter()
        .map(|p| format!("{}:{}->{}/tcp", p.address, p.host, p.guest))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn write_ports(
    mut out: impl Write,
    ports: &[docker::Port],
    guest: Option<NonZeroU16>,
) -> anyhow::Result<()> {
    let mut found = false;
    for port in ports {
        if let Some(guest) = guest {
            if port.guest != guest.get() {
                continue;
            }
        } else {
            write!(out, "{}/tcp -> ", port.guest)?;
        }
        writeln!(out, "{}:{}", port.address, port.host)?;
        found = true;
    }
    if let Some(guest) = guest {
        ensure!(found, "no active port mapping for {guest}/tcp");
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
    fn no_mappings_is_empty_unless_a_specific_port_was_requested() {
        let mut out = Vec::new();
        write_ports(&mut out, &[], None).unwrap();
        assert!(write_ports(&mut out, &[], Some(guest_port("80").unwrap())).is_err());
        assert!(out.is_empty());
    }
}
