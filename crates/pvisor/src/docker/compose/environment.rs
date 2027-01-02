//! Compose variable files and ordered service environment inputs.
use super::*;
use serde_yaml::Value;

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Value")]
pub(super) struct Files(Vec<EnvFile>);

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvFile {
    path: PathBuf,
    #[serde(default = "required", deserialize_with = "values::boolean")]
    required: bool,
    #[serde(default)]
    format: Format,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    #[default]
    #[serde(skip)]
    Compose,
    Raw,
}

fn required() -> bool {
    true
}

impl TryFrom<Value> for Files {
    type Error = anyhow::Error;

    fn try_from(value: Value) -> anyhow::Result<Self> {
        let entries = match value {
            Value::String(_) => vec![value],
            Value::Sequence(entries) => entries,
            _ => bail!("env_file requires a path or a list of paths and file definitions"),
        };
        let mut files = vec![];
        for entry in entries {
            let file = match entry {
                Value::String(path) => EnvFile {
                    path: path.into(),
                    required: true,
                    format: Format::Compose,
                },
                other => serde_yaml::from_value(other)?,
            };
            ensure!(
                !file.path.as_os_str().is_empty(),
                "env_file path cannot be empty"
            );
            files.push(file);
        }
        Ok(Self(files))
    }
}

impl Files {
    pub(super) fn resolve(
        self,
        base: &Path,
        values: &mut BTreeMap<String, String>,
        variables: &BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        for file in self.0 {
            let path = base.join(file.path);
            let text = match fs::read_to_string(&path) {
                Err(error) if !file.required && error.kind() == io::ErrorKind::NotFound => continue,
                result => result.with_context(|| format!("read {path:?}"))?,
            };
            parse(&text, values, variables, file.format)
                .with_context(|| format!("invalid {path:?}"))?;
        }
        Ok(())
    }
}

pub(super) fn read_environment(
    text: &str,
    values: &mut BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    parse(text, values, overrides, Format::Compose)
}

fn parse(
    text: &str,
    values: &mut BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
    format: Format,
) -> anyhow::Result<()> {
    let mut variables = values.clone();
    variables.extend(overrides.clone());
    for (index, line) in text.lines().enumerate() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (key, raw) = line
            .split_once('=')
            .map_or((line, None), |(k, v)| (k, Some(v)));
        let key = key.trim();
        ensure!(
            variable_name(key),
            "line {}: invalid env file name",
            index + 1
        );
        let value = match raw {
            None => match variables.get(key) {
                Some(value) => value.clone(),
                None => continue,
            },
            Some(raw) => match format {
                Format::Raw => raw.to_owned(),
                Format::Compose => decode(raw.trim(), &variables)
                    .with_context(|| format!("line {}: {key}", index + 1))?,
            },
        };
        ensure!(!value.contains('\0'), "environment contains NUL");
        if !overrides.contains_key(key) {
            variables.insert(key.into(), value.clone());
        }
        values.insert(key.into(), value);
    }
    Ok(())
}

fn decode(value: &str, variables: &BTreeMap<String, String>) -> anyhow::Result<String> {
    if value.starts_with(['\'', '"']) {
        let quote = value.as_bytes()[0];
        let mut escaped = false;
        for (i, &byte) in value.as_bytes().iter().enumerate().skip(1) {
            if !escaped && byte == quote {
                let rest = value[i + 1..].trim_start();
                ensure!(
                    rest.is_empty() || rest.starts_with('#'),
                    "unexpected text after quoted value"
                );
                if quote == b'\'' {
                    return Ok(value[1..i].replace("\\'", "'"));
                }
                let decoded: String = serde_json::from_str(&value[..=i])
                    .context("invalid double-quoted env value")?;
                return interpolate(&decoded, variables);
            }
            escaped = !escaped && byte == b'\\';
        }
        bail!("unterminated quoted value");
    }
    let text = value.split_once(" #").map_or(value, |(text, _)| text);
    interpolate(text.trim_end(), variables)
}
