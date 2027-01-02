//! Persistent Docker-style network definitions and container address allocation.
//! The store catalog lock serializes definitions and reservations, never packets.
#![deny(missing_docs)]

use super::*;
use std::net::Ipv4Addr;

/// A persistent, store-scoped logical bridge or the built-in offline network.
/// The bridge driver uses direct Unix sockets, not a host Linux bridge.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// Full 64-hex network identity, retained across CLI and owner restarts.
    pub id: String,
    /// Unique Docker-style name, 1–128 ASCII alphanumeric/underscore/dot/hyphen.
    pub name: String,
    /// IPv4 /24 CIDR for bridges; None for the offline network.
    pub subnet: Option<String>,
    /// A usable host in subnet, excluded from address allocation; None offline.
    pub gateway: Option<Ipv4Addr>,
    /// Built-in bridge and none cannot be removed.
    pub builtin: bool,
    /// Creation time in Unix milliseconds; not a monotonic clock.
    pub created_ms: u64,
    /// Owning Compose project; ordinary and built-in networks have no owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_project: Option<String>,
}

/// Request to create one private IPv4 /24 network.
#[derive(Clone, Debug)]
pub struct NetworkCreate {
    /// Unique Docker-style name. bridge, host, none, 64-hex IDs and existing
    /// network ID prefixes are reserved.
    pub name: String,
    /// Optional RFC1918 or 192.0.2.0/24 subnet. Omission chooses a free /24
    /// from 172.18.0.0–172.31.255.0, avoiding existing networks in this store.
    pub subnet: Option<String>,
    /// Optional usable host in subnet; omission uses its first host.
    pub gateway: Option<Ipv4Addr>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    networks: Vec<Network>,
}

pub(super) fn subnet(value: &str) -> anyhow::Result<Ipv4Addr> {
    let (address, prefix) = value
        .split_once('/')
        .context("network subnet must be IPv4 CIDR")?;
    let address: Ipv4Addr = address
        .parse()
        .context("network subnet must be IPv4 CIDR")?;
    let [a, b, c, d] = address.octets();
    ensure!(
        prefix == "24" && d == 0,
        "only canonical IPv4 /24 subnets are supported"
    );
    ensure!(
        a == 10
            || (a == 172 && (16..=31).contains(&b))
            || (a == 192 && b == 168)
            || [a, b, c] == [192, 0, 2],
        "network subnet must be RFC1918 or 192.0.2.0/24"
    );
    Ok(address)
}

fn usable(address: Ipv4Addr, network: &Network) -> bool {
    let Some(cidr) = &network.subnet else {
        return false;
    };
    let Ok(base) = subnet(cidr) else {
        return false;
    };
    let bytes = address.octets();
    bytes[..3] == base.octets()[..3]
        && (1..=254).contains(&bytes[3])
        && Some(address) != network.gateway
}

pub(super) fn key(network: &Network) -> &str {
    &network.id[..24]
}

