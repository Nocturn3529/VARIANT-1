use super::{
    array, blocks, escape, kind, number, rows, template, text, Package, Picture, Relations, A, EMU,
    MAX_CELLS, P, R,
};
use anyhow::{bail, ensure, Result};
use serde_json::Value;
use std::fmt::Write;

const MAIN: &str = "ppt/presentation.xml";

pub(super) fn render(package: &mut Package<'_>, spec: &Value) -> Result<&'static str> {
    let slides = spec["slides"]
        .as_array()
        .map_or_else(|| std::slice::from_ref(spec), Vec::as_slice);
    ensure!(slides.len() <= 500, "slide count exceeds bound");
    template::install(package)?;
    let mut links = Relations::default();
    let master = links.link("slideMaster", "slideMasters/slideMaster1.xml");
    let mut presentation = format!(
        r#"<p:presentation xmlns:a="{A}" xmlns:r="{R}" xmlns:p="{P}"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="{master}"/></p:sldMasterIdLst><p:sldIdLst>"#
    );
    let mut remaining = MAX_CELLS;
    for (index, spec) in slides.iter().enumerate() {
        package.check()?;
        ensure!(spec.is_object(), "every slide must be an object");
        let path = format!("slides/slide{}.xml", index + 1);
        let id = links.link("slide", &path);
        write!(
            presentation,
            r#"<p:sldId id="{}" r:id="{id}"/>"#,
            index + 256
        )?;
        slide(package, &format!("ppt/{path}"), spec, &mut remaining)?;
    }
    presentation.push_str(r#"</p:sldIdLst><p:sldSz cx="12191999" cy="6858000" type="screen16x9"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#);
    package.xml(MAIN, "presentationml.presentation.main+xml", presentation)?;
    package.rels(MAIN, links)?;
    Ok(MAIN)
}

struct Line<'a> {
    style: &'a str,
    text: String,
}

enum Group<'a> {
    Text(Vec<Line<'a>>),
    Table {
        rows: Vec<&'a [Value]>,
        columns: usize,
    },
}

impl Group<'_> {
    fn units(&self, width: f64) -> f64 {
        match self {
            Self::Text(lines) => {
                let chars = (width * 6.3) as usize;
                lines
                    .iter()
                    .map(|line| {
                        line.text
                            .split('\n')
                            .map(|segment| {
                                let size: usize = segment
                                    .chars()
                                    .map(|c| if c.is_ascii() { 1 } else { 2 })
                                    .sum();
                                size.max(1).div_ceil(chars) as f64
                            })
                            .sum::<f64>()
                    })
                    .sum::<f64>()
                    .max(1.0)
            }
            Self::Table { rows, .. } => rows.len() as f64 * 1.1,
        }
    }
}

fn groups<'a>(
    spec: &'a Value,
    blocks: &'a [Value],
    remaining: &mut usize,
) -> Result<Vec<Group<'a>>> {
    let mut groups = Vec::new();
    let mut lines = Vec::new();
    for block in blocks {
        match kind(block) {
            "bullets" => {
                for item in array(&block["items"])?.iter().take(10_000) {
                    lines.push(Line {
                        style: "bullets",
                        text: text(item)?,
                    });
                }
            }
            "table" => {
                let (rows, columns) = rows(block, remaining)?;
                if !rows.is_empty() {
                    ensure!(columns > 0, "empty slide table");
                    if !lines.is_empty() {
                        groups.push(Group::Text(std::mem::take(&mut lines)));
                    }
                    groups.push(Group::Table { rows, columns });
                }
            }
            "page_break" => bail!("page_break is not a PPTX slide block, add a separate slide"),
            "image" => (),
            style => lines.push(Line {
                style,
                text: text(&block["text"])?,
            }),
        }
    }
    if groups.is_empty() && lines.is_empty() {
        lines.push(Line {
            style: "paragraph",
            text: text(&spec["body"])?,
        });
    }
    if !lines.is_empty() {
        groups.push(Group::Text(lines));
    }
    Ok(groups)
}

