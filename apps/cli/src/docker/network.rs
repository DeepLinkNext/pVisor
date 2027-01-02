//! Docker network command syntax and rendering.
use super::*;
use clap::{Args, Subcommand};
use pvisor_overlaynet::api::VmNetworkConfiguration;
use std::io::Write;

#[derive(Debug, Args)]
pub(crate) struct NetworkArgs {
    #[command(subcommand)]
    command: NetworkCommand,
}

#[derive(Debug, Subcommand)]
#[command(
    next_display_order = None,
    subcommand_help_heading = "Available Commands",
    help_template = crate::cli::COMMAND_HELP
)]
enum NetworkCommand {
    /// Create a user-defined IPv4 /24 network.
    Create {
        /// Network driver.
        #[arg(short, long, default_value = "bridge", value_parser = ["bridge"])]
        driver: String,
        /// IPv4 /24 subnet in CIDR notation.
        #[arg(long)]
        subnet: Option<String>,
        /// IPv4 gateway address.
        #[arg(long)]
        gateway: Option<std::net::Ipv4Addr>,
        name: String,
    },
    /// List networks.
    #[command(visible_alias = "list")]
    Ls {
        /// Print only network IDs.
        #[arg(short, long)]
        quiet: bool,
        /// Print full network IDs.
        #[arg(long)]
        no_trunc: bool,
    },
    /// Show network settings and active container endpoints.
    Inspect {
        #[arg(required = true, num_args = 1..)]
        networks: Vec<String>,
    },
    /// Remove unused user-defined networks.
    #[command(visible_alias = "remove")]
    Rm {
        /// Ignore missing networks; attached/built-in networks are still refused.
        #[arg(short, long)]
        force: bool,
        #[arg(required = true, num_args = 1..)]
        networks: Vec<String>,
    },
}

pub(super) fn run(args: NetworkArgs) -> anyhow::Result<i32> {
    let store = Store::discover()?;
    let mut output = std::io::stdout().lock();
    match args.command {
        NetworkCommand::Create {
            driver: _,
            subnet,
            gateway,
            name,
        } => {
            writeln!(
                output,
                "{}",
                store
                    .create_network(docker::NetworkCreate {
                        name,
                        subnet,
                        gateway
                    })?
                    .id
            )?;
        }
        NetworkCommand::Ls { quiet, no_trunc } => {
            if !quiet {
                writeln!(output, "NETWORK ID\tNAME\tDRIVER\tSCOPE")?;
            }
            for network in store.networks()? {
                let id = if no_trunc {
                    &network.id
                } else {
                    &network.id[..12]
                };
                if quiet {
                    writeln!(output, "{id}")?;
                } else {
                    writeln!(
                        output,
                        "{id}\t{}\t{}\tlocal",
                        network.name,
                        if network.subnet.is_some() {
                            "bridge"
                        } else {
                            "null"
                        }
                    )?;
                }
            }
        }
        NetworkCommand::Inspect { networks } => {
            let mut inspected = vec![];
            let status = batch(&networks, |selector| {
                let network = store
                    .inspect_network(selector)
                    .with_context(|| format!("inspect network {selector:?}"))?;
                let containers: serde_json::Map<String, serde_json::Value> = store
                    .network_instances(&network.id)
                    .with_context(|| format!("list attachments for network {selector:?}"))?
                    .into_iter()
                    .filter(|instance| instance.has_active_endpoint())
                    .map(|instance| {
                        let address = instance
                            .config
                            .peers
                            .as_ref()
                            .map(|peer| format!("{}/24", peer.address))
                            .unwrap_or_default();
                        let mac = instance
                            .config
                            .peers
                            .as_ref()
                            .map(|peer| {
                                pvisor_overlaynet::api::VmNetworkConfig::guest_mac(peer.address)
                                    .map(|b| format!("{b:02x}"))
                                    .join(":")
                            })
                            .unwrap_or_default();
                        (
                            instance.id.clone(),
                            serde_json::json!({"Name":instance.name,"EndpointID":instance.id,
                            "MacAddress":mac,"IPv4Address":address,"IPv6Address":""}),
                        )
                    })
                    .collect();
                let ipam = if let Some(subnet) = &network.subnet {
                    vec![serde_json::json!({"Subnet":subnet,"Gateway":network.gateway})]
                } else {
                    vec![]
                };
                inspected.push(serde_json::json!({"Name":network.name,"Id":network.id,"Created":network.created_ms,
                    "Scope":"local","Driver":if network.subnet.is_some() {"bridge"} else {"null"},
                    "EnableIPv4":network.subnet.is_some(),"EnableIPv6":false,"Internal":false,
                    "IPAM":{"Driver":"default","Config":ipam},"Containers":containers,"Options":{},"Labels":{}}));
                Ok(())
            })?;
            writeln!(output, "{}", serde_json::to_string_pretty(&inspected)?)?;
            return Ok(status);
        }
        NetworkCommand::Rm { force, networks } => {
            return batch(&networks, |selector| {
                store.remove_network(selector, force)?;
                writeln!(output, "{selector}")?;
                Ok(())
            });
        }
    }
    Ok(0)
}
