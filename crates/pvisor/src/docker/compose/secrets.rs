//! Local Compose file secrets use the same single-inode share as file binds.
use super::*;
use serde::de::Error;
use serde_yaml::Value;

const FILE_LABEL: &str = "io.pvisor.compose.file-secret.";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    pub(super) file: PathBuf,
    #[serde(skip_serializing)]
    name: Option<String>,
}

impl Definition {
    pub(super) fn resolve(&mut self, project: &str, key: &str, base: &Path) -> anyhow::Result<()> {
        ensure!(valid_name(key), "invalid file secret key: {key}");
        ensure!(
            self.name
                .as_ref()
                .is_none_or(|n| n == &format!("{project}_{key}")),
            "custom secret names are unsupported"
        );
        ensure!(
            !self.file.as_os_str().is_empty(),
            "secret {key}: missing file path"
        );
        self.file = base.join(&self.file);
        Ok(())
    }
}

fn target(key: &str) -> PathBuf {
    Path::new("/run/secrets").join(key)
}

pub(super) fn grants<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Grant {
        source: String,
        target: Option<PathBuf>,
    }
    Vec::<Value>::deserialize(d)?
        .into_iter()
        .map(|value| {
            if let Value::String(key) = value {
                return Ok(key);
            }
            let grant: Grant = serde_yaml::from_value(value).map_err(D::Error::custom)?;
            if let Some(path) = grant.target
                && path != Path::new(&grant.source)
                && path != target(&grant.source)
            {
                return Err(D::Error::custom("custom secret targets are unsupported"));
            }
            Ok(grant.source)
        })
        .collect()
}

pub(super) fn validate(
    service: &Service,
    definitions: &BTreeMap<String, Definition>,
) -> anyhow::Result<()> {
    ensure!(
        !service
            .labels
            .keys()
            .any(|label| label.starts_with(FILE_LABEL)),
        "file secret labels are reserved"
    );
    let mut seen = BTreeSet::new();
    for key in &service.secrets {
        ensure!(definitions.contains_key(key), "undefined secret: {key}");
        ensure!(seen.insert(key), "duplicate secret: {key}");
        let path = target(key);
        ensure!(
            !service
                .volumes
                .iter()
                .any(|v| path.starts_with(&v.target) || v.target.starts_with(&path)),
            "mount overlaps secret target {path:?}"
        );
    }
    Ok(())
}

pub(super) fn attach(
    config: &mut Create,
    key: &str,
    definition: &Definition,
) -> anyhow::Result<()> {
    let file = &definition.file;
    let metadata = file
        .symlink_metadata()
        .with_context(|| format!("stat secret file {key:?}"))?;
    ensure!(
        metadata.is_file(),
        "secret {key:?} requires an ordinary nonsymlink file"
    );
    config.mounts.push(Mount {
        source: file.clone(),
        target: target(key),
        read_only: true,
        staged: false,
        volume: None,
    });
    // Persist the file-only constraint across launches, including one-off jobs.
    config
        .labels
        .insert(format!("{FILE_LABEL}{key}"), "true".into());
    Ok(())
}

pub(in crate::docker) fn requires_file(config: &Create, mount: &Mount) -> bool {
    mount.target.parent() == Some(Path::new("/run/secrets"))
        && mount
            .target
            .file_name()
            .and_then(|k| k.to_str())
            .is_some_and(|key| config.labels.contains_key(&format!("{FILE_LABEL}{key}")))
}
