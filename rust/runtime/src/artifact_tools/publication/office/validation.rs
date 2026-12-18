use super::{A, MAX_PACKAGE, MAX_PARTS, MIME, P, R, REL, S, TYPES, W};
use anyhow::{ensure, Context, Result};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Cursor, Read},
};
use zip::ZipArchive;

type Parts = BTreeMap<String, Vec<u8>>;
type Links = HashMap<String, (String, String)>;

pub(super) fn validate(payload: &[u8], format: &str, metrics: &mut Value) -> Result<Vec<Value>> {
    let (main, kind) = match format {
        "docx" => ("word/document.xml", "wordprocessingml.document.main+xml"),
        "pptx" => (
            "ppt/presentation.xml",
            "presentationml.presentation.main+xml",
        ),
        "xlsx" => ("xl/workbook.xml", "spreadsheetml.sheet.main+xml"),
        _ => anyhow::bail!("unsupported Office validation format"),
    };
    let mut findings = Vec::new();
    if payload.is_empty() {
        findings.push(error(
            "empty_payload",
            "Artifact payload is empty.",
            json!({}),
        ));
    }
    let parsed = read_package(payload, main, kind).and_then(|parts| match format {
        "docx" => word(&parts, main, metrics),
        "pptx" => presentation(&parts, main, metrics),
        _ => workbook(&parts, main, metrics),
    });
    match parsed {
        Ok(report) => findings.extend(report),
        Err(_) => findings.push(error(
            "artifact_parse_failed",
            &format!("{format} could not be opened."),
            json!({}),
        )),
    }
    Ok(findings)
}

fn finding(severity: &str, code: &str, message: &str, location: Value) -> Value {
    json!({"severity":severity,"code":code,"message":message,"location":location})
}

fn error(code: &str, message: &str, location: Value) -> Value {
    finding("error", code, message, location)
}

fn parse(data: &[u8]) -> Result<Document<'_>> {
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: 3_500_000,
        ..Default::default()
    };
    Ok(Document::parse_with_options(
        std::str::from_utf8(data)?,
        options,
    )?)
}

fn part<'a>(parts: &'a Parts, name: &str, namespace: &str, tag: &str) -> Result<Document<'a>> {
    let xml = parse(parts.get(name).context("missing Office document part")?)?;
    ensure!(
        xml.root_element().has_tag_name((namespace, tag)),
        "unexpected Office part root"
    );
    Ok(xml)
}

pub(super) fn unpack(payload: &[u8]) -> Result<Parts> {
    ensure!(payload.len() <= MAX_PACKAGE, "Office package exceeds bound");
    let mut zip = ZipArchive::new(Cursor::new(payload))?;
    ensure!(
        zip.len() <= MAX_PARTS && !zip.has_overlapping_files()?,
        "invalid Office package directory"
    );
    let mut parts = Parts::new();
    let mut available = MAX_PACKAGE;
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let name = entry.name().to_string();
        ensure!(
            entry.enclosed_name().is_some()
                && !entry.encrypted()
                && !entry.is_symlink()
                && !name.contains(['\\', ':', '\0'])
                && name.len() <= 1024
                && !name.split('/').any(|s| s == ".." || s == "."),
            "invalid Office package part"
        );
        let size = usize::try_from(entry.size())?;
        available = available
            .checked_sub(size)
            .context("oversized Office package")?;
        let mut bytes = Vec::new();
        entry.take(size as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() == size, "invalid Office package part size");
        ensure!(
            parts.insert(name, bytes).is_none(),
            "duplicate Office package part"
        );
    }
    Ok(parts)
}

fn read_package(payload: &[u8], main: &str, kind: &str) -> Result<Parts> {
    let parts = unpack(payload)?;
    let manifest = part(&parts, "[Content_Types].xml", TYPES, "Types")?;
    let path = format!("/{main}");
    let mime = format!("{MIME}{kind}");
    ensure!(
        manifest
            .root_element()
            .children()
            .any(|n| n.has_tag_name((TYPES, "Override"))
                && n.attribute("PartName") == Some(&path)
                && n.attribute("ContentType") == Some(&mime)),
        "invalid Office main part type"
    );
    let mut found = false;
    for (name, bytes) in &parts {
        if name.ends_with(".rels") {
            let links = relationships(&parts, name)?;
            if name == "_rels/.rels" {
                found = links
                    .values()
                    .any(|(kind, target)| kind == "officeDocument" && target == main);
            }
        } else if name.ends_with(".xml")
            && name != main
            && !name.starts_with("ppt/slides/")
            && !name.starts_with("xl/worksheets/")
        {
            parse(bytes)?;
        }
    }
    ensure!(found, "missing main document relationship");
    Ok(parts)
}

