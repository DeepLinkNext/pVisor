use anyhow::{Context, ensure};
use serde_json::Value;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

enum Part {
    Text(String),
    Field { path: Vec<String>, json: bool },
}

pub(super) struct Format {
    parts: Vec<Part>,
    table: bool,
}

impl Format {
    pub(super) fn parse(value: &str) -> anyhow::Result<Self> {
        if value == "json" {
            return Ok(Self {
                parts: vec![Part::Field {
                    path: vec![],
                    json: true,
                }],
                table: false,
            });
        }
        let (table, mut rest) = value
            .strip_prefix("table ")
            .map_or((false, value), |s| (true, s));
        let mut parts = vec![];
        while let Some((text, expression)) = rest.split_once("{{") {
            parts.push(Part::Text(text.replace("\\t", "\t").replace("\\n", "\n")));
            let (expression, next) = expression
                .split_once("}}")
                .context("unclosed format expression")?;
            let expression = expression.trim();
            let (as_json, expression) = expression
                .strip_prefix("json ")
                .map_or((false, expression), |s| (true, s.trim()));
            let (field, index) = if let Some(expression) = expression.strip_prefix("index ") {
                let (field, key) = expression
                    .trim()
                    .split_once(char::is_whitespace)
                    .context("index needs a field and quoted key")?;
                (
                    field,
                    Some(
                        serde_json::from_str::<String>(key.trim())
                            .context("index key must be a JSON string")?,
                    ),
                )
            } else {
                (expression, None)
            };
            ensure!(
                field.starts_with('.')
                    && field
                        .chars()
                        .all(|c| c == '.' || c == '_' || c.is_ascii_alphanumeric()),
                "unsupported format expression; use .Field, json .Field, or index .Field \"key\". Go template loops are not supported; for mounts use --format '{{{{json .Mounts}}}}'"
            );
            let mut path: Vec<_> = field
                .trim_start_matches('.')
                .split('.')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if let Some(key) = index {
                path.push(key);
            }
            parts.push(Part::Field {
                path,
                json: as_json,
            });
            rest = next;
        }
        ensure!(!rest.contains("}}"), "unexpected closing format delimiter");
        parts.push(Part::Text(rest.replace("\\t", "\t").replace("\\n", "\n")));
        Ok(Self { parts, table })
    }

    pub(super) fn render(&self, row: &Value) -> anyhow::Result<String> {
        let mut output = String::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => output.push_str(text),
                Part::Field {
                    path,
                    json: as_json,
                } => {
                    let mut value = row;
                    for key in path {
                        value = value
                            .get(key)
                            .with_context(|| format!("unknown format field: {key}"))?;
                    }
                    if !as_json && let Some(text) = value.as_str() {
                        output.push_str(text);
                    } else {
                        output.push_str(&serde_json::to_string(value)?);
                    }
                }
            }
        }
        Ok(output)
    }

    pub(super) fn header(&self) -> Option<String> {
        self.table.then(|| {
            self.parts
                .iter()
                .map(|part| match part {
                    Part::Text(text) => text.clone(),
                    Part::Field { path, .. } => path
                        .last()
                        .map(|s| s.to_ascii_uppercase())
                        .unwrap_or_default(),
                })
                .collect()
        })
    }
}

pub(super) fn write_table<const N: usize>(
    output: &mut impl Write,
    rows: &[[String; N]],
) -> io::Result<()> {
    let mut widths = [0; N];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width());
        }
    }
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            write!(output, "{cell}")?;
            if index + 1 < N {
                write!(
                    output,
                    "{:width$}",
                    "",
                    width = widths[index] - cell.width() + 2
                )?;
            }
        }
        writeln!(output)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn terminal_table_uses_display_width_without_tabs_or_trailing_padding() {
        let rows = [["NAME", "STATE"], ["两字", "up"], ["box", "stopped"]]
            .map(|row| row.map(str::to_owned));
        let mut output = Vec::new();
        write_table(&mut output, &rows).unwrap();
        assert_eq!(output, "NAME  STATE\n两字  up\nbox   stopped\n".as_bytes());
    }
    #[test]
    fn formatting_is_data_only_and_rejects_unsupported_expressions() {
        let row = json!({"State":{"ExitCode":23},"Config":{"Labels":{"app.role":"worker"}}});
        for (format, expected) in [
            ("{{.State.ExitCode}}", "23"),
            ("{{index .Config.Labels \"app.role\"}}", "worker"),
            ("{{json .Config.Labels}}", "{\"app.role\":\"worker\"}"),
        ] {
            assert_eq!(
                Format::parse(format).unwrap().render(&row).unwrap(),
                expected
            );
        }
        for format in ["{{", "{{range .}}", "{{printf \"%s\" .}}", "}}"] {
            assert!(Format::parse(format).is_err(), "{format}");
        }
    }
}
