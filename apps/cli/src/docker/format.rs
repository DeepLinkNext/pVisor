use anyhow::{Context, ensure};
use serde_json::Value;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

enum Part {
    Text(String),
    Label(String),
    Field { path: Path, render: Render },
    Range { path: Path, body: Vec<Part> },
}

enum Step {
    Key(String),
    Index(usize),
}

struct Path(Vec<Step>);

impl Path {
    fn parse(mut text: &str) -> anyhow::Result<Self> {
        let mut path = Self(Vec::new());
        path.expression(&mut text, 0)?;
        ensure!(
            text.trim().is_empty(),
            "unexpected text after format expression"
        );
        Ok(path)
    }

    // Flatten parenthesized lookups into a single data path, not executable templates.
    fn expression(&mut self, text: &mut &str, depth: usize) -> anyhow::Result<()> {
        ensure!(depth < 32, "format expression nested too deeply");
        let index = text.strip_prefix("index ");
        if let Some(rest) = index {
            *text = rest.trim_start();
        }
        if let Some(rest) = text.strip_prefix('(') {
            *text = rest.trim_start();
            self.expression(text, depth + 1)?;
            *text = text
                .trim_start()
                .strip_prefix(')')
                .context("missing ')' in format expression")?;
        } else {
            ensure!(
                text.starts_with('.'),
                "unsupported format expression; use .Field, json .Field, index, or range"
            );
        }
        while let Some(rest) = text.strip_prefix('.') {
            let len = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            *text = &rest[len..];
            if len == 0 {
                ensure!(
                    text.is_empty() || text.starts_with([')', ' ']),
                    "invalid format field"
                );
                break;
            }
            self.0.push(Step::Key(rest[..len].to_owned()));
        }
        if index.is_some() {
            let before = self.0.len();
            while text.starts_with(char::is_whitespace) {
                *text = text.trim_start();
                if text.is_empty() || text.starts_with(')') {
                    break;
                }
                if text.starts_with('"') {
                    let mut keys = serde_json::Deserializer::from_str(text).into_iter::<String>();
                    self.0
                        .push(Step::Key(keys.next().context("missing index key")??));
                    *text = &text[keys.byte_offset()..];
                } else {
                    let len = text.bytes().take_while(u8::is_ascii_digit).count();
                    self.0.push(Step::Index(
                        text[..len]
                            .parse()
                            .context("index requires a quoted key or nonnegative integer")?,
                    ));
                    *text = &text[len..];
                }
            }
            ensure!(self.0.len() > before, "missing index argument");
        }
        Ok(())
    }