fn transform(x: f64, y: f64, width: f64, height: f64) -> String {
    let [x, y, cx, cy] = [x, y, width, height].map(|v| (v * EMU).round() as i64);
    format!(r#"<a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/>"#)
}

fn slide(package: &mut Package<'_>, path: &str, spec: &Value, remaining: &mut usize) -> Result<()> {
    let mut xml = format!(
        r#"<p:sld xmlns:p="{P}" xmlns:a="{A}" xmlns:r="{R}"><p:cSld><p:spTree>{}"#,
        template::GROUP
    );
    let mut links = Relations::default();
    links.link("slideLayout", "../slideLayouts/slideLayout1.xml");
    let blocks = blocks(spec)?;
    let width = if blocks.iter().any(|b| kind(b) == "image") {
        6.2
    } else {
        11.7
    };
    let groups = groups(spec, blocks, remaining)?;
    let mut id = 2;
    let title = Line {
        style: "title",
        text: text(&spec["title"])?,
    };
    textbox(
        package,
        &mut xml,
        id,
        &transform(0.8, 0.3, 11.7, 0.9),
        &[title],
        3200,
    )?;
    let units: Vec<_> = groups.iter().map(|g| g.units(width)).collect();
    let unit_height = (5.4
        / (units.iter().sum::<f64>() + 0.30 * groups.len().saturating_sub(1) as f64))
        .min(0.50);
    let mut y = 1.45;
    for (group, count) in groups.iter().zip(units) {
        package.check_size(xml.len())?;
        let height = unit_height * count;
        id += 1;
        match group {
            Group::Text(lines) => {
                let h = if groups.len() == 1 { 5.4 } else { height };
                let size = (unit_height * 5500.0).clamp(900.0, 2200.0) as u32;
                textbox(
                    package,
                    &mut xml,
                    id,
                    &transform(0.8, y, width, h),
                    lines,
                    size,
                )?;
            }
            Group::Table { rows, columns } => {
                table(
                    package,
                    &mut xml,
                    id,
                    [0.8, y, width, height],
                    rows,
                    *columns,
                )?;
            }
        }
        y += height + 0.30 * unit_height;
    }
    let mut next_y = 1.6;
    for block in blocks.iter().filter(|b| kind(b) == "image") {
        package.check_size(xml.len())?;
        id += 1;
        let image = Picture::read(block, 5.0)?;
        let (mut w, mut h) = (image.width, image.height);
        if block["width_in"].is_null() && h > 5.5 {
            w *= 5.5 / h;
            h = 5.5;
        }
        let x = number(&block["x_in"], 7.4)?;
        let y = number(&block["y_in"], next_y)?;
        ensure!(
            x >= 0.0 && y >= 1.3 && x + w <= 13.333333 && y + h <= 7.5,
            "PPTX image placement exceeds the slide, adjust x_in/y_in/width_in"
        );
        if block["y_in"].is_null() {
            next_y = y + h + 0.2;
        }
        let alt = if image.alt.is_empty() {
            format!("Picture {id}")
        } else {
            image.alt.clone()
        };
        let media = package.media("ppt", image)?;
        let id_ref = links.link("image", &format!("../{media}"));
        write!(
            xml,
            r#"<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="{alt}" descr="{alt}"/><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="{id_ref}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm>{}</a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
            transform(x, y, w, h)
        )?;
    }
    xml.push_str("</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>");
    package.xml(path, "presentationml.slide+xml", xml)?;
    package.rels(path, links)
}

fn textbox(
    package: &Package<'_>,
    xml: &mut String,
    id: usize,
    position: &str,
    lines: &[Line<'_>],
    size: u32,
) -> Result<()> {
    let (name, placeholder, anchor) = if id == 2 {
        ("Title", r#"<p:ph type="title"/>"#, "ctr")
    } else {
        ("Text", "", "t")
    };
    write!(
        xml,
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="{name} {id}"/><p:cNvSpPr txBox="1"/><p:nvPr>{placeholder}</p:nvPr></p:nvSpPr><p:spPr><a:xfrm>{position}</a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="square" lIns="0" rIns="0" tIns="0" bIns="0" anchor="{anchor}"><a:normAutofit/></a:bodyPr><a:lstStyle/>"#
    )?;
    for line in lines {
        package.check_size(xml.len())?;
        let (attrs, bullet) = if line.style == "bullets" {
            (
                r#"marL="342900" indent="-285750""#,
                r#"<a:buChar char="•"/>"#,
            )
        } else {
            ("", "<a:buNone/>")
        };
        let bold = u8::from(matches!(line.style, "title" | "heading"));
        let italic = u8::from(line.style == "quote");
        let face = if line.style == "code" {
            "Consolas"
        } else {
            "Calibri"
        };
        let properties = format!(
            r#"<a:defRPr sz="{size}" b="{bold}" i="{italic}"><a:solidFill><a:srgbClr val="172B4D"/></a:solidFill><a:latin typeface="{face}"/></a:defRPr>"#
        );
        write!(
            xml,
            r#"<a:p><a:pPr {attrs} lvl="0" algn="l">{bullet}{properties}</a:pPr>"#
        )?;
        for (i, segment) in line.text.split('\n').enumerate() {
            if i != 0 {
                xml.push_str("<a:br/>");
            }
            write!(
                xml,
                "<a:r><a:t>{}</a:t></a:r>",
                escape(segment.trim_end_matches('\r'))?
            )?;
        }
        xml.push_str("</a:p>");
    }
    xml.push_str("</p:txBody></p:sp>");
    Ok(())
}

fn table(
    package: &Package<'_>,
    xml: &mut String,
    id: usize,
    rect: [f64; 4],
    rows: &[&[Value]],
    columns: usize,
) -> Result<()> {
    let [x, y, width, height] = rect;
    let position = transform(x, y, width, height);
    let col_width = (width * EMU / (columns as f64)).round() as i64;
    let row_height = (height * EMU / (rows.len() as f64)).round() as i64;
    let size = (height * 4900.0 / rows.len() as f64).clamp(800.0, 1800.0) as u32;
    write!(
        xml,
        r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="{id}" name="Table {id}"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm>{position}</p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"/><a:tblGrid>"#
    )?;
    for _ in 0..columns {
        write!(xml, r#"<a:gridCol w="{col_width}"/>"#)?;
    }
    xml.push_str("</a:tblGrid>");
    for (n, row) in rows.iter().enumerate() {
        package.check_size(xml.len())?;
        let (fill, color, bold) = match n {
            0 => ("2C3E50", "FFFFFF", 1),
            n if n % 2 == 1 => ("F1F5F9", "172B4D", 0),
            _ => ("F8FAFC", "172B4D", 0),
        };
        write!(xml, r#"<a:tr h="{row_height}">"#)?;
        for i in 0..columns {
            if i % 256 == 0 {
                package.check_size(xml.len())?;
            }
            let value = escape(&text(row.get(i).unwrap_or(&Value::Null))?)?;
            write!(
                xml,
                r#"<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:pPr><a:buNone/><a:defRPr sz="{size}" b="{bold}"><a:solidFill><a:srgbClr val="{color}"/></a:solidFill></a:defRPr></a:pPr><a:r><a:t>{value}</a:t></a:r></a:p></a:txBody><a:tcPr marL="90000" marR="90000" marT="10000" marB="10000" anchor="ctr"><a:solidFill><a:srgbClr val="{fill}"/></a:solidFill></a:tcPr></a:tc>"#
            )?;
        }
        xml.push_str("</a:tr>");
    }
    xml.push_str("</a:tbl></a:graphicData></a:graphic></p:graphicFrame>");
    Ok(())
}
