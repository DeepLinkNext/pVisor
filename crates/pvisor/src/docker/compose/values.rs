use super::*;
use serde::{Deserializer, de::Error};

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
    Vec::<String>::deserialize(d)?
        .into_iter()
        .map(|s| Parsed::parse(s, parse_port_mapping).map_err(D::Error::custom))
        .collect()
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
#[serde(try_from = "String")]
pub(super) struct Volume {
    pub(super) source: Source,
    pub(super) target: PathBuf,
    pub(super) read_only: bool,
}

impl TryFrom<String> for Volume {
    type Error = anyhow::Error;

    fn try_from(text: String) -> anyhow::Result<Self> {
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