fn relationships(parts: &Parts, name: &str) -> Result<Links> {
    let document = part(parts, name, REL, "Relationships")?;
    let folder = name.rsplit_once("/_rels/").map_or("", |(base, _)| base);
    let mut links = Links::new();
    for rel in document.root_element().children().filter(Node::is_element) {
        ensure!(
            rel.has_tag_name((REL, "Relationship"))
                && rel
                    .attribute("TargetMode")
                    .is_none_or(|mode| mode == "Internal"),
            "unknown or external relationship"
        );
        let id = rel.attribute("Id").context("missing relationship id")?;
        let target = rel.attribute("Target").context("missing link target")?;
        let kind = rel
            .attribute("Type")
            .and_then(|s| s.rsplit('/').next())
            .context("missing relationship type")?;
        ensure!(
            id.len() <= 256
                && kind.len() <= 100
                && target.len() <= 1024
                && !target.contains(['\\', ':', '\0']),
            "invalid relationship"
        );
        let mut path = Vec::new();
        if !target.starts_with('/') && !folder.is_empty() {
            path.extend(folder.split('/'));
        }
        for component in target.split('/') {
            match component {
                "" | "." => (),
                ".." => {
                    path.pop().context("invalid Office part traversal")?;
                }
                _ => path.push(component),
            }
        }
        let path = path.join("/");
        ensure!(parts.contains_key(&path), "missing relationship target");
        ensure!(
            links
                .insert(id.to_owned(), (kind.to_owned(), path))
                .is_none(),
            "duplicate relationship id"
        );
    }
    Ok(links)
}

fn links_for(parts: &Parts, source: &str) -> Result<Links> {
    let (dir, file) = source
        .rsplit_once('/')
        .context("missing Office document directory")?;
    let name = format!("{dir}/_rels/{file}.rels");
    if !parts.contains_key(&name) {
        return Ok(Links::new());
    }
    relationships(parts, &name)
}

fn target<'a>(links: &'a Links, id: Option<&str>, kind: &str) -> Result<&'a str> {
    let (actual, path) = links
        .get(id.context("missing relationship reference")?)
        .context("dangling document relationship")?;
    ensure!(actual == kind, "wrong Office relationship type");
    Ok(path)
}

fn pictures(doc: &Document<'_>, links: &Links) -> Result<()> {
    for image in doc.descendants().filter(|n| n.has_tag_name((A, "blip"))) {
        target(links, image.attribute((R, "embed")), "image")?;
    }
    Ok(())
}

fn word(parts: &Parts, main: &str, metrics: &mut Value) -> Result<Vec<Value>> {
    let doc = part(parts, main, W, "document")?;
    pictures(&doc, &links_for(parts, main)?)?;
    let body = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name((W, "body")))
        .context("missing DOCX body")?;
    let mut findings = Vec::new();
    let paragraphs = body.children().filter(|n| n.has_tag_name((W, "p"))).count();
    let tables = body
        .children()
        .filter(|n| n.has_tag_name((W, "tbl")))
        .count();
    metrics["paragraphs"] = paragraphs.into();
    metrics["tables"] = tables.into();
    metrics["sections"] = body
        .descendants()
        .filter(|n| n.has_tag_name((W, "sectPr")))
        .count()
        .into();
    if paragraphs == 0 && tables == 0 {
        findings.push(error(
            "docx_no_content",
            "DOCX has no paragraphs or tables.",
            json!({}),
        ));
    }
    for (index, table) in body
        .children()
        .filter(|n| n.has_tag_name((W, "tbl")))
        .enumerate()
    {
        let columns = table
            .children()
            .find(|n| n.has_tag_name((W, "tblGrid")))
            .is_some_and(|grid| grid.children().any(|n| n.has_tag_name((W, "gridCol"))));
        if !columns || !table.children().any(|n| n.has_tag_name((W, "tr"))) {
            findings.push(error(
                "docx_empty_table",
                "DOCX contains an empty table.",
                json!({"table":index}),
            ));
        }
        ensure!(findings.len() <= 10_000, "excessive DOCX findings");
    }
    Ok(findings)
}

fn coordinate(node: Node<'_, '_>, attribute: &str) -> Result<i64> {
    Ok(node
        .attribute(attribute)
        .context("missing coordinate")?
        .parse()?)
}