    fn resolve<'a>(&self, mut value: &'a Value) -> anyhow::Result<&'a Value> {
        for (i, step) in self.0.iter().enumerate() {
            value = match step {
                Step::Key(key) => value
                    .get(key)
                    .or_else(|| {
                        if i == 0 && key == "ID" {
                            value.get("Id")
                        } else {
                            None
                        }
                    })
                    .with_context(|| format!("unknown format field: {key}"))?,
                Step::Index(n) => value
                    .as_array()
                    .context("integer index requires an array")?
                    .get(*n)
                    .with_context(|| format!("array index {n} out of range"))?,
            };
        }
        Ok(value)
    }

    fn header(&self) -> String {
        match self.0.last() {
            Some(Step::Key(key)) => key.to_ascii_uppercase(),
            Some(Step::Index(n)) => n.to_string(),
            None => String::new(),
        }
    }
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
                    path: Path(vec![]),
                    render: Render::Json,
                }],
                table: false,
            });
        }
        let (table, mut rest) = value
            .strip_prefix("table ")
            .map_or((false, value), |s| (true, s));
        let mut parts = vec![];
        let mut range = None;
        while let Some((text, expression)) = rest.split_once("{{") {
            ensure!(!text.contains("}}"), "unexpected closing format delimiter");
            parts.push(Part::Text(text.replace("\\t", "\t").replace("\\n", "\n")));
            let (expression, next) = expression
                .split_once("}}")
                .context("unclosed format expression")?;
            let expression = expression.trim();
            rest = next;
            if let Some(field) = expression.strip_prefix("range ") {
                ensure!(range.is_none(), "nested format ranges are not supported");
                range = Some((Path::parse(field.trim())?, std::mem::take(&mut parts)));
                continue;
            }
            if expression == "end" {
                let (path, mut outer) = range.take().context("unexpected format end")?;
                outer.push(Part::Range { path, body: parts });
                parts = outer;
                continue;
            }
            if let Some(key) = expression.strip_prefix(".Label ") {
                parts.push(Part::Label(serde_json::from_str(key.trim())?));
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
            let path = Path::parse(expression)?;
            parts.push(Part::Field { path, render });
        }
        ensure!(range.is_none(), "unclosed format range");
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
        Self::render_parts(&self.parts, row, labels, &mut output)?;
        Ok(output)
    }

    fn render_parts(
        parts: &[Part],
        row: &Value,
        labels: Option<&Value>,
        output: &mut String,
    ) -> anyhow::Result<()> {
        for part in parts {
            match part {
                Part::Text(text) => output.push_str(text),
                Part::Label(key) => {
                    let labels = labels.context(".Label requires a container list")?;
                    output.push_str(labels[key].as_str().unwrap_or_default());
                }
                Part::Range { path, body } => match path.resolve(row)? {
                    Value::Array(items) => {
                        for item in items {
                            Self::render_parts(body, item, None, output)?;
                        }
                    }
                    Value::Object(items) => {
                        let mut keys: Vec<_> = items.keys().collect();
                        keys.sort_unstable();
                        for key in keys {
                            Self::render_parts(body, &items[key], None, output)?;
                        }
                    }
                    Value::Null => {}
                    _ => anyhow::bail!("range requires an array or map"),
                },
                Part::Field { path, render } => {
                    let value = path.resolve(row)?;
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
        Ok(())
    }

    pub(super) fn header(&self) -> Option<String> {
        self.table.then(|| {
            self.parts
                .iter()
                .map(|part| match part {
                    Part::Text(text) => text.clone(),
                    Part::Label(key) => key.to_ascii_uppercase(),
                    Part::Field { path, .. } | Part::Range { path, .. } => path.header(),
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
    fn network_lookups_and_ranges_render_relative_to_the_current_item() {
        let row = json!({"NetworkSettings":{
            "Networks":{"dev-a":{"IPAddress":"172.17.0.2"},"dev-b":{"IPAddress":"172.18.0.2"}},
            "Ports":{"8000/tcp":[{"HostPort":"41002"}]}
        }, "Empty": [], "List":["x","y"]});
        for (template, expected) in [
            (
                "{{range .NetworkSettings.Networks}}{{.IPAddress}};{{end}}",
                "172.17.0.2;172.18.0.2;",
            ),
            (
                r#"{{(index .NetworkSettings.Networks "dev-a").IPAddress}}"#,
                "172.17.0.2",
            ),
            (
                r#"{{(index (index .NetworkSettings.Ports "8000/tcp") 0).HostPort}}"#,
                "41002",
            ),
            (
                r#"{{json (index .NetworkSettings.Ports "8000/tcp" 0)}}"#,
                r#"{"HostPort":"41002"}"#,
            ),
            (
                "a{{range .Empty}}missing{{end}}{{range .List}}{{.}}{{end}}b",
                "axyb",
            ),
        ] {
            assert_eq!(
                Format::parse(template).unwrap().render(&row).unwrap(),
                expected
            );
        }
        for bad in [
            "{{end}}",
            "{{range .List}}",
            "{{range .List}}{{range .}}{{end}}{{end}}",
            "{{index .List -1}}",
            "{{index .List 2}}",
            "{{(index .List 0}}",
            "{{index .List 0 garbage}}",
            "{{index .List \"0\"}}",
            "{{index .NetworkSettings.Ports \"missing\" 0}}",
        ] {
            assert!(
                Format::parse(bad).and_then(|f| f.render(&row)).is_err(),
                "{bad}"
            );
        }
        let deep = format!("{{{{{}.{} }}}}", "(".repeat(100), ")".repeat(100));
        assert!(Format::parse(&deep).is_err());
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
