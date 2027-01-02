use super::*;
use serde::{Deserializer, de::Error};

// Interpolation produces strings. Coerce only fields with a numeric or boolean
// contract; environment, command and label values must retain their spelling.
pub(super) fn boolean<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    match serde_yaml::Value::deserialize(d)? {
        serde_yaml::Value::Bool(value) => Ok(value),
        serde_yaml::Value::String(text) if text == "true" => Ok(true),
        serde_yaml::Value::String(text) if text == "false" => Ok(false),
        _ => Err(D::Error::custom("expected true or false")),
    }
}

fn unsigned<'de, D, T>(d: D, message: &str) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: TryFrom<u64>,
{
    let value = match serde_yaml::Value::deserialize(d)? {
        serde_yaml::Value::Null => return Ok(None),
        serde_yaml::Value::Number(number) => number.as_u64(),
        serde_yaml::Value::String(text) if text.bytes().all(|b| b.is_ascii_digit()) => {
            text.parse::<u64>().ok()
        }
        _ => None,
    };
    value
        .and_then(|n| T::try_from(n).ok())
        .map(Some)
        .ok_or_else(|| D::Error::custom(message))
}

pub(super) fn cpus<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    unsigned(
        d,
        "cpus must be a positive whole vCPU count, not a fractional CPU quota",
    )
}

pub(super) fn retries<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    unsigned(d, "healthcheck retries must be a positive integer")
}

// Only the spelling participates in config export and service identity.
#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub(super) struct Parsed<T> {
    spelling: String,
    #[serde(skip)]
    value: T,
}

impl<T: Clone> Parsed<T> {
    pub(super) fn value(&self) -> T {
        self.value.clone()
    }

    fn parse<E>(spelling: String, parse: impl FnOnce(&str) -> Result<T, E>) -> Result<Self, E> {
        let value = parse(&spelling)?;
        Ok(Self { spelling, value })
    }
}

pub(super) fn ports<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Parsed<Port>>, D::Error> {
    Vec::<serde_yaml::Value>::deserialize(d)?
        .into_iter()
        .map(|value| port(value).map_err(D::Error::custom))
        .collect()
}

fn port(value: serde_yaml::Value) -> anyhow::Result<Parsed<Port>> {
    fn number<'de, D: Deserializer<'de>>(d: D) -> Result<u16, D::Error> {
        unsigned(d, "expected a decimal port number")?
            .ok_or_else(|| D::Error::custom("missing port"))
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Mapping {
        #[serde(deserialize_with = "number")]
        target: u16,
        #[serde(default, deserialize_with = "number")]
        published: u16,
        host_ip: Option<std::net::Ipv4Addr>,
        protocol: Option<String>,
        mode: Option<String>,
    }

    let text = match value {
        serde_yaml::Value::String(text) => text,
        serde_yaml::Value::Number(n) => n.to_string(),
        other => {
            let mapping: Mapping = serde_yaml::from_value(other)?;
            ensure!(
                mapping.protocol.as_deref().is_none_or(|p| p == "tcp"),
                "only TCP port publishing is supported"
            );
            ensure!(
                mapping.mode.as_deref().is_none_or(|m| m == "ingress"),
                "unsupported port publishing mode"
            );
            match mapping.host_ip {
                Some(host) => format!("{host}:{}:{}", mapping.published, mapping.target),
                None if mapping.published == 0 => mapping.target.to_string(),
                None => format!("{}:{}", mapping.published, mapping.target),
            }
        }
    };
    Parsed::parse(text, parse_port_mapping)
}

pub(super) fn memory<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Parsed<u32>>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|s| Parsed::parse(s, parse_memory_limit))
        .transpose()
        .map_err(D::Error::custom)
}

pub(super) fn signal<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Parsed<i32>>, D::Error> {
    Option::<String>::deserialize(d)?
        .filter(|s| !s.is_empty())
        .map(|s| Parsed::parse(s, GuestSignal::parse_signal))
        .transpose()
        .map_err(D::Error::custom)
}

pub(super) fn grace<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Parsed<u64>>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|s| Parsed::parse(s, milliseconds))
        .transpose()
        .map_err(D::Error::custom)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "serde_yaml::Value")]
pub(super) struct Volume {
    pub(super) source: Source,
    pub(super) target: PathBuf,
    pub(super) read_only: bool,
}

impl TryFrom<serde_yaml::Value> for Volume {
    type Error = anyhow::Error;

    fn try_from(value: serde_yaml::Value) -> anyhow::Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Bind {
            #[serde(default, deserialize_with = "boolean")]
            create_host_path: bool,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Mapping {
            #[serde(rename = "type")]
            kind: String,
            source: String,
            target: String,
            #[serde(default, deserialize_with = "boolean")]
            read_only: bool,
            bind: Option<Bind>,
        }
        let text = match value {
            serde_yaml::Value::String(text) => text,
            other => {
                let mount: Mapping = serde_yaml::from_value(other)?;
                ensure!(
                    !mount.source.is_empty() && !mount.source.contains('\0'),
                    "invalid mount source"
                );
                ensure!(
                    !mount.target.contains([':', '\0']),
                    "invalid mount destination"
                );
                validate_target(Path::new(&mount.target))?;
                let source = match mount.kind.as_str() {
                    "bind" => {
                        ensure!(
                            !mount.bind.is_some_and(|b| b.create_host_path),
                            "Compose bind mounts require an existing host path; create_host_path is unsupported"
                        );
                        Source::Bind(mount.source.into())
                    }
                    "volume" if mount.bind.is_none() => Source::Named(mount.source),
                    _ => bail!("expected a bind or named volume mount without driver options"),
                };
                return Ok(Self {
                    source,
                    target: mount.target.into(),
                    read_only: mount.read_only,
                });
            }
        };
        let (source, target, mode) = super::super::volumes::split_mount(&text)?;
        ensure!(
            mode != "stage",
            "the pVisor Compose subset does not support :stage; use pvisor run -v HOST:GUEST:stage for staged writes. :ro and :rw do not stage changes"
        );
        Ok(Self {
            source: source.context("Compose requires an explicit mount source")?,
            target: target.into(),
            read_only: mode == "ro",
        })
    }
}

impl serde::Serialize for Volume {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let source = match &self.source {
            Source::Bind(path) => path
                .to_str()
                .ok_or_else(|| serde::ser::Error::custom("non-UTF-8 bind source"))?,
            Source::Named(name) => name,
        };
        let mode = if self.read_only { "ro" } else { "rw" };
        serializer.serialize_str(&format!("{source}:{}:{mode}", self.target.display()))
    }
}

impl Volume {
    pub(super) fn named(&self) -> Option<&str> {
        match &self.source {
            Source::Named(name) => Some(name),
            Source::Bind(_) => None,
        }
    }
}
