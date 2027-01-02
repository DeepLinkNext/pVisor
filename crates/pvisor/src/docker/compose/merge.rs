//! Combine explicitly ordered files after per-file YAML merges and interpolation.
use super::*;
use serde_yaml::{Mapping, Value};

pub(super) fn read(path: &Path) -> anyhow::Result<Value> {
    let mut value: Value = serde_yaml::from_str(&fs::read_to_string(path)?)?;
    ensure!(value.is_mapping(), "expected a Compose mapping");
    value.apply_merge().context("invalid Compose YAML merge")?;
    strip_extensions(&mut value);
    Ok(value)
}

pub(super) fn overlay(base: &mut Value, mut next: Value) -> anyhow::Result<()> {
    normalize(base)?;
    normalize(&mut next)?;
    merge(base, next, &mut Vec::new())
}

// Normalize short forms only when merging. A single document keeps its original
// shape and the normal deserializers still validate the effective configuration.
fn normalize(document: &mut Value) -> anyhow::Result<()> {
    let Some(services) = document.get_mut("services").and_then(Value::as_mapping_mut) else {
        return Ok(());
    };
    for service in services.values_mut() {
        if let Some(build) = service.get_mut("build") {
            if build.is_string() {
                *build = Value::Mapping(Mapping::from_iter([(
                    Value::from("context"),
                    std::mem::take(build),
                )]));
            }
            for key in ["args", "labels"] {
                map_pairs(build, key)?;
            }
        }
        for key in ["environment", "labels", "sysctls"] {
            map_pairs(service, key)?;
        }
        if let Some(file) = service.get_mut("env_file").filter(|v| v.is_string()) {
            *file = Value::Sequence(vec![std::mem::take(file)]);
        }
        for key in ["depends_on", "networks"] {
            if let Some(list) = service.get_mut(key).filter(|v| v.is_sequence()) {
                let mut map = Mapping::new();
                for name in Vec::<String>::deserialize(std::mem::take(list))? {
                    let item = if key == "networks" {
                        Value::Null
                    } else {
                        Value::Mapping(Mapping::new())
                    };
                    ensure!(
                        map.insert(name.into(), item).is_none(),
                        "duplicate {key} entry"
                    );
                }
                *list = Value::Mapping(map);
            }
        }
    }
    Ok(())
}

fn map_pairs(parent: &mut Value, key: &str) -> anyhow::Result<()> {
    if let Some(list) = parent.get_mut(key).filter(|v| v.is_sequence()) {
        *list = serde_yaml::to_value(pairs(std::mem::take(list))?)?;
    }
    Ok(())
}

fn merge(base: &mut Value, next: Value, path: &mut Vec<String>) -> anyhow::Result<()> {
    if let Value::Mapping(update) = next {
        if let Some(map) = base.as_mapping_mut() {
            for (key, value) in update {
                let name = key.as_str().context("Compose keys must be strings")?;
                if let Some(prior) = map.get_mut(&key) {
                    path.push(name.to_owned());
                    merge(prior, value, path)?;
                    path.pop();
                } else {
                    map.insert(key, value);
                }
            }
        } else {
            *base = Value::Mapping(update);
        }
        return Ok(());
    }
    let field = path.last().map_or("", String::as_str);
    let service = path.len() == 3 && path[0] == "services";
    let replace = service && matches!(field, "command" | "entrypoint")
        || path.len() == 4 && path[0] == "services" && path[2] == "healthcheck" && field == "test";
    if !replace && let (Value::Sequence(old), Value::Sequence(new)) = (&mut *base, &next) {
        if service && matches!(field, "volumes" | "ports" | "secrets")
            || path.len() == 4 && path[0] == "services" && path[2] == "build" && field == "secrets"
        {
            let mut positions = BTreeMap::new();
            for (i, item) in old.iter().enumerate() {
                positions.insert(resource_key(field, item)?, i);
            }
            for item in new {
                let key = resource_key(field, item)?;
                if let Some(&i) = positions.get(&key) {
                    old[i] = item.clone();
                } else {
                    positions.insert(key, old.len());
                    old.push(item.clone());
                }
            }
        } else {
            for item in new {
                if field == "env_file" || !old.contains(item) {
                    old.push(item.clone());
                }
            }
        }
    } else {
        *base = next;
    }
    Ok(())
}

fn resource_key(field: &str, value: &Value) -> anyhow::Result<String> {
    match field {
        "volumes" => Ok(Volume::try_from(value.clone())?
            .target
            .to_string_lossy()
            .into_owned()),
        "ports" => {
            let p = values::port(value.clone())?.value();
            Ok(format!(
                "{}:{}:{}/{}",
                p.address, p.host, p.guest, p.protocol
            ))
        }
        _ => Ok(value
            .as_str()
            .or_else(|| value.get("target")?.as_str())
            .or_else(|| value.get("source")?.as_str())
            .context("invalid secret grant")?
            .into()),
    }
}