fn presentation(parts: &Parts, main: &str, metrics: &mut Value) -> Result<Vec<Value>> {
    let doc = part(parts, main, P, "presentation")?;
    let links = links_for(parts, main)?;
    let size = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name((P, "sldSz")))
        .context("missing slide dimensions")?;
    let (width, height) = (coordinate(size, "cx")?, coordinate(size, "cy")?);
    ensure!(width > 0 && height > 0, "invalid slide dimensions");
    let mut report = Vec::new();
    let mut seen = HashSet::new();
    for (index, reference) in doc
        .descendants()
        .filter(|n| n.has_tag_name((P, "sldId")))
        .enumerate()
    {
        let path = target(&links, reference.attribute((R, "id")), "slide")?;
        ensure!(seen.insert(path), "duplicate slide");
        let slide = part(parts, path, P, "sld")?;
        pictures(&slide, &links_for(parts, path)?)?;
        let tree = slide
            .descendants()
            .find(|n| n.has_tag_name((P, "spTree")))
            .context("missing slide shape tree")?;
        let slide_index = index + 1;
        let mut shape_count = 0;
        for shape in tree.children().filter(|n| {
            n.is_element()
                && n.tag_name().namespace() == Some(P)
                && matches!(
                    n.tag_name().name(),
                    "sp" | "grpSp" | "pic" | "graphicFrame" | "cxnSp" | "contentPart"
                )
        }) {
            shape_count += 1;
            let transform = shape
                .descendants()
                .find(|n| n.has_tag_name((A, "xfrm")) || n.has_tag_name((P, "xfrm")));
            let Some(transform) = transform else {
                ensure!(
                    shape.descendants().any(|n| n.has_tag_name((P, "ph"))),
                    "missing slide shape position"
                );
                continue;
            };
            let offset = transform
                .children()
                .find(|n| n.has_tag_name((A, "off")))
                .context("missing slide offset")?;
            let extent = transform
                .children()
                .find(|n| n.has_tag_name((A, "ext")))
                .context("missing slide extent")?;
            let (x, y) = (coordinate(offset, "x")?, coordinate(offset, "y")?);
            let (cx, cy) = (coordinate(extent, "cx")?, coordinate(extent, "cy")?);
            ensure!(cx >= 0 && cy >= 0, "negative shape size");
            if x < 0 || y < 0 {
                report.push(error(
                    "pptx_negative_bounds",
                    "Shape starts outside slide bounds.",
                    json!({"slide":slide_index,"shape":shape_count}),
                ));
            }
            if x.saturating_add(cx) > width || y.saturating_add(cy) > height {
                report.push(error(
                    "pptx_out_of_bounds",
                    "Shape extends beyond slide bounds.",
                    json!({"slide":slide_index,"shape":shape_count}),
                ));
            }
            ensure!(report.len() <= 10_000, "excessive slide findings");
        }
        if shape_count == 0 {
            report.push(finding(
                "warning",
                "pptx_blank_slide",
                "Slide has no shapes.",
                json!({"slide":slide_index}),
            ));
        }
    }
    metrics["slides"] = seen.len().into();
    if seen.is_empty() {
        report.push(error(
            "pptx_no_slides",
            "PPTX contains no slides.",
            json!({}),
        ));
    }
    Ok(report)
}

fn workbook(parts: &Parts, main: &str, metrics: &mut Value) -> Result<Vec<Value>> {
    let book = part(parts, main, S, "workbook")?;
    let links = links_for(parts, main)?;
    let mut report = Vec::new();
    let mut seen = HashSet::new();
    let mut formulas = 0_usize;
    for sheet in book.descendants().filter(|n| n.has_tag_name((S, "sheet"))) {
        let name = sheet
            .attribute("name")
            .filter(|s| s.len() <= 256)
            .context("invalid worksheet name")?;
        let path = target(&links, sheet.attribute((R, "id")), "worksheet")?;
        ensure!(seen.insert(path), "duplicate worksheet");
        let doc = part(parts, path, S, "worksheet")?;
        let data = doc
            .root_element()
            .children()
            .find(|n| n.has_tag_name((S, "sheetData")))
            .context("missing worksheet data")?;
        let mut blank = true;
        for cell in data.descendants().filter(|n| n.has_tag_name((S, "c"))) {
            let loc = cell
                .attribute("r")
                .filter(|s| s.len() <= 32)
                .context("invalid cell address")?;
            let formula = cell.children().find(|n| n.has_tag_name((S, "f")));
            formulas += usize::from(formula.is_some());
            if loc != "A1"
                || formula.is_some()
                || cell.descendants().any(|n| {
                    (n.has_tag_name((S, "t")) || n.has_tag_name((S, "v"))) && n.text().is_some()
                })
            {
                blank = false;
            }
            if formula
                .and_then(|n| n.text())
                .is_some_and(|v| v.contains("#REF!"))
            {
                report.push(error(
                    "xlsx_broken_reference",
                    "Formula contains #REF!.",
                    json!({"sheet":name,"cell":loc}),
                ));
                ensure!(report.len() <= 10_000, "excessive worksheet findings");
            }
        }
        if blank {
            report.push(finding(
                "warning",
                "xlsx_blank_sheet",
                "Worksheet is blank.",
                json!({"sheet":name}),
            ));
        }
    }
    metrics["sheets"] = seen.len().into();
    metrics["formulas"] = formulas.into();
    if seen.is_empty() {
        report.push(error(
            "xlsx_no_sheets",
            "Workbook contains no worksheets.",
            json!({}),
        ));
    }
    Ok(report)
}
