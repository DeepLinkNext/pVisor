//! Metadata queries, selector resolution and filter validation.
use super::format::{Format, write_table};
use super::*;
use crate::host::{SessionCommand, frontend::Frontend};
use serde_json::{Value, json};
use std::io::IsTerminal;

pub(super) fn labels(entries: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for entry in entries {
        let (key, value) = entry.split_once('=').unwrap_or((entry, ""));
        ensure!(
            !key.is_empty() && !key.contains('\0') && !value.contains('\0'),
            "invalid label"
        );
        result.insert(key.into(), value.into());
    }
    Ok(result)
}

pub(super) struct Filters {
    fields: BTreeMap<String, Vec<String>>,
    published: Option<Vec<(docker::PortProtocol, std::ops::RangeInclusive<u16>)>>,
    pub(super) references: globset::GlobSet,
}
impl Filters {
    fn matches_ports(&self, ports: &[docker::Port]) -> bool {
        self.published.as_ref().is_none_or(|ranges| {
            ports.iter().any(|port| {
                ranges.iter().any(|(protocol, range)| {
                    *protocol == port.protocol && range.contains(&port.host)
                })
            })
        })
    }

    fn resolve_ancestors(&mut self, store: &Store) -> anyhow::Result<()> {
        if let Some(values) = self.fields.get_mut("ancestor") {
            let mut resolved = Vec::new();
            for selector in values.iter() {
                if matches!(
                    selector.as_str(),
                    HOST_PROCESS_SELECTOR | HOST_ROOT_SELECTOR
                ) {
                    resolved.push(selector.clone());
                } else if let Some(id) = store.image_id(selector)? {
                    resolved.push(id);
                } else {
                    let prefix = selector.strip_prefix("sha256:").unwrap_or(selector);
                    if prefix.len() >= 4 && prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                        // A running Session retains an untagged image pin even
                        // after its last catalog alias has been removed.
                        resolved.push(selector.clone());
                    }
                }
            }
            *values = resolved;
        }
        Ok(())
    }

    pub(super) fn parse(values: &[String], image: bool) -> anyhow::Result<Self> {
        let mut result = BTreeMap::<String, Vec<String>>::new();
        let mut published = None;
        let mut references = globset::GlobSetBuilder::new();
        for value in values {
            let (key, value) = value.split_once('=').context("filter requires KEY=VALUE")?;
            let supported = if image {
                ["label", "reference", "dangling"].contains(&key)
            } else {
                [
                    "id", "name", "status", "label", "ancestor", "exited", "health", "publish",
                    "network",
                ]
                .contains(&key)
            };
            ensure!(
                supported && !value.is_empty(),
                "unsupported or empty filter: {key}"
            );
            match key {
                "publish" => {
                    ensure!(
                        !value.contains(':'),
                        "publish matches a host port, not a port mapping"
                    );
                    let (range, protocol) = value.split_once('/').unwrap_or((value, "tcp"));
                    let (start, end) = range.split_once('-').unwrap_or((range, range));
                    let start = start
                        .parse::<u16>()
                        .context("invalid publish filter port")?;
                    let end = end.parse::<u16>().context("invalid publish filter port")?;
                    ensure!(start <= end, "invalid publish filter range: {range}");
                    let ports = published.get_or_insert_with(Vec::new);
                    if protocol.eq_ignore_ascii_case("tcp") {
                        ports.push((docker::PortProtocol::Tcp, start..=end));
                    } else if protocol.eq_ignore_ascii_case("udp") {
                        ports.push((docker::PortProtocol::Udp, start..=end));
                    }
                    continue;
                }
                "exited" => {
                    value.parse::<i32>().context("invalid exit-code filter")?;
                }
                "dangling" => ensure!(
                    ["true", "false"].contains(&value),
                    "invalid dangling filter"
                ),
                "health" => ensure!(
                    ["starting", "healthy", "unhealthy", "none"].contains(&value),
                    "invalid health filter"
                ),
                "reference" => {
                    references.add(globset::Glob::new(value)?);
                    continue;
                }
                "label" => {
                    labels(&[value.into()])?;
                }
                _ => {}
            }
            result.entry(key.into()).or_default().push(value.into());
        }
        Ok(Self {
            fields: result,
            published,
            references: references.build()?,
        })
    }

    pub(super) fn matches(&self, metadata: &Value, image: bool) -> anyhow::Result<bool> {
        for (key, values) in &self.fields {
            let matches = |value: &String| -> anyhow::Result<bool> {
                Ok(match key.as_str() {
                    "label" => {
                        let (key, expected) = value
                            .split_once('=')
                            .map_or((value.as_str(), None), |(k, v)| (k, Some(v)));
                        metadata["Config"]["Labels"].get(key).is_some_and(|actual| {
                            expected.is_none_or(|expected| actual.as_str() == Some(expected))
                        })
                    }
                    "id" => metadata["Id"].as_str().unwrap_or("").starts_with(value),
                    "name" => metadata["Name"].as_str().unwrap_or("").contains(value),
                    "status" => metadata["State"]["Status"] == *value,
                    "network" => metadata["NetworkSettings"]["Networks"]
                        .as_object()
                        .is_some_and(|networks| {
                            networks.iter().any(|(name, settings)| {
                                name == value
                                    || settings["NetworkID"]
                                        .as_str()
                                        .is_some_and(|id| id.starts_with(value))
                            })
                        }),
                    "exited" => {
                        metadata["State"]["Status"] == "exited"
                            && metadata["State"]["ExitCode"].as_i64() == value.parse::<i64>().ok()
                    }
                    "health" => {
                        metadata
                            .pointer("/State/Health/Status")
                            .and_then(Value::as_str)
                            .unwrap_or("none")
                            == value
                    }
                    "ancestor"
                        if matches!(value.as_str(), HOST_PROCESS_SELECTOR | HOST_ROOT_SELECTOR) =>
                    {
                        metadata["Config"]["Image"] == *value
                    }
                    "ancestor" => metadata["Image"].as_str().is_some_and(|id| {
                        id.starts_with(value)
                            || id
                                .strip_prefix("sha256:")
                                .is_some_and(|id| id.starts_with(value))
                    }),
                    "dangling" if image => metadata["RepoTags"]
                        .as_array()
                        .is_some_and(|tags| tags.is_empty() == (value == "true")),
                    _ => false,
                })
            };
            if key == "label" {
                for value in values {
                    if !matches(value)? {
                        return Ok(false);
                    }
                }
            } else {
                let mut found = false;
                for value in values {
                    found |= matches(value)?;
                }
                if !found {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

pub(super) fn inspect(mut args: Inspect, forced: Option<&str>) -> anyhow::Result<i32> {
    if args.files {
        ensure!(
            forced.is_none() && args.selectors.len() <= 1,
            "use pvisor inspect --files [SOURCE] [-- COMMAND] for a read-only file view"
        );
        let mut selector = args.selectors.first().map(PathBuf::from);
        crate::session::stage_source::take_version(&mut selector, &mut args.at)?;
        ensure!(
            args.at.is_none() || args.checkpoint.is_none(),
            "a workspace version conflicts with --checkpoint"
        );
        return Frontend::new()?.call(SessionCommand::Inspect(
            crate::session::status::InspectArgs {
                selector,
                output_dir: args.output_dir,
                checkpoint: args.checkpoint,
                at: args.at,
                command: args.after_separator,
            },
        ));
    }
    // Without --files, Docker's -- only terminates option parsing.
    args.selectors.extend(args.after_separator);
    ensure!(
        forced.is_none() || args.kind.as_deref().is_none_or(|kind| Some(kind) == forced),
        "conflicting inspect resource types"
    );
    let kind = forced.or(args.kind.as_deref());
    let format = args.format.as_deref().map(Format::parse).transpose()?;
    let store = Store::discover()?;
    let mut rows = vec![];
    let status = batch(&args.selectors, |selector| {
        let row = match kind {
            Some("image") => store
                .inspect_image(selector)
                .with_context(|| format!("inspect image {selector:?}"))?,
            Some("container") => store
                .inspect_container(selector)
                .with_context(|| format!("inspect container {selector:?}"))?,
            _ => match store.find_container(selector)? {
                Some(container) => store.container_metadata(&container)?,
                None => store
                    .find_image_metadata(selector)?
                    .with_context(|| format!("No such container or image: {selector}"))?,
            },
        };
        if let Some(format) = &format {
            println!("{}", format.render(&row)?);
        } else {
            rows.push(row);
        }
        Ok(())
    })?;
    if format.is_none() {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    }
    Ok(status)
}

fn elapsed(now_ms: u64, since_ms: u64) -> String {
    let seconds = now_ms.saturating_sub(since_ms) / 1000;
    let (value, unit) = [(86_400, "day"), (3_600, "hour"), (60, "minute")]
        .into_iter()
        .find_map(|(scale, unit)| (seconds >= scale).then_some((seconds / scale, unit)))
        .unwrap_or((seconds, "second"));
    format!("{value} {unit}{}", if value == 1 { "" } else { "s" })
}

fn formatted_row(
    row: &PsRow<'_>,
    no_trunc: bool,
    config: Option<&docker::Create>,
    metadata: &Value,
) -> Value {
    let labels = config
        .into_iter()
        .flat_map(|c| &c.labels)
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    let mounts = config
        .into_iter()
        .flat_map(|c| &c.mounts)
        .map(|m| m.target.to_string_lossy())
        .collect::<Vec<_>>()
        .join(",");
    json!({
        "ID": row.display_id(no_trunc), "Image": row.image, "Command": row.command.join(" "),
        "State": row.state, "Status": row.state, "Names": row.name, "Ports": row.ports,
        "Labels": labels, "Mounts": mounts,
        "Networks": config.and_then(|c| c.network_name.as_deref()).unwrap_or_default(),
        "CreatedAt": metadata["Created"],
        "Changes": metadata["Pvisor"]["Changes"]["State"]
    })
}

fn terminal_row(
    row: &PsRow<'_>,
    no_trunc: bool,
    now: u64,
    created: u64,
    started: u64,
) -> [String; 7] {
    let [id, image, command, mut status, ports, name] = row.cells(no_trunc);
    if row.state == "running" && started != 0 {
        status = format!("Up {}", elapsed(now, started));
    }
    let age = if created == 0 {
        String::new()
    } else {
        format!("{} ago", elapsed(now, created))
    };
    [id, image, command, age, status, ports, name]
}

pub(super) fn containers(args: List) -> anyhow::Result<i32> {
    let mut filters = Filters::parse(&args.filters, false)?;
    let format = args.format.as_deref().map(Format::parse).transpose()?;
    let store = Store::discover()?;
    filters.resolve_ancestors(&store)?;
    let mut table = (!args.quiet && format.is_none() && io::stdout().is_terminal()).then(|| {
        vec![
            [
                "CONTAINER ID",
                "IMAGE",
                "COMMAND",
                "CREATED",
                "STATUS",
                "PORTS",
                "NAMES",
            ]
            .map(str::to_owned),
        ]
    });
    let now_ms = pvisor::unix_now_ms();
    let mut changes = Vec::new();
    if !args.quiet && !args.noheading {
        if let Some(format) = &format {
            if let Some(header) = format.header() {
                println!("{header}");
            }
        } else if table.is_none() {
            ps_header(&mut io::stdout(), false)?;
        }
    }
    enum Listing<'a> {
        Image(&'a docker::Instance),
        Staged(docker::StagedStatus),
    }
    let containers = store.containers()?;
    let mut entries = Vec::new();
    for container in &containers {
        let (created, listing) = match container {
            docker::Container::Image(i) => {
                if !args.all && !matches!(i.state.as_str(), "running" | "restarting") {
                    continue;
                }
                (i.created_ms, Listing::Image(i))
            }
            docker::Container::Staged(s) => {
                let status = s.observe()?;
                if !args.all && !status.running() {
                    continue;
                }
                (status.started_ms(), Listing::Staged(status))
            }
        };
        entries.push((created, container, listing));
    }
    entries.sort_by_key(|(created, ..)| std::cmp::Reverse(*created));
    for (created_ms, container, listing) in entries {
        let (staged, published) = match &listing {
            Listing::Image(i) => (
                i.config.mounts.iter().any(|mount| mount.staged),
                i.published_ports(),
            ),
            Listing::Staged(_) => (true, &[][..]),
        };
        if !filters.matches_ports(published) {
            continue;
        }
        let metadata = if format.is_some()
            || !filters.fields.is_empty()
            || (table.is_some() && args.all && staged)
        {
            match &listing {
                Listing::Image(_) if format.is_none() && filters.fields.is_empty() => {
                    store.container_metadata(container).unwrap_or(Value::Null)
                }
                Listing::Image(_) => store.container_metadata(container)?,
                Listing::Staged(status) => status.inspect(),
            }
        } else {
            Value::Null
        };
        if !filters.matches(&metadata, false)? {
            continue;
        }
        let id = container.id();
        let name = container.name();
        let ports;
        let (row, started_ms, config) = match &listing {
            Listing::Image(i) => {
                ports = port::display(published);
                (
                    PsRow {
                        id,
                        name,
                        image: &i.image.reference,
                        command: &i.argv,
                        state: metadata["State"]["Status"].as_str().unwrap_or(&i.state),
                        exit_code: i.exit_code,
                        ports: &ports,
                    },
                    i.started_ms,
                    Some(&i.config),
                )
            }
            Listing::Staged(s) => (
                PsRow {
                    id,
                    name,
                    image: s.image,
                    command: s.command(),
                    state: s.state,
                    exit_code: s.exit_code,
                    ports: "",
                },
                s.started_ms(),
                None,
            ),
        };
        if args.quiet {
            println!("{}", row.display_id(args.no_trunc));
        } else if let Some(format) = &format {
            let data = formatted_row(&row, args.no_trunc, config, &metadata);
            println!(
                "{}",
                format.render_with_labels(&data, Some(&metadata["Config"]["Labels"]))?
            );
        } else if let Some(table) = &mut table {
            if args.all {
                changes.push(if staged {
                    metadata["Pvisor"]["Changes"]["State"]
                        .as_str()
                        .unwrap_or("unknown")
                        .to_owned()
                } else {
                    "-".to_owned()
                });
            }
            table.push(terminal_row(
                &row,
                args.no_trunc,
                now_ms,
                created_ms,
                started_ms,
            ));
        } else {
            ps_row(&mut io::stdout(), row, false, args.no_trunc)?;
        }
    }
    if let Some(table) = table {
        let first = usize::from(args.noheading);
        if !changes.iter().any(|state| state != "-") {
            write_table(&mut io::stdout().lock(), &table[first..])?;
            return Ok(0);
        }
        let states = std::iter::once("CHANGES".to_owned()).chain(changes);
        let rows: Vec<_> = table
            .into_iter()
            .zip(states)
            .map(|([id, image, command, age, status, ports, name], state)| {
                [id, image, command, age, status, state, ports, name]
            })
            .collect();
        write_table(&mut io::stdout().lock(), &rows[first..])?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_table_and_template_share_id_and_unknown_exit_semantics() {
        let row = PsRow {
            id: "run-12345678-1234-1234-1234-123456789abc",
            image: "@root",
            command: &["sh".into(), "-l".into()],
            state: "exited",
            exit_code: None,
            ports: "",
            name: "worker",
        };
        let table = terminal_row(&row, false, 61_000, 1_000, 1_000);
        let metadata =
            json!({"Created":"when","Pvisor":{"Changes":{"State":"partial","StageCount":1}}});
        let template = formatted_row(&row, false, None, &metadata);
        let format = Format::parse("{{.Status}} {{.Changes}}").unwrap();
        assert_eq!(format.render(&template).unwrap(), "exited partial");
        assert_eq!(table[0], "run-12345678");
        assert_eq!(template["ID"], table[0]);
        assert_eq!(template["Image"], table[1]);
        assert_eq!(template["Names"], table[6]);
        assert_eq!(template["CreatedAt"], "when");
        assert_eq!(table[3], "1 minute ago");
        assert_eq!(table[4], "Exited");
        assert_eq!(formatted_row(&row, true, None, &Value::Null)["ID"], row.id);
    }

    #[test]
    fn elapsed_time_uses_known_creation_or_start_times() {
        for (age_ms, expected) in [
            (0, "0 seconds"),
            (1_000, "1 second"),
            (120_000, "2 minutes"),
            (3_600_000, "1 hour"),
            (172_800_000, "2 days"),
        ] {
            assert_eq!(elapsed(1_000 + age_ms, 1_000), expected);
        }
        assert_eq!(elapsed(1_000, 2_000), "0 seconds");
    }

    #[test]
    fn publish_filters_match_only_active_host_ports() {
        let ports = [docker::parse_port_mapping("127.0.0.1:41002:8000").unwrap()];
        for (value, expected) in [
            ("41002", true),
            ("41002/TCP", true),
            ("41002/udp", false),
            ("41001-41002/tcp", true),
            ("41003-41004", false),
            ("8000", false),
        ] {
            let filters = Filters::parse(&[format!("publish={value}")], false).unwrap();
            assert_eq!(filters.matches_ports(&ports), expected, "{value}");
            assert!(!filters.matches_ports(&[]));
        }
        let filters = Filters::parse(&["publish=1".into(), "publish=41002".into()], false).unwrap();
        assert!(filters.matches_ports(&ports));
        let mut udp = ports.clone();
        udp[0].protocol = docker::PortProtocol::Udp;
        assert!(!filters.matches_ports(&udp));
        assert!(
            Filters::parse(&["publish=41002/udp".into()], false)
                .unwrap()
                .matches_ports(&udp)
        );
        for bad in ["8000:80", "65536", "12-2", "abc", "12-"] {
            assert!(Filters::parse(&[format!("publish={bad}")], false).is_err());
        }
    }

    #[test]
    fn filters_validate_and_combine_labels_with_other_predicates() {
        let row = json!({"Name":"/worker","State":{"Status":"exited","ExitCode":23},
            "Config":{"Labels":{"a":"1","b":""}}});
        let filters = Filters::parse(
            &["label=a=1".into(), "label=b".into(), "exited=23".into()],
            false,
        )
        .unwrap();
        assert!(filters.matches(&row, false).unwrap());
        assert!(
            !Filters::parse(&["label=missing".into()], false)
                .unwrap()
                .matches(&row, false)
                .unwrap()
        );
        for filter in ["missing=x", "exited=no", "health=bogus"] {
            assert!(Filters::parse(&[filter.into()], false).is_err());
        }
    }
}
