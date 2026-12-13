use super::{
    array, escape, kind, number, rows, text, Package, Picture, Relations, A, EMU, MAX_CELLS, R, W,
};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::fmt::Write;

const MAIN: &str = "word/document.xml";

pub(super) fn render(
    package: &mut Package<'_>,
    spec: &Value,
    blocks: &[Value],
) -> Result<&'static str> {
    let mut links = Relations::default();
    links.link("styles", "styles.xml");
    links.link("numbering", "numbering.xml");
    package.xml("word/styles.xml", "wordprocessingml.styles+xml", styles())?;
    package.xml("word/numbering.xml","wordprocessingml.numbering+xml",format!(
        r#"<w:numbering xmlns:w="{W}"><w:abstractNum w:abstractNumId="0"><w:multiLevelType w:val="singleLevel"/><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="•"/><w:lvlJc w:val="left"/><w:pPr><w:tabs><w:tab w:val="num" w:pos="480"/></w:tabs><w:ind w:left="480" w:hanging="300"/></w:pPr></w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num></w:numbering>"#
    ))?;
    let mut body = format!(
        r#"<w:document xmlns:w="{W}" xmlns:r="{R}" xmlns:a="{A}" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><w:body>"#
    );
    let title = text(&spec["title"])?;
    if !title.trim().is_empty() {
        paragraph(&mut body, "Title", title.trim())?;
    }
    let mut remaining = MAX_CELLS;
    for (index, block) in blocks.iter().enumerate() {
        package.check_size(body.len())?;
        match kind(block) {
            "heading" => {
                let level = number(&block["level"], 2.0)? as i64;
                let level = if level == 0 { 2 } else { level.clamp(1, 9) };
                paragraph(
                    &mut body,
                    &format!("Heading{level}"),
                    &text(&block["text"])?,
                )?;
            }
            "bullets" => {
                for item in array(&block["items"])?.iter().take(10_000) {
                    package.check_size(body.len())?;
                    paragraph(&mut body, "ListBullet", &text(item)?)?;
                }
            }
            "table" => table(package, &mut body, block, &mut remaining)?,
            "page_break" => body.push_str(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#),
            "image" => picture(package, &mut links, &mut body, block, index + 1)?,
            style => paragraph(
                &mut body,
                match style {
                    "code" => "Code",
                    "quote" => "Quote",
                    _ => "Normal",
                },
                &text(&block["text"])?,
            )?,
        }
    }
    body.push_str(r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr></w:body></w:document>"#);
    package.xml(MAIN, "wordprocessingml.document.main+xml", body)?;
    package.rels(MAIN, links)?;
    Ok(MAIN)
}

fn paragraph(body: &mut String, style: &str, value: &str) -> Result<()> {
    write!(
        body,
        r#"<w:p><w:pPr><w:pStyle w:val="{style}"/></w:pPr><w:r><w:t xml:space="preserve">"#
    )?;
    let value = escape(value)?;
    let mut rest = value.as_str();
    while let Some(index) = rest.find(['\n', '\t', '\r']) {
        body.push_str(&rest[..index]);
        let delimiter = rest.as_bytes()[index];
        rest = &rest[index + 1..];
        if delimiter == b'\r' {
            rest = rest.strip_prefix('\n').unwrap_or(rest);
        }
        body.push_str(if delimiter == b'\t' {
            r#"</w:t><w:tab/><w:t xml:space="preserve">"#
        } else {
            r#"</w:t><w:br/><w:t xml:space="preserve">"#
        });
    }
    body.push_str(rest);
    body.push_str("</w:t></w:r></w:p>");
    Ok(())
}

fn table(
    package: &Package<'_>,
    body: &mut String,
    block: &Value,
    remaining: &mut usize,
) -> Result<()> {
    let (rows, width) = rows(block, remaining)?;
    if rows.is_empty() {
        return Ok(());
    }
    ensure!(
        (1..=63).contains(&width),
        "Word tables require 1–63 columns"
    );
    let unit = 9360 / width;
    body.push_str(r#"<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="9360" w:type="dxa"/><w:tblCellMar><w:top w:w="80" w:type="dxa"/><w:left w:w="100" w:type="dxa"/><w:bottom w:w="80" w:type="dxa"/><w:right w:w="100" w:type="dxa"/></w:tblCellMar></w:tblPr><w:tblGrid>"#);
    for _ in 0..width {
        write!(body, r#"<w:gridCol w:w="{unit}"/>"#)?;
    }
    body.push_str("</w:tblGrid>");
    for (row_index, row) in rows.iter().enumerate() {
        package.check_size(body.len())?;
        body.push_str("<w:tr>");
        if row_index == 0 {
            body.push_str("<w:trPr><w:tblHeader/></w:trPr>");
        }
        for column in 0..width {
            let (style, color) = match row_index {
                0 => ("HeaderCell", "2C3E50"),
                n if n % 2 == 0 => ("BodyCell", "F1F5F9"),
                _ => ("BodyCell", "FFFFFF"),
            };
            write!(
                body,
                r#"<w:tc><w:tcPr><w:tcW w:w="{unit}" w:type="dxa"/><w:shd w:fill="{color}"/></w:tcPr>"#
            )?;
            paragraph(body, style, &text(row.get(column).unwrap_or(&Value::Null))?)?;
            body.push_str("</w:tc>");
        }
        body.push_str("</w:tr>");
    }
    body.push_str("</w:tbl>");
    Ok(())
}

fn picture(
    package: &mut Package<'_>,
    links: &mut Relations,
    body: &mut String,
    block: &Value,
    id: usize,
) -> Result<()> {
    let image = Picture::read(block, 6.0)?;
    let (cx, cy) = (
        (image.width * EMU).round() as i64,
        (image.height * EMU).round() as i64,
    );
    let alt = image.alt.clone();
    let path = package.media("word", image)?;
    let rid = links.link("image", &path);
    write!(
        body,
        r#"<w:p><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{id}" name="Picture {id}" descr="{alt}"/><wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect="1"/></wp:cNvGraphicFramePr><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="{id}" name="{path}" descr="{alt}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#
    )?;
    Ok(())
}

fn styles() -> String {
    let mut xml = format!(
        r#"<w:styles xmlns:w="{W}">
<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:qFormat/><w:pPr><w:spacing w:after="150" w:line="280" w:lineRule="auto"/></w:pPr><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:color w:val="1E293B"/><w:sz w:val="22"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:qFormat/><w:pPr><w:keepNext/><w:spacing w:after="320"/></w:pPr><w:rPr><w:b/><w:color w:val="172B4D"/><w:sz w:val="52"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="ListBullet"><w:name w:val="List Bullet"/><w:basedOn w:val="Normal"/><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr><w:spacing w:after="90"/></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="Code"><w:name w:val="Code"/><w:basedOn w:val="Normal"/><w:pPr><w:shd w:fill="F1F5F9"/></w:pPr><w:rPr><w:rFonts w:ascii="Consolas" w:hAnsi="Consolas"/><w:sz w:val="20"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Quote"><w:name w:val="Quote"/><w:basedOn w:val="Normal"/><w:pPr><w:ind w:left="360" w:right="360"/></w:pPr><w:rPr><w:i/><w:color w:val="475569"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="BodyCell"><w:name w:val="Table body"/><w:basedOn w:val="Normal"/><w:pPr><w:spacing w:after="0"/></w:pPr><w:rPr><w:sz w:val="20"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="HeaderCell"><w:name w:val="Table header"/><w:basedOn w:val="BodyCell"/><w:rPr><w:b/><w:color w:val="FFFFFF"/></w:rPr></w:style>
<w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/><w:tblPr><w:tblBorders>"#
    );
    for edge in ["top", "left", "bottom", "right", "insideH", "insideV"] {
        xml.push_str(&format!(
            r#"<w:{edge} w:val="single" w:sz="4" w:color="CBD5E1"/>"#
        ));
    }
    xml.push_str("</w:tblBorders></w:tblPr></w:style>");
    for (level, size) in [36, 30, 26, 24, 23, 22, 22, 22, 22].iter().enumerate() {
        let n = level + 1;
        xml.push_str(&format!(r#"<w:style w:type="paragraph" w:styleId="Heading{n}"><w:name w:val="heading {n}"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:qFormat/><w:pPr><w:keepNext/><w:keepLines/><w:spacing w:before="220" w:after="120"/><w:outlineLvl w:val="{level}"/></w:pPr><w:rPr><w:b/><w:color w:val="244363"/><w:sz w:val="{size}"/></w:rPr></w:style>"#));
    }
    xml.push_str("</w:styles>");
    xml
}