fn full_id(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl Store {
    fn network_catalog(&self) -> anyhow::Result<Vec<Network>> {
        let path = self.root.join("networks.json");
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 == 0
                && metadata.nlink() == 1
                && metadata.len() <= 1024 * 1024,
            "unsafe network catalog"
        );
        let catalog: Catalog = serde_json::from_reader(file.take(1024 * 1024 + 1))?;
        ensure!(catalog.version == 1, "unknown network catalog version");
        let mut names = std::collections::BTreeSet::new();
        let mut ids = std::collections::BTreeSet::new();
        let mut subnets = std::collections::BTreeSet::new();
        for network in &catalog.networks {
            ensure!(
                valid_name(&network.name)
                    && full_id(&network.id)
                    && names.insert(&network.name)
                    && ids.insert(&network.id),
                "invalid network identity"
            );
            if let Some(cidr) = &network.subnet {
                let base = subnet(cidr)?;
                let Some(gateway) = network.gateway else {
                    bail!("network missing gateway");
                };
                ensure!(
                    gateway.octets()[..3] == base.octets()[..3]
                        && (1..=254).contains(&gateway.octets()[3])
                        && subnets.insert(cidr),
                    "invalid network IPAM"
                );
            } else {
                ensure!(
                    network.name == "none" && network.builtin && network.gateway.is_none(),
                    "invalid offline network"
                );
            }
        }
        ensure!(
            catalog
                .networks
                .iter()
                .any(|n| n.name == "bridge" && n.builtin && n.subnet.is_some())
                && catalog
                    .networks
                    .iter()
                    .any(|n| n.name == "none" && n.builtin),
            "missing built-in networks"
        );
        Ok(catalog.networks)
    }

    fn save_networks(&self, networks: Vec<Network>) -> anyhow::Result<()> {
        crate::util::write_private_json(
            &self.root.join("networks.json"),
            &Catalog {
                version: 1,
                networks,
            },
        )
    }

    pub(super) fn initialize_networks(&self) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        match fs::symlink_metadata(self.root.join("networks.json")) {
            Ok(_) => {
                self.network_catalog()?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.save_networks(vec![
                    Network {
                        id: format!("{}{}", uuid(), uuid()),
                        name: "bridge".into(),
                        subnet: Some("172.17.0.0/24".into()),
                        gateway: Some(Ipv4Addr::new(172, 17, 0, 1)),
                        builtin: true,
                        created_ms: crate::unix_now_ms(),
                        compose_project: None,
                    },
                    Network {
                        id: format!("{}{}", uuid(), uuid()),
                        name: "none".into(),
                        subnet: None,
                        gateway: None,
                        builtin: true,
                        created_ms: crate::unix_now_ms(),
                        compose_project: None,
                    },
                ])?;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    fn resolve_network(&self, selector: &str) -> anyhow::Result<Network> {
        let networks = self.network_catalog()?;
        // Never fall back to a legacy name on a retry after the original ID was removed.
        if full_id(selector) {
            return networks
                .into_iter()
                .find(|n| n.id == selector)
                .context("network not found");
        }
        let mut matches = networks
            .into_iter()
            .filter(|n| n.name == selector || (!selector.is_empty() && n.id.starts_with(selector)));
        let network = matches.next().context("network not found")?;
        ensure!(
            matches.next().is_none(),
            "ambiguous network selector; use a full network ID"
        );
        Ok(network)
    }

    /// List persistent networks, including built-in bridge and none. Read-only
    /// callers serialize with catalog mutation; no packet endpoints are created.
    pub fn networks(&self) -> anyhow::Result<Vec<Network>> {
        let _guard = self.lock()?;
        self.network_catalog()
    }

    /// A 64-hex selector is an ID only. Other selectors must uniquely match
    /// a name or nonempty ID prefix.
    /// Unknown or ambiguous selectors fail without changing network state.
    pub fn inspect_network(&self, selector: &str) -> anyhow::Result<Network> {
        let _guard = self.lock()?;
        self.resolve_network(selector)
    }

    /// Create one network atomically. Duplicate names, overlapping subnets,
    /// reserved names, names shadowing ID prefixes and unsupported IPAM fail
    /// without publishing a definition.
    /// Socket transport starts only when an attached container starts.
    pub fn create_network(&self, request: NetworkCreate) -> anyhow::Result<Network> {
        self.create_project_network(request, None)
    }

    pub(super) fn create_project_network(
        &self,
        request: NetworkCreate,
        project: Option<&str>,
    ) -> anyhow::Result<Network> {
        ensure!(
            valid_name(&request.name)
                && !["bridge", "none", "host"].contains(&request.name.as_str()),
            "invalid or reserved network name"
        );
        let _guard = self.lock()?;
        let mut networks = self.network_catalog()?;
        ensure!(networks.len() < 1024, "network catalog capacity exhausted");
        ensure!(
            !networks.iter().any(|n| n.name == request.name),
            "network name already exists"
        );
        ensure!(
            !full_id(&request.name) && !networks.iter().any(|n| n.id.starts_with(&request.name)),
            "network name conflicts with a network ID; choose a non-ID name"
        );
        let cidr = if let Some(cidr) = request.subnet {
            subnet(&cidr)?;
            cidr
        } else {
            (18..=31)
                .flat_map(|b| (0..=255).map(move |c| format!("172.{b}.{c}.0/24")))
                .find(|cidr| !networks.iter().any(|n| n.subnet.as_ref() == Some(cidr)))
                .context("no free IPv4 subnet")?
        };
        ensure!(
            !networks.iter().any(|n| n.subnet.as_ref() == Some(&cidr)),
            "network subnet overlaps an existing network"
        );
        let base = subnet(&cidr)?;
        let gateway = request
            .gateway
            .unwrap_or_else(|| Ipv4Addr::from(u32::from(base) + 1));
        ensure!(
            gateway.octets()[..3] == base.octets()[..3] && (1..=254).contains(&gateway.octets()[3]),
            "gateway must be a usable host in subnet"
        );
        let network = Network {
            id: format!("{}{}", uuid(), uuid()),
            name: request.name,
            subnet: Some(cidr),
            gateway: Some(gateway),
            builtin: false,
            created_ms: crate::unix_now_ms(),
            compose_project: project.map(str::to_owned),
        };
        networks.push(network.clone());
        self.save_networks(networks)?;
        Ok(network)
    }

    /// List containers configured for this network, including inactive references.
    /// Returns existing Instance contracts; observations are not VM liveness proof.
    pub fn network_instances(&self, selector: &str) -> anyhow::Result<Vec<Instance>> {
        let _guard = self.lock()?;
        let network = self.resolve_network(selector)?;
        Ok(self
            .all()?
            .into_iter()
            .filter(|instance| attached(instance, &network))
            .collect())
    }

    /// Remove an unused user-defined network. Built-ins, live endpoints and
    /// project networks with retained members are protected. Force
    /// ignores a missing selector only; it never disconnects or kills containers.
    /// Catalog serialization fences concurrent create/attach/remove operations.
    pub fn remove_network(&self, selector: &str, force: bool) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let networks = self.network_catalog()?;
        let network = match self.resolve_network(selector) {
            Ok(n) => n,
            Err(e) if force && e.to_string() == "network not found" => return Ok(()),
            Err(e) => return Err(e),
        };
        self.remove_networks_locked(networks, |n| n.id == network.id)
    }

    pub(super) fn remove_project_network(&self, project: &str) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        self.remove_networks_locked(self.network_catalog()?, |n| {
            n.compose_project.as_deref() == Some(project)
        })
    }

    fn remove_networks_locked(
        &self,
        mut networks: Vec<Network>,
        selected: impl Fn(&Network) -> bool,
    ) -> anyhow::Result<()> {
        if !networks.iter().any(&selected) {
            return Ok(());
        }
        let instances = self.all()?;
        for network in networks.iter().filter(|n| selected(n)) {
            ensure!(!network.builtin, "built-in networks cannot be removed");
            for instance in &instances {
                if attached(instance, network)
                    && (network.compose_project.is_some() || self.holds_address(instance)?)
                {
                    bail!(
                        "network has attached containers: {} ({}); list them with pvisor ps -a --filter network={}",
                        instance.name,
                        instance.state,
                        network.id
                    );
                }
            }
        }
        networks.retain(|n| !selected(n));
        self.save_networks(networks)
    }

    // One owner holds the lease across the terminal -> backoff -> retry gap.
    // Observation already projects abandoned running owners as exited.
    fn holds_address(&self, instance: &Instance) -> anyhow::Result<bool> {
        Ok(match instance.state.as_str() {
            "created" => instance.compose.is_some(),
            "exited" => self.active(instance)?,
            _ => true,
        })
    }

    // Called under the catalog lock. Prefer distinct provisional addresses
    // for concurrent creates, but only an admitted execution owns one.
    fn select_address(
        &self,
        network: &Network,
        requested: Option<Ipv4Addr>,
        existing: &[Instance],
    ) -> anyhow::Result<Ipv4Addr> {
        let mut taken = std::collections::BTreeSet::new();
        let mut provisional = std::collections::BTreeSet::new();
        for instance in existing {
            let Some(peer) = instance
                .config
                .peers
                .as_ref()
                .filter(|p| p.network == key(network))
            else {
                continue;
            };
            if self.holds_address(instance)? {
                taken.insert(peer.address);
            } else if instance.state == "created"
                || (instance.compose.is_some() && instance.config.ipv4_address.is_some())
            {
                // Prefer leaving stopped Compose members' static IPs free for
                // dependency-ordered starts, without retaining a lease.
                provisional.insert(peer.address);
            }
        }
        if let Some(address) = requested {
            ensure!(
                usable(address, network),
                "--ip must be a usable non-gateway address in network subnet"
            );
            ensure!(
                !taken.contains(&address),
                "IPv4 address already allocated: {address} on network {}",
                network.name
            );
            return Ok(address);
        }
        let base = subnet(network.subnet.as_deref().context("missing subnet")?)?;
        let mut available = (1..=254)
            .map(|last| Ipv4Addr::from(u32::from(base) + last))
            .filter(|ip| usable(*ip, network) && !taken.contains(ip));
        available
            .clone()
            .find(|ip| !provisional.contains(ip))
            .or_else(|| available.next())
            .context("network has no free IPv4 addresses")
    }

    pub(super) fn assign_network(
        &self,
        config: &mut Create,
        name: &str,
        service: Option<&str>,
    ) -> anyhow::Result<()> {
        self.assign_network_excluding(config, name, service, &[], None)
    }

    pub(super) fn assign_network_excluding(
        &self,
        config: &mut Create,
        name: &str,
        service: Option<&str>,
        excluded: &[&str],
        reservation: Option<Ipv4Addr>,
    ) -> anyhow::Result<()> {
        let Some(selector) = config.network_name.as_deref() else {
            return Ok(());
        };
        let network = self.resolve_network(selector)?;
        config.network_name = Some(network.name.clone());
        if network.name == "none" {
            ensure!(
                !config.network && config.ipv4_address.is_none() && config.peers.is_none(),
                "--network none conflicts with --ip or peer membership"
            );
            return Ok(());
        }
        ensure!(
            config.network && config.peers.is_none(),
            "conflicting network settings"
        );
        ensure!(
            !network.builtin || config.ipv4_address.is_none(),
            "--ip requires a user-defined network"
        );
        let existing: Vec<_> = self
            .all()?
            .into_iter()
            .filter(|instance| !excluded.contains(&instance.id.as_str()))
            .collect();
        let mut aliases = vec![name.to_owned()];
        if let Some(service) = service
            && !service.eq_ignore_ascii_case(name)
        {
            aliases.push(service.to_owned());
        }
        ensure!(
            network.builtin
                || !existing
                    .iter()
                    .filter_map(|instance| instance.config.peers.as_ref())
                    .any(|peer| peer.network == key(&network)
                        && peer.aliases.iter().any(|alias| aliases
                            .iter()
                            .any(|new| alias.eq_ignore_ascii_case(new)))),
            "container DNS name already allocated on network"
        );
        // A pending replacement's reservation applies only to this assignment.
        let address =
            self.select_address(&network, config.ipv4_address.or(reservation), &existing)?;
        let peers = crate::PeerNetworkSettings {
            network: key(&network).into(),
            address,
            gateway: network.gateway.context("missing gateway")?,
            aliases: if network.builtin { vec![] } else { aliases },
        };
        peers.validate()?;
        config.peers = Some(peers);
        Ok(())
    }

    // The caller publishes the selected address and Starting state together
    // before releasing the catalog lock. No separate release record can go stale.
    pub(super) fn acquire_network(
        &self,
        id: &str,
        profile: &mut ContainerProfile,
    ) -> anyhow::Result<()> {
        let config = &mut profile.config;
        let Some(name) = &config.network_name else {
            return Ok(());
        };
        if !config.network {
            ensure!(
                name == "none" && config.peers.is_none(),
                "invalid offline network attachment"
            );
            return Ok(());
        }
        let peers = config
            .peers
            .as_mut()
            .context("missing resolved network attachment")?;
        let network = self
            .network_catalog()?
            .into_iter()
            .find(|n| {
                n.name == *name
                    && peers.network == key(n)
                    && profile.network_id.as_ref().is_none_or(|id| n.id == *id)
            })
            .with_context(|| {
                let expected = profile.network_id.as_deref().unwrap_or(&peers.network);
                format!("network not found: {name} ({expected}); recreate the container to select another network")
            })?;
        ensure!(
            usable(peers.address, &network) && Some(peers.gateway) == network.gateway,
            "container network attachment no longer matches its network"
        );
        let mut existing = self.all()?;
        existing.retain(|i| i.id != id);
        peers.address = self.select_address(&network, config.ipv4_address, &existing)?;
        profile.network_id = Some(network.id);
        Ok(())
    }
}

