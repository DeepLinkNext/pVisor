//! Compose bridge declarations and the private packet network backing them.
use super::*;
use serde::{Deserializer, de::Error};
use std::net::Ipv4Addr;

pub(in crate::docker) const GROUPS: &str = "io.pvisor.compose.networks";
pub(in crate::docker) const HOSTNAME: &str = "io.pvisor.compose.hostname";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Bridge {
    #[serde(skip_serializing)]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    driver: Option<String>,
    #[serde(default, skip_serializing_if = "Ipam::empty")]
    ipam: Ipam,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ipam {
    #[serde(default)]
    config: Vec<Pool>,
}

impl Ipam {
    fn empty(&self) -> bool {
        self.config.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pool {
    subnet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway: Option<Ipv4Addr>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Endpoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    ipv4_address: Option<Ipv4Addr>,
}

type Endpoints = BTreeMap<String, Option<Endpoint>>;

pub(super) fn endpoints<'de, D: Deserializer<'de>>(d: D) -> Result<Endpoints, D::Error> {
    let value = serde_yaml::Value::deserialize(d)?;
    let mut result = Endpoints::new();
    if let serde_yaml::Value::Sequence(keys) = value {
        for key in keys {
            let key = key
                .as_str()
                .ok_or_else(|| D::Error::custom("expected network name"))?;
            if result.insert(key.to_owned(), None).is_some() {
                return Err(D::Error::custom("duplicate service network"));
            }
        }
    } else {
        result = serde_yaml::from_value(value).map_err(D::Error::custom)?;
    }
    if result.is_empty() || result.len() > 16 {
        return Err(D::Error::custom("expected 1–16 service networks"));
    }
    Ok(result)
}

impl Document {
    pub(super) fn resolve_networks(&mut self, project: &str) -> anyhow::Result<()> {
        let mut addresses = BTreeSet::new();
        for (service, definition) in &mut self.services {
            if definition.network_mode.is_some() {
                ensure!(
                    definition.networks.is_empty() && definition.ports.is_empty(),
                    "service {service}: network_mode conflicts with networks or published ports"
                );
                continue;
            }
            if definition.networks.is_empty() {
                definition.networks.insert("default".into(), None);
            }
            if definition.networks.contains_key("default") {
                self.networks.entry("default".into()).or_default();
            }
            for (name, endpoint) in &definition.networks {
                let network = self.networks.get(name).with_context(|| format!(
                    "service {service}: undefined network {name:?}; declare it or use the project default network"
                ))?;
                if let Some(ip) = endpoint.as_ref().and_then(|v| v.ipv4_address) {
                    let pool = network
                        .as_ref()
                        .and_then(|v| v.ipam.config.first())
                        .context("ipv4_address requires an IPAM subnet")?;
                    let base = network::subnet(&pool.subnet)?;
                    let gateway = pool
                        .gateway
                        .unwrap_or_else(|| Ipv4Addr::from(u32::from(base) + 1));
                    ensure!(
                        valid_host(base, ip)
                            && ip != gateway
                            && addresses.insert((name.clone(), ip)),
                        "invalid, reserved or duplicate static IP {ip} on {name}"
                    );
                }
            }
        }
        let mut subnets = BTreeSet::new();
        for (key, definition) in &mut self.networks {
            let bridge = definition.get_or_insert_with(Bridge::default);
            let name = format!("{project}_{key}");
            ensure!(
                valid_name(key) && key.len() <= 63 && valid_name(&name),
                "invalid project network name {key:?}"
            );
            ensure!(
                bridge.name.as_ref().is_none_or(|v| v == &name),
                "custom network names are unsupported"
            );
            ensure!(
                bridge.driver.as_deref().is_none_or(|v| v == "bridge"),
                "only bridge networks are supported"
            );
            ensure!(
                bridge.ipam.config.len() <= 1,
                "only one IPv4 pool per network is supported"
            );
            if let Some(pool) = bridge.ipam.config.first() {
                let base = network::subnet(&pool.subnet)?;
                ensure!(
                    subnets.insert(base) && pool.gateway.is_none_or(|ip| valid_host(base, ip)),
                    "overlapping Compose subnets or invalid gateway"
                );
            }
        }
        Ok(())
    }
}

fn valid_host(base: Ipv4Addr, ip: Ipv4Addr) -> bool {
    base.octets()[..3] == ip.octets()[..3] && (1..=254).contains(&ip.octets()[3])
}

impl Service {
    pub(super) fn static_ip(&self) -> Option<Ipv4Addr> {
        self.networks
            .values()
            .flatten()
            .find_map(|v| v.ipv4_address)
    }
}

impl Project {
    /// Logical network names in deterministic order, including an implicit
    /// default when used. No network or catalog access.
    pub fn network_keys(&self) -> impl Iterator<Item = &str> {
        self.document.networks.keys().map(String::as_str)
    }

    pub(super) fn segmented(&self) -> bool {
        self.document.networks.len() > 1
    }

    pub(super) fn check_networks(&self) -> anyhow::Result<()> {
        ensure!(
            !self.segmented()
                || self
                    .document
                    .networks
                    .values()
                    .flatten()
                    .all(|n| n.ipam.empty()),
            "multiple logical networks share one VM interface; per-network IPAM is unsupported"
        );
        Ok(())
    }

    fn backing(&self) -> NetworkCreate {
        let single = (!self.segmented())
            .then(|| self.document.networks.first_key_value())
            .flatten();
        let pool = single.and_then(|(_, bridge)| bridge.as_ref()?.ipam.config.first());
        NetworkCreate {
            name: format!(
                "{}_{}",
                self.name,
                single.map_or("segments", |(key, _)| key)
            ),
            subnet: pool.map(|p| p.subnet.clone()),
            gateway: pool.and_then(|p| p.gateway),
        }
    }

    pub(super) fn ensure_network(&self, store: &Store) -> anyhow::Result<()> {
        let request = self.backing();
        if let Some(network) = store
            .networks()?
            .into_iter()
            .find(|n| n.name == request.name)
        {
            ensure!(
                network.compose_project.as_deref() == Some(&self.name),
                "project network belongs to another owner"
            );
            ensure!(
                request
                    .subnet
                    .as_ref()
                    .is_none_or(|cidr| Some(cidr) == network.subnet.as_ref())
                    && request.gateway.is_none_or(|ip| Some(ip) == network.gateway),
                "network IPAM changed; run compose down before changing the subnet or gateway"
            );
        } else {
            store.create_project_network(request, Some(&self.name))?;
        }
        Ok(())
    }

    pub(super) fn apply_network(&self, service: &Service, config: &mut Create) {
        config.network_name = Some(self.backing().name);
        if self.segmented() {
            config.labels.insert(
                GROUPS.into(),
                service
                    .networks
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(","),
            );
        } else {
            config.ipv4_address = service.static_ip();
        }
        if let Some(hostname) = &service.hostname {
            config.labels.insert(HOSTNAME.into(), hostname.clone());
        }
    }
}
