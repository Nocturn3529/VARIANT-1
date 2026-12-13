use super::{array, escape, text, Package, Relations, MAX_CELLS, MAX_ROWS, R, S};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{collections::HashSet, fmt::Write};

const MAIN: &str = "xl/workbook.xml";

pub(super) fn render(package: &mut Package<'_>, spec: &Value) -> Result<&'static str> {
    let sheets = spec["sheets"]
        .as_array()
        .map_or_else(|| std::slice::from_ref(spec), Vec::as_slice);
    ensure!(
        (1..=200).contains(&sheets.len()),
        "workbook requires 1–200 sheets"
    );
    let mut links = Relations::default();
    links.link("styles", "styles.xml");
    package.xml("xl/styles.xml", "spreadsheetml.styles+xml", styles())?;
    let mut book = format!(
        r#"<workbook xmlns="{S}" xmlns:r="{R}"><bookViews><workbookView activeTab="0"/></bookViews><sheets>"#
    );
    let mut seen = HashSet::new();
    let mut remaining = MAX_CELLS;
    for (index, sheet) in sheets.iter().enumerate() {
        package.check()?;
        let n = index + 1;
        let name = if spec["sheets"].is_array() {
            text(&sheet["name"])?
        } else {
            "".into()
        };
        let title = sheet_name(&name, n, &mut seen);
        let part = format!("worksheets/sheet{n}.xml");
        let id = links.link("worksheet", &part);
        write!(
            book,
            r#"<sheet name="{}" sheetId="{n}" r:id="{id}"/>"#,
            escape(&title)?
        )?;
        let xml = worksheet(package, array(&sheet["rows"])?, &mut remaining)?;
        package.xml(&format!("xl/{part}"), "spreadsheetml.worksheet+xml", xml)?;
    }
    book.push_str(r#"</sheets><calcPr calcId="191029" fullCalcOnLoad="1"/></workbook>"#);
    package.xml(MAIN, "spreadsheetml.sheet.main+xml", book)?;
    package.rels(MAIN, links)?;
    Ok(MAIN)
}

fn sheet_name(raw: &str, index: usize, seen: &mut HashSet<String>) -> String {
    let base = if raw.is_empty() {
        format!("Sheet{index}")
    } else {
        raw.chars()
            .take(31)
            .map(|c| match c {
                '\\' | '/' | '*' | '?' | ':' | '[' | ']' => '_',
                _ => c,
            })
            .collect()
    };
    let mut name = base.clone();
    let mut digit = 1;
    while !seen.insert(name.to_lowercase()) {
        let suffix = digit.to_string();
        name = base.chars().take(31 - suffix.len()).collect::<String>() + &suffix;
        digit += 1;
    }
    name
}

fn column_letter(mut index: usize) -> String {
    let mut text = String::with_capacity(3);
    while index > 0 {
        index -= 1;
        text.insert(0, char::from(b'A' + (index % 26) as u8));
        index /= 26;
    }
    text
}

fn as_row(value: &Value) -> &[Value] {
    value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
}

fn worksheet(package: &Package<'_>, rows: &[Value], remaining: &mut usize) -> Result<String> {
    ensure!(rows.len() <= MAX_ROWS, "worksheet row count exceeds bound");
    let mut widths = Vec::new();
    for raw in rows {
        package.check()?;
        let row = as_row(raw);
        ensure!(row.len() <= 16_384, "worksheet column count exceeds bound");
        *remaining = remaining
            .checked_sub(row.len())
            .context("workbook cell count exceeds bound")?;
        widths.resize(widths.len().max(row.len()), 10);
        for (width, value) in widths.iter_mut().zip(row) {
            let length = match value {
                Value::Object(_) | Value::Array(_) => bail!("invalid spreadsheet cell type"),
                Value::Bool(false) => 0,
                _ => text(value)?.chars().count(),
            };
            ensure!(
                length <= 32_767,
                "worksheet text exceeds the Excel cell limit"
            );
            *width = (*width).max((length + 2).min(60));
        }
    }
    let columns: Vec<_> = (1..=widths.len()).map(column_letter).collect();
    let last = columns.last().map(String::as_str).unwrap_or("A");
    let range = format!("A1:{last}{}", rows.len().max(1));
    let mut sheet = format!(
        r#"<worksheet xmlns="{S}"><dimension ref="{range}"/><sheetViews><sheetView workbookViewId="0">"#
    );
    if !rows.is_empty() {
        sheet.push_str(r#"<pane ySplit="1" topLeftCell="A2" activePane="bottomLeft" state="frozen"/><selection pane="bottomLeft" activeCell="A2" sqref="A2"/>"#);
    }
    sheet.push_str(r#"</sheetView></sheetViews><sheetFormatPr defaultRowHeight="15"/>"#);
    if !columns.is_empty() {
        sheet.push_str("<cols>");
        for (index, width) in widths.iter().enumerate() {
            let k = index + 1;
            write!(
                sheet,
                r#"<col min="{k}" max="{k}" width="{width}" customWidth="1"/>"#
            )?;
        }
        sheet.push_str("</cols>");
    }
    sheet.push_str("<sheetData>");
    for (index, raw) in rows.iter().enumerate() {
        package.check_size(sheet.len())?;
        let n = index + 1;
        let row = as_row(raw);
        write!(sheet, r#"<row r="{n}">"#)?;
        let count = if index == 0 { columns.len() } else { row.len() };
        for (c, letter) in columns.iter().take(count).enumerate() {
            let value = row.get(c).unwrap_or(&Value::Null);
            let style = if index == 0 { r#" s="1""# } else { "" };
            write!(sheet, r#"<c r="{letter}{n}"{style}"#)?;
            match value {
                Value::Bool(v) => write!(sheet, r#" t="b"><v>{}</v></c>"#, u8::from(*v))?,
                Value::Number(v) => {
                    ensure!(
                        v.as_f64().is_some_and(f64::is_finite),
                        "invalid worksheet number"
                    );
                    write!(sheet, r#" t="n"><v>{v}</v></c>"#)?;
                }
                Value::String(v) if v.len() > 1 && v.starts_with('=') => {
                    write!(sheet, "><f>{}</f></c>", escape(&v[1..])?)?;
                }
                Value::String(v)
                    if matches!(
                        v.as_str(),
                        "#NULL!" | "#DIV/0!" | "#VALUE!" | "#REF!" | "#NAME?" | "#NUM!" | "#N/A"
                    ) =>
                {
                    write!(sheet, r#" t="e"><v>{v}</v></c>"#)?;
                }
                Value::String(v) => {
                    let escaped = escape(v)?.replace('\r', "&#13;");
                    write!(
                        sheet,
                        r#" t="inlineStr"><is><t xml:space="preserve">{escaped}</t></is></c>"#
                    )?;
                }
                Value::Null => sheet.push_str("/>"),
                _ => bail!("invalid spreadsheet cell type"),
            }
        }
        sheet.push_str("</row>");
    }
    sheet.push_str("</sheetData>");
    if !rows.is_empty() {
        write!(sheet, r#"<autoFilter ref="{range}"/>"#)?;
    }
    sheet.push_str("</worksheet>");
    Ok(sheet)
}

fn styles() -> String {
    format!(
        r#"<styleSheet xmlns="{S}">
<fonts count="2"><font><name val="Calibri"/><family val="2"/><sz val="11"/><color rgb="FF1E293B"/></font><font><name val="Calibri"/><family val="2"/><b/><sz val="11"/><color rgb="FFFFFFFF"/></font></fonts>
<fills count="3"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FF2C3E50"/><bgColor indexed="64"/></patternFill></fill></fills>
<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="2" borderId="0" xfId="0" applyFill="1" applyFont="1"/></cellXfs>
<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles>
</styleSheet>"#
    )
}
