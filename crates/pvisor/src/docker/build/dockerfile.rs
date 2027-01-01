use anyhow::{Context, bail, ensure};
use pvisor_init::api::GuestSignal;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(super) struct Instruction {
    pub line: usize,
    pub name: String,
    pub value: String,
}

pub(super) struct Recipe {
    pub globals: BTreeMap<String, String>,
    pub stages: Vec<Stage>,
    pub local_sources: Vec<(usize, String)>,
}

pub(super) struct Stage {
    pub from: Instruction,
    pub base: String,
    pub name: String,
    pub steps: Vec<Instruction>,
    pub needed: bool,
    platform: Option<String>,
    dependencies: Vec<usize>,
    dynamic_source: bool,
    local_sources: Vec<(usize, String)>,
}

impl Instruction {
    fn check_syntax(&self) -> anyhow::Result<()> {
        let value = self.value.as_str();
        let literal = !value.contains('$');
        match self.name.as_str() {
            "ARG" => {
                let (key, default) = value.split_once('=').unwrap_or((value, ""));
                ensure!(valid_variable(key), "invalid ARG name");
                expanded_words(default, &BTreeMap::new())?;
            }
            "SHELL" if !value.starts_with('[') => bail!("SHELL requires a JSON string array"),
            "RUN" | "CMD" | "ENTRYPOINT" | "SHELL" if value.starts_with('[') => {
                let argv = words(value)?;
                ensure!(
                    !matches!(self.name.as_str(), "SHELL" | "RUN") || !argv.is_empty(),
                    "empty command array"
                );
            }
            "HEALTHCHECK" => {
                super::health_declaration(value)?;
            }
            "ENV" if literal => {
                assignments(value, &BTreeMap::new())?;
            }
            "EXPOSE" if literal => {
                exposed_ports(value, &BTreeMap::new())?;
            }
            "STOPSIGNAL" if literal => {
                value.parse_signal()?;
            }
            "ENV" | "LABEL" | "USER" | "WORKDIR" | "VOLUME" => {
                let parts = expanded_words(value, &BTreeMap::new())?;
                if self.name == "LABEL" && literal {
                    ensure!(
                        parts.iter().all(|p| p.contains('=')),
                        "LABEL requires key=value"
                    );
                }
                if self.name == "VOLUME" && literal {
                    ensure!(
                        parts.iter().all(|p| std::path::Path::new(p).is_absolute()),
                        "VOLUME requires absolute paths"
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn apply_arg(
        &self,
        scope: &mut BTreeMap<String, String>,
        supplied: &BTreeMap<String, String>,
        globals: &BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let (key, default) = self
            .value
            .split_once('=')
            .map_or((self.value.as_str(), None), |(key, value)| {
                (key, Some(value))
            });
        let value = if let Some(value) = supplied.get(key) {
            Some(value.clone())
        } else if let Some(default) = default {
            Some(expanded_words(default, scope)?.join(" "))
        } else {
            globals.get(key).cloned()
        };
        if let Some(value) = value {
            scope.insert(key.into(), value);
        }
        Ok(())
    }
}

pub(super) fn stage_index<'a>(
    mut names: impl ExactSizeIterator<Item = &'a str>,
    name: &str,
) -> Option<usize> {
    name.parse::<usize>()
        .ok()
        .filter(|index| *index < names.len())
        .or_else(|| names.position(|candidate| candidate.eq_ignore_ascii_case(name)))
}

// Stage-local ARGs never affect FROM. Stop resolving bases at the requested target.
pub(super) fn plan(
    instructions: Vec<Instruction>,
    supplied: &BTreeMap<String, String>,
    target: Option<&str>,
) -> anyhow::Result<Recipe> {
    let native = super::native_platform();
    let mut globals = BTreeMap::from([
        ("TARGETPLATFORM".into(), native.clone()),
        ("BUILDPLATFORM".into(), native.clone()),
        (
            "TARGETARCH".into(),
            native.strip_prefix("linux/").unwrap().into(),
        ),
        ("TARGETOS".into(), "linux".into()),
    ]);
    let mut stages = Vec::<Stage>::new();
    let mut selected = false;
    for instruction in instructions {
        let line = instruction.line;
        if selected && instruction.name == "FROM" {
            break;
        }
        instruction
            .check_syntax()
            .with_context(|| format!("Dockerfile line {line} ({})", instruction.name))?;
        if instruction.name == "FROM" {
            let mut from = words(&expand(&instruction.value, &globals)?)
                .with_context(|| format!("Dockerfile line {line} (FROM)"))?;
            let platform = from
                .first()
                .and_then(|word| word.strip_prefix("--platform="))
                .map(str::to_owned);
            if platform.is_some() {
                from.remove(0);
            }
            ensure!(
                (from.len() == 1 || from.len() == 3 && from[1].eq_ignore_ascii_case("AS"))
                    && !from[0].is_empty()
                    && !from[0].starts_with("--"),
                "Dockerfile line {line}: expected FROM image [AS stage]"
            );
            let name = from
                .get(2)
                .cloned()
                .unwrap_or_else(|| stages.len().to_string());
            ensure!(
                !name.is_empty()
                    && !stages
                        .iter()
                        .any(|stage| stage.name.eq_ignore_ascii_case(&name)),
                "Dockerfile line {line}: empty or duplicate stage name {name:?}"
            );
            selected = target.is_some_and(|target| {
                name.eq_ignore_ascii_case(target)
                    || target.parse::<usize>().ok() == Some(stages.len())
            });
            let base = from.remove(0);
            let parent = stage_index(stages.iter().map(|s| s.name.as_str()), &base);
            stages.push(Stage {
                from: instruction,
                base,
                name,
                steps: vec![],
                needed: false,
                platform,
                dependencies: parent.into_iter().collect(),
                dynamic_source: false,
                local_sources: vec![],
            });
        } else if let Some((stage, completed)) = stages.split_last_mut() {
            if instruction.name == "COPY" {
                let copy = super::copy_arguments(&instruction.value, None)
                    .with_context(|| format!("Dockerfile line {line} (COPY)"))?;
                if let Some(from) = copy.from {
                    if from.contains('$') {
                        // An image ENV or a preceding ARG may choose any completed stage.
                        stage.dynamic_source = true;
                    } else {
                        let index = stage_index(completed.iter().map(|s| s.name.as_str()), &from)
                            .with_context(|| format!("Dockerfile line {line}: COPY --from={from} must name a completed stage"))?;
                        stage.dependencies.push(index);
                    }
                } else {
                    stage
                        .local_sources
                        .extend(copy.paths.into_iter().map(|path| (line, path)));
                }
            }
            stage.steps.push(instruction);
        } else {
            ensure!(
                instruction.name == "ARG",
                "Dockerfile line {line}: only ARG may precede FROM"
            );
            instruction
                .apply_arg(&mut globals, supplied, &BTreeMap::new())
                .with_context(|| format!("Dockerfile line {line} (ARG)"))?;
        }
    }
    if let Some(target) = target
        && !selected
    {
        bail!(
            "unknown target stage {target:?}; available stages: {}",
            stages
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    // All edges point backwards. Preserve original positions for numeric references.
    stages
        .last_mut()
        .context("Dockerfile requires FROM")?
        .needed = true;
    for index in (0..stages.len()).rev() {
        let (earlier, current) = stages.split_at_mut(index);
        let stage = &current[0];
        if stage.needed {
            if let Some(platform) = &stage.platform {
                super::require_native_platform(platform)
                    .with_context(|| format!("Dockerfile line {} (FROM)", stage.from.line))?;
            }
            if stage.dynamic_source {
                for dependency in earlier {
                    dependency.needed = true;
                }
            } else {
                for &dependency in &stage.dependencies {
                    earlier[dependency].needed = true;
                }
            }
        }
    }
    let local_sources = stages
        .iter_mut()
        .filter(|stage| stage.needed)
        .flat_map(|stage| std::mem::take(&mut stage.local_sources))
        .collect();
    Ok(Recipe {
        globals,
        stages,
        local_sources,
    })
}

pub(super) fn parse(text: &str) -> anyhow::Result<Vec<Instruction>> {
    ensure!(!text.contains('\0'), "Dockerfile contains NUL");
    let mut result = Vec::new();
    let mut pending = String::new();
    let mut start = 0;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            ensure!(
                !line.starts_with("# escape=") || line == "# escape=\\",
                "only backslash Dockerfile escape is supported"
            );
            continue;
        }
        if pending.is_empty() {
            start = index + 1;
        }
        let continued = line.ends_with('\\');
        pending.push_str(if continued {
            &line[..line.len() - 1]
        } else {
            line
        });
        if continued {
            pending.push(' ');
            continue;
        }
        let (name, value) = pending.split_once(char::is_whitespace).with_context(|| {
            format!("Dockerfile line {start}: instruction requires an argument")
        })?;
        let name = name.to_ascii_uppercase();
        ensure!(
            matches!(
                name.as_str(),
                "FROM"
                    | "RUN"
                    | "COPY"
                    | "ARG"
                    | "ENV"
                    | "WORKDIR"
                    | "USER"
                    | "CMD"
                    | "ENTRYPOINT"
                    | "SHELL"
                    | "LABEL"
                    | "EXPOSE"
                    | "VOLUME"
                    | "STOPSIGNAL"
                    | "HEALTHCHECK"
            ),
            "Dockerfile line {start}: unsupported instruction {name}"
        );
        let value = value.trim().to_owned();
        ensure!(
            !value.is_empty() && !value.contains("<<"),
            "Dockerfile line {start}: empty argument or unsupported heredoc"
        );
        ensure!(
            name != "RUN" || !value.starts_with("--"),
            "Dockerfile line {start}: RUN flags/mounts are not supported"
        );
        result.push(Instruction {
            line: start,
            name,
            value,
        });
        pending.clear();
    }
    ensure!(
        pending.is_empty(),
        "Dockerfile line {start}: unterminated Dockerfile continuation"
    );
    ensure!(
        result.iter().any(|i| i.name == "FROM"),
        "Dockerfile requires FROM"
    );
    Ok(result)
}

// Tokenize Dockerfile arguments, not shell commands. RUN shell text stays intact.
pub(super) fn words(value: &str) -> anyhow::Result<Vec<String>> {
    lex(value, false)
}

pub(super) fn exposed_ports(
    value: &str,
    env: &BTreeMap<String, String>,
) -> anyhow::Result<Vec<String>> {
    words(&expand(value, env)?)?
        .into_iter()
        .map(|port| {
            let (number, proto) = port.split_once('/').unwrap_or((&port, "tcp"));
            ensure!(
                number.parse::<u16>().is_ok_and(|p| p > 0) && matches!(proto, "tcp" | "udp"),
                "invalid EXPOSE port"
            );
            Ok(format!("{number}/{proto}"))
        })
        .collect()
}

pub(super) fn expanded_words(
    value: &str,
    env: &BTreeMap<String, String>,
) -> anyhow::Result<Vec<String>> {
    lex(value, true)?
        .into_iter()
        .map(|v| expand(&v, env))
        .collect()
}

fn lex(value: &str, protect_literals: bool) -> anyhow::Result<Vec<String>> {
    if value.trim_start().starts_with('[') {
        return serde_json::from_str(value).context("invalid Dockerfile JSON string array");
    }
    let mut result = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escape = false;
    let mut active = false;
    for c in value.chars() {
        if escape {
            if protect_literals && (c == '$' || c == '\\') {
                word.push('\\');
            }
            word.push(c);
            escape = false;
            active = true;
            continue;
        }
        if c == '\\' && quote != Some('\'') {
            escape = true;
            active = true;
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                if protect_literals && q == '\'' && (c == '$' || c == '\\') {
                    word.push('\\');
                }
                word.push(c);
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            active = true;
        } else if c.is_whitespace() {
            if active {
                result.push(std::mem::take(&mut word));
                active = false;
            }
        } else {
            word.push(c);
            active = true;
        }
    }
    ensure!(
        !escape && quote.is_none(),
        "unterminated Dockerfile quoting"
    );
    if active {
        result.push(word);
    }
    Ok(result)
}

pub(super) fn expand(value: &str, env: &BTreeMap<String, String>) -> anyhow::Result<String> {
    let mut out = String::new();
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(c) = chars.next() {
                out.push(c);
            } else {
                out.push('\\');
            }
            continue;
        }
        if c != '$' {
            out.push(c);
            continue;
        }
        let mut name = String::new();
        if chars.peek() == Some(&'{') {
            chars.next();
            loop {
                match chars.next() {
                    Some('}') => break,
                    Some(c) => name.push(c),
                    None => bail!("unterminated variable expansion"),
                }
            }
            ensure!(
                name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "extended variable substitution is unsupported: ${{{name}}}"
            );
        } else {
            while chars
                .peek()
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                name.push(chars.next().unwrap());
            }
        }
        if name.is_empty() {
            out.push('$');
        } else {
            out.push_str(env.get(&name).map(String::as_str).unwrap_or(""));
        }
    }
    Ok(out)
}

pub(super) fn assignments(
    value: &str,
    env: &BTreeMap<String, String>,
) -> anyhow::Result<Vec<(String, String)>> {
    let parts = expanded_words(value, env)?;
    ensure!(!parts.is_empty(), "missing assignment");
    let pairs = if parts[0].contains('=') {
        parts
            .iter()
            .map(|p| {
                p.split_once('=')
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .context("expected NAME=value")
            })
            .collect::<anyhow::Result<Vec<_>>>()?
    } else {
        ensure!(parts.len() >= 2, "expected NAME value");
        vec![(parts[0].clone(), parts[1..].join(" "))]
    };
    ensure!(
        pairs.iter().all(|(k, _)| valid_variable(k)),
        "invalid variable/label name"
    );
    Ok(pairs)
}

pub(super) fn valid_variable(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .enumerate()
            .all(|(i, c)| c == '_' || c.is_ascii_alphabetic() || i > 0 && c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_continuations_and_literal_json_without_shell_execution() {
        let p=parse("ARG BASE=alpine\nFROM $BASE AS build\nRUN echo x \\\n&& echo y\nCOPY [\"a b\",\"/out/\"]\n").unwrap();
        assert_eq!(p[2].value, "echo x  && echo y");
        assert_eq!(words(&p[3].value).unwrap(), ["a b", "/out/"]);
        assert!(parse("FROM scratch\nRUN --mount=type=secret x").is_err());
        assert!(words("\"unterminated").is_err());
        assert!(expand("${X:-fallback}", &BTreeMap::new()).is_err());
        assert_eq!(
            expand("$X/${Y}", &BTreeMap::from([("X".into(), "a".into())])).unwrap(),
            "a/"
        );
    }
}
