use anyhow::{Context, ensure};
use serde_json::Value;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

enum Part {
    Text(String),
    Label(String),
    Field { path: Vec<String>, render: Render },
}

enum Render {
    Plain,
    Json,
    Len,
    Join(String),
}

fn field_and_string(value: &str) -> anyhow::Result<(&str, String)> {
    let (field, argument) = value
        .trim()
        .split_once(char::is_whitespace)
        .context("expected a field and a quoted string")?;
    Ok((
        field,
        serde_json::from_str(argument.trim()).context("expected a quoted string")?,
    ))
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
                    render: Render::Json,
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
            if let Some(key) = expression.strip_prefix(".Label ") {
                parts.push(Part::Label(serde_json::from_str(key.trim())?));
                rest = next;
                continue;
            }
            let (render, expression) = if let Some(args) = expression.strip_prefix("join ") {
                let (field, separator) = field_and_string(args)?;
                (Render::Join(separator), field)
            } else if let Some(field) = expression.strip_prefix("len ") {
                (Render::Len, field.trim())
            } else {
                expression
                    .strip_prefix("json ")
                    .map_or((Render::Plain, expression), |s| (Render::Json, s.trim()))
            };
            let (field, index) = if let Some(args) = expression.strip_prefix("index ") {
                let (field, key) = field_and_string(args)?;
                (field, Some(key))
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
            parts.push(Part::Field { path, render });
            rest = next;
        }
        ensure!(!rest.contains("}}"), "unexpected closing format delimiter");
        parts.push(Part::Text(rest.replace("\\t", "\t").replace("\\n", "\n")));
        Ok(Self { parts, table })
    }

    pub(super) fn render(&self, row: &Value) -> anyhow::Result<String> {
        self.render_with_labels(row, None)
    }

    pub(super) fn render_with_labels(
        &self,
        row: &Value,
        labels: Option<&Value>,
    ) -> anyhow::Result<String> {
        let mut output = String::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => output.push_str(text),
                Part::Label(key) => {
                    let labels = labels.context(".Label requires a container list")?;
                    output.push_str(labels[key].as_str().unwrap_or_default());
                }
                Part::Field { path, render } => {
                    let mut value = row;
                    for (index, key) in path.iter().enumerate() {
                        value = value
                            .get(key)
                            .or_else(|| {
                                if index == 0 && key == "ID" {
                                    value.get("Id")
                                } else {
                                    None
                                }
                            })
                            .with_context(|| format!("unknown format field: {key}"))?;
                    }
                    match (render, value) {
                        (Render::Plain, Value::String(text)) => output.push_str(text),
                        (Render::Plain | Render::Json, _) => {
                            output.push_str(&serde_json::to_string(value)?)
                        }
                        (Render::Len, _) => {
                            let len = match value {
                                Value::String(s) => s.len(),
                                Value::Array(a) => a.len(),
                                Value::Object(o) => o.len(),
                                _ => anyhow::bail!("len requires a string, list or map"),
                            };
                            output.push_str(&len.to_string());
                        }
                        (Render::Join(separator), _) => {
                            let values = value
                                .as_array()
                                .context("join requires a list of strings")?;
                            for (i, v) in values.iter().enumerate() {
                                if i > 0 {
                                    output.push_str(separator);
                                }
                                output.push_str(
                                    v.as_str().context("join requires a list of strings")?,
                                );
                            }
                        }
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
                    Part::Label(key) => key.to_ascii_uppercase(),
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
    fn list_functions_preserve_literals_and_reject_incompatible_fields() {
        let row = json!({"Args":["a b", "", "c"], "Empty":[], "Id":"abc", "Number":1});
        let format =
            Format::parse(r#"{{.ID}}:{{len .Args}}:{{join .Args ","}}:{{len .Empty}}"#).unwrap();
        assert_eq!(format.render(&row).unwrap(), "abc:3:a b,,c:0");
        let labels = json!({"key.with.dots":"value,with=syntax"});
        let label = Format::parse(r#"{{.Label "key.with.dots"}}:{{.Label "absent"}}"#).unwrap();
        assert_eq!(
            label.render_with_labels(&row, Some(&labels)).unwrap(),
            "value,with=syntax:"
        );
        for bad in [
            "{{join .Args}}",
            "{{join .Args :}}",
            "{{len .Number}}",
            "{{join .Id \" \"}}",
        ] {
            assert!(
                Format::parse(bad).and_then(|f| f.render(&row)).is_err(),
                "{bad}"
            );
        }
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
