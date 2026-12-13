use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;
use std::fmt::Write;
use variant1_kernel_supervisor::bridge::canonicalize;

pub(super) fn text(v: &Value) -> Result<String> {
    let s = match v {
        Value::Null => String::new(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    ensure!(
        s.chars().count() <= 2_000_000,
        "artifact text exceeds bound"
    );
    Ok(s)
}

pub(super) fn list(v: &Value) -> Result<&[Value]> {
    if v.is_null() {
        return Ok(&[]);
    }
    v.as_array().map(Vec::as_slice).context("expected an array")
}

fn csv(spec: &Value, delimiter: char, cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let rows = list(&spec["rows"])?;
    ensure!(rows.len() <= 50_000, "row count exceeds bound");
    let mut output = String::from('\u{feff}');
    let mut cells = 0;
    for row in rows {
        ensure!(!cancelled(), "artifact publication cancelled");
        let values = row
            .as_array()
            .map_or_else(|| std::slice::from_ref(row), Vec::as_slice);
        cells += values.len();
        ensure!(cells <= 500_000, "cell count exceeds bound");
        for (i, item) in values.iter().enumerate() {
            if i > 0 {
                output.push(delimiter);
            }
            let value = text(item)?;
            if value.contains([delimiter, '\n', '"']) || (values.len() == 1 && value.is_empty()) {
                output.push('"');
                output.push_str(&value.replace('"', "\"\""));
                output.push('"');
            } else {
                output.push_str(&value);
            }
        }
        output.push('\n');
    }
    Ok(output.into_bytes())
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn latex(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str(r"\textbackslash{}"),
            '~' => out.push_str(r"\textasciitilde{}"),
            '^' => out.push_str(r"\textasciicircum{}"),
            '{' | '}' | '$' | '&' | '#' | '_' | '%' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

pub(super) fn image(block: &Value) -> Result<(&str, &str)> {
    ensure!(block["path"].is_null(), "image source is not frozen");
    let data = block["data_base64"]
        .as_str()
        .context("missing embedded image")?;
    ensure!(
        !data.is_empty() && data.len() <= 16 * 1024 * 1024,
        "invalid image size"
    );
    let bytes = STANDARD.decode(data)?;
    let mime = match image::guess_format(&bytes)? {
        image::ImageFormat::Jpeg => "image/jpeg",
        image::ImageFormat::Png => "image/png",
        _ => bail!("invalid embedded image format"),
    };
    if let Some(expected) = block["mime_type"].as_str() {
        ensure!(
            expected.eq_ignore_ascii_case(mime),
            "image media type mismatch"
        );
    }
    Ok((mime, data))
}

pub(super) fn blocks(spec: &Value) -> Result<&[Value]> {
    let blocks = list(&spec["blocks"])?;
    ensure!(blocks.len() <= 2_000, "too many artifact blocks");
    for block in blocks {
        ensure!(block.is_object(), "expected an artifact block");
        ensure!(
            matches!(
                block["type"].as_str().unwrap_or("paragraph"),
                "paragraph"
                    | "heading"
                    | "bullets"
                    | "table"
                    | "code"
                    | "quote"
                    | "page_break"
                    | "image"
            ),
            "unsupported artifact block type"
        );
    }
    Ok(blocks)
}

fn table(block: &Value, format: &str, out: &mut String) -> Result<()> {
    let rows: Vec<_> = list(&block["rows"])?
        .iter()
        .take(50_000)
        .filter_map(Value::as_array)
        .collect();
    let Some(width) = rows.iter().map(|r| r.len()).max() else {
        return Ok(());
    };
    ensure!(
        width.saturating_mul(rows.len()) <= 500_000,
        "padded table exceeds cell bound"
    );
    match format {
        "html" => out.push_str("<table><thead><tr>"),
        "latex" => writeln!(out, "\\begin{{longtable}}{{{}}}", "l".repeat(width))?,
        _ => (),
    }
    for (i, row) in rows.iter().enumerate() {
        let mut values = row.iter().map(text).collect::<Result<Vec<_>>>()?;
        match format {
            "html" => {
                if i != 0 {
                    out.push_str("<tr>");
                }
                let tag = if i == 0 { "th" } else { "td" };
                for value in values {
                    write!(out, "<{tag}>{}</{tag}>", html(&value))?;
                }
                out.push_str("</tr>");
                if i == 0 {
                    out.push_str("</thead><tbody>");
                }
            }
            "latex" => {
                values.resize(width, String::new());
                let row = values
                    .iter()
                    .map(|v| latex(v))
                    .collect::<Vec<_>>()
                    .join(" & ");
                writeln!(out, r"{row} \\")?;
                if i == 0 {
                    writeln!(out, r"\midrule")?;
                }
            }
            _ => {
                values.resize(width, String::new());
                writeln!(out, "| {} |", values.join(" | "))?;
                if i == 0 {
                    writeln!(out, "| {} |", vec!["---"; width].join(" | "))?;
                }
            }
        }
    }
    out.push_str(match format {
        "html" => "</tbody></table>",
        "latex" => "\\end{longtable}\n",
        _ => "\n",
    });
    Ok(())
}

const HTML_STYLE:&str="</title><style>body{font:16px/1.5 system-ui;max-width:960px;margin:40px auto;padding:0 24px}table{border-collapse:collapse;width:100%}th,td{border:1px solid #bbb;padding:6px;text-align:left}pre{white-space:pre-wrap;background:#f3f3f3;padding:12px}</style></head><body>";
const TEX_HEADER: &str = r"\documentclass[11pt]{article}
\usepackage[margin=1in]{geometry}
\usepackage[T1]{fontenc}
\usepackage{hyperref}
\usepackage{booktabs}
\usepackage{longtable}
\begin{document}
";

pub(super) fn build(spec: &Value, format: &str, cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let blocks = blocks(spec)?;
    for block in blocks {
        if block["type"] == "image" {
            ensure!(
                matches!(format, "md" | "html" | "json"),
                "format cannot render images"
            );
            image(block)?;
        }
    }
    match format {
        "json" => {
            let mut clean = spec.clone();
            canonicalize(&mut clean)?;
            return Ok(serde_json::to_vec_pretty(&clean)?);
        }
        "csv" | "tsv" => return csv(spec, if format == "csv" { ',' } else { '\t' }, cancelled),
        "html" | "md" | "latex" => (),
        _ => bail!("unknown text format"),
    }
    let title = text(&spec["title"])?;
    let title = title.trim();
    let mut out = String::new();
    if format == "html" {
        let name = if title.is_empty() {
            "VARIANT-1 artifact"
        } else {
            title
        };
        write!(
            out,
            r#"<!doctype html><html><head><meta charset="utf-8"><title>{}{HTML_STYLE}"#,
            html(name)
        )?;
        if !title.is_empty() {
            write!(out, "<h1>{}</h1>", html(title))?;
        }
    } else if format == "latex" {
        out.push_str(TEX_HEADER);
        if !title.is_empty() {
            writeln!(out, "\\title{{{}}}\n\\maketitle", latex(title))?;
        }
    } else if !title.is_empty() {
        writeln!(out, "# {title}\n")?;
    }
    for block in blocks {
        ensure!(!cancelled(), "artifact publication cancelled");
        let kind = block["type"].as_str().unwrap_or("paragraph");
        let value = text(&block["text"])?;
        match kind {
            "heading" => {
                let level = block["level"]
                    .as_i64()
                    .filter(|n| *n != 0)
                    .unwrap_or(2)
                    .clamp(1, 6) as usize;
                match format {
                    "html" => write!(out, "<h{level}>{}</h{level}>", html(&value))?,
                    "latex" => {
                        let command = [
                            "section",
                            "subsection",
                            "subsubsection",
                            "paragraph",
                            "subparagraph",
                            "subparagraph",
                        ][level - 1];
                        writeln!(out, "\\{command}{{{}}}", latex(&value))?;
                    }
                    _ => writeln!(out, "{} {}\n", "#".repeat(level), value.trim())?,
                }
            }
            "bullets" => {
                out.push_str(match format {
                    "html" => "<ul>",
                    "latex" => "\\begin{itemize}\n",
                    _ => "",
                });
                for item in list(&block["items"])?.iter().take(10_000) {
                    let value = text(item)?;
                    match format {
                        "html" => write!(out, "<li>{}</li>", html(&value))?,
                        "latex" => writeln!(out, "\\item {}", latex(&value))?,
                        _ => writeln!(out, "- {value}")?,
                    }
                }
                out.push_str(match format {
                    "html" => "</ul>",
                    "latex" => "\\end{itemize}\n",
                    _ => "\n",
                });
            }
            "table" => table(block, format, &mut out)?,
            "code" => match format {
                "html" => write!(out, "<pre><code>{}</code></pre>", html(&value))?,
                "latex" => {
                    ensure!(
                        !value.contains(r"\end{verbatim}"),
                        "embedded verbatim terminator in code"
                    );
                    writeln!(out, "\\begin{{verbatim}}\n{value}\n\\end{{verbatim}}")?;
                }
                _ => {
                    let lang: String = block["language"]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || "_+-".contains(*c))
                        .collect();
                    writeln!(out, "```{lang}\n{value}\n```\n")?;
                }
            },
            "quote" => match format {
                "html" => write!(out, "<blockquote>{}</blockquote>", html(&value))?,
                "latex" => writeln!(out, "\\begin{{quote}}\n{}\n\\end{{quote}}", latex(&value))?,
                _ => {
                    for line in value.lines() {
                        writeln!(out, "> {line}")?;
                    }
                    out.push('\n');
                }
            },
            "image" => {
                let (mime, encoded) = image(block)?;
                let alt = text(&block["alt"])?;
                if format == "html" {
                    write!(
                        out,
                        r#"<figure><img src="data:{mime};base64,{encoded}" alt="{}" style="max-width:100%"></figure>"#,
                        html(&alt)
                    )?;
                } else {
                    writeln!(
                        out,
                        "![{}](data:{mime};base64,{encoded})\n",
                        alt.replace(']', "\\]")
                    )?;
                }
            }
            "page_break" => out.push_str(match format {
                "html" => r#"<div style="break-after:page"></div>"#,
                "latex" => "\\newpage\n",
                _ => "---\n\n",
            }),
            _ => match format {
                "html" => write!(out, "<p>{}</p>", html(&value))?,
                "latex" => writeln!(out, "{}\n", latex(&value))?,
                _ => writeln!(out, "{value}\n")?,
            },
        }
        ensure!(out.len() <= 128 * 1024 * 1024, "render exceeds size limit");
    }
    match format {
        "html" => out.push_str("</body></html>"),
        "latex" => out.push_str("\\end{document}\n"),
        _ => {
            out.truncate(out.trim_end().len());
            out.push('\n');
        }
    }
    Ok(out.into_bytes())
}
