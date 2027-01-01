use super::*;
use crate::env::cache::BLOB_TARGET_ENV;

const MIB: usize = 1024 * 1024;
const FAMILY: &str = "pvisor-image-pack";
pub(super) const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Packing {
    blob_target_bytes: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    format: String,
    format_version: u32,
    packing: Packing,
}

impl Packing {
    pub(super) const DEFAULT: Self = Self {
        blob_target_bytes: 32 * MIB as u32,
    };

    pub(super) fn target(self) -> usize {
        self.blob_target_bytes as usize
    }

    pub(super) fn validate(self) -> anyhow::Result<Self> {
        ensure!(
            self.target() == 32 * MIB || self.target() == 64 * MIB,
            "unsupported Image Pack blob target"
        );
        Ok(self)
    }

    fn configured() -> anyhow::Result<Option<Self>> {
        std::env::var_os(BLOB_TARGET_ENV)
            .map(|value| {
                let mib = match value.to_str() {
                    Some("32") => 32,
                    Some("64") => 64,
                    _ => bail!("{BLOB_TARGET_ENV} must be 32 or 64"),
                };
                Ok(Self {
                    blob_target_bytes: (mib * MIB) as u32,
                })
            })
            .transpose()
    }

    pub(super) fn decode(bytes: &[u8]) -> anyhow::Result<Self> {
        ensure!(
            bytes.len() <= MAX_CONTROL,
            "cache format marker is too large"
        );
        let marker: Marker = serde_json::from_slice(bytes).context("unsupported cache format")?;
        ensure!(
            marker.format == FAMILY && marker.format_version == VERSION,
            "unsupported cache format"
        );
        let format = marker.packing.validate()?;
        ensure!(
            format.encode()? == bytes,
            "noncanonical Image Pack format marker"
        );
        Ok(format)
    }

    pub(super) fn encode(self) -> anyhow::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&Marker {
            format: FAMILY.into(),
            format_version: VERSION,
            packing: self,
        })?)
    }

    pub(super) fn from_commit(commit: &Commit) -> anyhow::Result<Self> {
        ensure!(
            commit.format_version == VERSION && commit.format == FAMILY,
            "COMMIT format identity mismatch"
        );
        commit.packing.validate()
    }

    pub(super) fn for_write(storage: &Storage) -> anyhow::Result<Packing> {
        Self::write_policy(
            storage
                .read("format.json", None, MAX_CONTROL)?
                .map(|object| Self::decode(&object.bytes))
                .transpose()?,
            Packing::configured()?,
        )
    }

    fn write_policy(
        existing: Option<Self>,
        configured: Option<Packing>,
    ) -> anyhow::Result<Packing> {
        match existing {
            Some(existing) => {
                ensure!(
                    configured.is_none_or(|requested| requested == existing),
                    "{BLOB_TARGET_ENV} does not match the initialized Image Pack pool"
                );
                Ok(existing)
            }
            None => Ok(configured.unwrap_or(Packing::DEFAULT)),
        }
    }
}

pub(super) fn family() -> String {
    FAMILY.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::new(None, None, Some(32))]
    #[case::new_large(None, Some(64), Some(64))]
    #[case::existing(Some(64), None, Some(64))]
    #[case::same(Some(64), Some(64), Some(64))]
    #[case::conflict(Some(64), Some(32), None)]
    fn policy(
        #[case] marker: Option<u32>,
        #[case] config: Option<u32>,
        #[case] result: Option<u32>,
    ) {
        let pack = |mib| Packing {
            blob_target_bytes: mib * MIB as u32,
        };
        assert_eq!(
            Packing::write_policy(marker.map(pack), config.map(pack)).ok(),
            result.map(pack),
        );
    }

    #[test]
    fn only_canonical_image_pack_v1_markers_are_supported() {
        let bytes = Packing::DEFAULT.encode().unwrap();
        assert_eq!(
            bytes,
            br#"{"format":"pvisor-image-pack","format_version":1,"packing":{"blob_target_bytes":33554432}}"#
        );
        assert_eq!(Packing::decode(&bytes).unwrap(), Packing::DEFAULT);
        assert!(Packing::decode(br#"{"format":"pvisor-image-pack","format_version":2,"packing":{"blob_target_bytes":33554432}}"#).is_err());
    }
}