fn attached(instance: &Instance, network: &Network) -> bool {
    instance
        .config
        .peers
        .as_ref()
        .is_some_and(|p| p.network == key(network))
        || (network.name == "none" && instance.config.network_name.as_deref() == Some("none"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("store")).unwrap();
        (directory, store)
    }
    fn create(name: &str, cidr: Option<&str>) -> NetworkCreate {
        NetworkCreate {
            name: name.into(),
            subnet: cidr.map(str::to_owned),
            gateway: None,
        }
    }

    #[rstest::rstest]
    #[case::custom_prefix(8)]
    #[case::short(12)]
    #[case::long_prefix(24)]
    #[case::full(64)]
    fn network_id_cannot_be_shadowed_by_a_name(#[case] length: usize) {
        let (_directory, store) = store();
        let original = store.create_network(create("original", None)).unwrap();
        let selector = &original.id[..length];
        assert!(store.create_network(create(selector, None)).is_err());
        assert_eq!(store.inspect_network(selector).unwrap().id, original.id);

        // Reproduce a catalog written before conflicting names were rejected.
        let other = store.create_network(create("other", None)).unwrap();
        let mut networks = store.networks().unwrap();
        networks.iter_mut().find(|n| n.id == other.id).unwrap().name = selector.into();
        store.save_networks(networks).unwrap();
        if length == 64 {
            assert_eq!(store.inspect_network(selector).unwrap().id, original.id);
            store.remove_network(selector, false).unwrap();
            store.remove_network(selector, true).unwrap();
            assert!(store.inspect_network(selector).is_err());
            assert!(store.create_network(create(selector, None)).is_err());
        } else {
            assert!(store.inspect_network(selector).is_err());
            assert!(store.network_instances(selector).is_err());
            assert!(store.remove_network(selector, true).is_err());
            assert_eq!(
                store.inspect_network(&original.id).unwrap().name,
                "original"
            );
        }
        assert_eq!(store.inspect_network(&other.id).unwrap().name, selector);
    }

    #[test]
    fn docker_network_catalog_is_persistent_and_validates_ipam() {
        let (_directory, store) = store();
        assert_eq!(store.networks().unwrap().len(), 2);
        let one = store
            .create_network(create("app.net", Some("172.20.0.0/24")))
            .unwrap();
        assert_eq!(one.gateway, Some("172.20.0.1".parse().unwrap()));
        assert_eq!(
            store.inspect_network(&one.id[..12]).unwrap().name,
            "app.net"
        );
        assert_eq!(
            Store::open(store.root.clone())
                .unwrap()
                .inspect_network("app.net")
                .unwrap()
                .id,
            one.id
        );
        assert!(store.create_network(create("app.net", None)).is_err());
        assert!(
            store
                .create_network(create("overlap", Some("172.20.0.0/24")))
                .is_err()
        );
        for cidr in [
            "172.21.0.1/24",
            "172.21.0.0/16",
            "8.8.8.0/24",
            "198.18.0.0/24",
            "::/64",
        ] {
            assert!(store.create_network(create("invalid", Some(cidr))).is_err());
        }
        for name in ["host", "bridge", "none", "../escape"] {
            assert!(store.create_network(create(name, None)).is_err());
        }
        let two = store.create_network(create("auto", None)).unwrap();
        assert_ne!(one.subnet, two.subnet);
        assert!(store.remove_network("bridge", true).is_err());
        assert!(store.remove_network("none", true).is_err());
        assert!(store.remove_network("absent", false).is_err());
        store.remove_network("absent", true).unwrap();
        store.remove_network("app.net", false).unwrap();
        assert!(store.inspect_network("app.net").is_err());
    }

    #[test]
    fn docker_network_default_bridge_ipam_and_named_dns_differ() {
        let (_directory, store) = store();
        let mut cfg: Create = serde_json::from_value(serde_json::json!({
            "name":null,"image":"fixture","platform":null,"command":[],"entrypoint":null,
            "env":{},"cwd":null,"user":null,"mounts":[],"ports":[],"cpus":1,
            "memory_mib":128,"auto_remove":false,"interactive":false,"tty":null,
            "network":true,"network_name":"bridge"
        }))
        .unwrap();
        let _guard = store.lock().unwrap();
        store.assign_network(&mut cfg, "one", None).unwrap();
        let peer = cfg.peers.unwrap();
        assert_eq!(peer.address, "172.17.0.2".parse::<Ipv4Addr>().unwrap());
        assert!(peer.aliases.is_empty());
        let mut cfg = Create {
            peers: None,
            ipv4_address: Some("172.17.0.11".parse().unwrap()),
            ..cfg
        };
        assert!(store.assign_network(&mut cfg, "two", None).is_err());
        drop(_guard);
        store
            .create_network(create("dev", Some("192.168.50.0/24")))
            .unwrap();
        cfg.network_name = Some("dev".into());
        cfg.ipv4_address = Some("192.168.50.11".parse().unwrap());
        let _guard = store.lock().unwrap();
        store.assign_network(&mut cfg, "web", None).unwrap();
        let peer = cfg.peers.as_ref().unwrap();
        assert_eq!(peer.aliases, vec!["web"]);
        assert_eq!(peer.gateway, "192.168.50.1".parse::<Ipv4Addr>().unwrap());
        peer.validate().unwrap();
    }
}
