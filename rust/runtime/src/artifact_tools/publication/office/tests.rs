use super::*;
use serde_json::json;

#[test]
fn formats_are_deterministic() {
    let spec = json!({"title":"Report","blocks":[{"type":"paragraph","text":"Hello"}],"rows":[["Heading"],["Value"]]});
    for format in ["docx", "pptx", "xlsx"] {
        let bytes = build(&spec, format, &|| false).unwrap();
        assert_eq!(bytes, build(&spec, format, &|| false).unwrap());
        assert_eq!(normalized_sha256(&bytes).unwrap().len(), 64);
        assert_eq!(
            validate(&bytes, format).unwrap(),
            Vec::<Value>::new(),
            "{format}"
        );
    }
}

use std::{cell::Cell, fs, io::Write, path::Path, process::Command};
use zip::{write::SimpleFileOptions, ZipWriter};

fn picture(format: ImageFormat) -> Result<Value> {
    let mut encoded = Cursor::new(Vec::new());
    let image = image::RgbImage::from_pixel(48, 24, image::Rgb([22, 100, 98]));
    image.write_to(&mut encoded, format)?;
    Ok(
        json!({"type":"image","alt":"Blue & Green","data_base64":STANDARD.encode(encoded.into_inner()),
        "mime_type":format.to_mime_type(),"width_in":2.0}),
    )
}

fn report() -> Result<Value> {
    Ok(json!({"title":"R&D <Q2> 研究","blocks":[
        {"type":"heading","level":2,"text":"Results"},
        {"type":"paragraph","text":"Before & after"},
        {"type":"bullets","items":["Item 1","Item 2"]},
        {"type":"table","rows":[["Team","Count","Ready"],["Alpha",0,false],["Beta"]]},
        picture(ImageFormat::Png)?,
        {"type":"code","text":"x = 1\n\tprint(x)"},
        {"type":"quote","text":"The end."}
    ]}))
}

fn workbook() -> Value {
    json!({"sheets":[{"name":"R&D/Team","rows":[
        ["Name","Count","Ready","Next"],["Alpha",0,false,"=B2+1"],["Beta",12.5,true,null],
        ["保留","  spaces  ","=IF(B3<13,1,0)"]]},
        {"name":"r&d/Team","rows":["Another"]}]})
}

fn repackage(
    payload: &[u8],
    change: impl FnOnce(&mut std::collections::BTreeMap<String, Vec<u8>>),
) -> Result<Vec<u8>> {
    let mut parts = validation::unpack(payload)?;
    change(&mut parts);
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in parts.iter().rev() {
        archive.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )?;
        archive.write_all(bytes)?;
    }
    Ok(archive.finish()?.into_inner())
}

#[test]
fn metadata_free_digest_is_independent_of_compression_and_member_order() -> Result<()> {
    let original = build(&report()?, "docx", &|| false)?;
    let repacked = repackage(&original, |_| {})?;
    assert_ne!(original, repacked);
    assert_eq!(normalized_sha256(&original)?, normalized_sha256(&repacked)?);
    let mut updated = report()?;
    updated["blocks"][4] = picture(ImageFormat::Jpeg)?;
    let changed = build(&updated, "docx", &|| false)?;
    assert_ne!(normalized_sha256(&original)?, normalized_sha256(&changed)?);
    Ok(())
}

#[test]
fn word_and_slides_embed_original_media_and_escape_text_without_losing_values() -> Result<()> {
    for format in ["docx", "pptx"] {
        let mut spec = report()?;
        spec["blocks"]
            .as_array_mut()
            .unwrap()
            .push(picture(ImageFormat::Jpeg)?);
        let payload = build(&spec, format, &|| false)?;
        assert!(validate(&payload, format)?.is_empty());
        let parts = validation::unpack(&payload)?;
        let media: Vec<_> = parts
            .iter()
            .filter(|(name, _)| name.contains("/media/"))
            .map(|(_, bytes)| bytes)
            .collect();
        assert_eq!(media.len(), 2);
        for block in spec["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "image")
        {
            let bytes = STANDARD.decode(block["data_base64"].as_str().unwrap())?;
            assert!(media.contains(&&bytes));
        }
        let main = if format == "docx" {
            "word/document.xml"
        } else {
            "ppt/slides/slide1.xml"
        };
        let xml = std::str::from_utf8(&parts[main])?;
        for token in [
            "R&amp;D &lt;Q2&gt; 研究",
            "Before &amp; after",
            "Blue &amp; Green",
            ">0<",
            ">False<",
            "The end.",
        ] {
            assert!(xml.contains(token), "{format} failed on {token}");
        }
    }
    Ok(())
}

#[test]
fn spreadsheet_styles_values_references_and_wide_columns_are_native() -> Result<()> {
    let mut spec = workbook();
    let mut wide = vec![Value::Null; 27];
    wide[26] = "=SUM(B2:B3)".into();
    spec["sheets"][0]["rows"]
        .as_array_mut()
        .unwrap()
        .push(Value::Array(wide));
    let payload = build(&spec, "xlsx", &|| false)?;
    assert!(validate(&payload, "xlsx")?.is_empty());
    let parts = validation::unpack(&payload)?;
    let sheet = std::str::from_utf8(&parts["xl/worksheets/sheet1.xml"])?;
    for token in [
        r#"r="AA5"><f>SUM(B2:B3)</f>"#,
        r#"r="B2" t="n"><v>0"#,
        r#"r="C2" t="b"><v>0"#,
        r#"autoFilter ref="A1:AA5""#,
        r#"topLeftCell="A2""#,
        "IF(B3&lt;13,1,0)",
    ] {
        assert!(sheet.contains(token), "{token}");
    }
    Ok(())
}

#[test]
fn empty_documents_and_broken_formulas_produce_located_python_findings() -> Result<()> {
    for (spec, format, code) in [
        (json!({}), "docx", "docx_no_content"),
        (json!({"slides":[]}), "pptx", "pptx_no_slides"),
        (json!({}), "xlsx", "xlsx_blank_sheet"),
    ] {
        let findings = validate(&build(&spec, format, &|| false)?, format)?;
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0]["code"], code);
    }
    let spec = json!({"rows":[["Title","Count"],["X","=SUM(#REF!)"]]});
    let findings = validate(&build(&spec, "xlsx", &|| false)?, "xlsx")?;
    assert_eq!(
        findings,
        vec![
            json!({"severity":"error","code":"xlsx_broken_reference","message":"Formula contains #REF!.","location":{"sheet":"Sheet1","cell":"B2"}})
        ]
    );
    Ok(())
}

#[test]
fn invalid_packages_fail_closed_and_invalid_geometry_is_located() -> Result<()> {
    let bytes = build(&report()?, "pptx", &|| false)?;
    let broken = repackage(&bytes, |parts| {
        let slide = parts.get_mut("ppt/slides/slide1.xml").unwrap();
        *slide = String::from_utf8_lossy(slide)
            .replacen(
                r#"<a:off x="731520" y="274320"/>"#,
                r#"<a:off x="-1" y="6858000"/>"#,
                1,
            )
            .into_bytes();
    })?;
    let findings = validate(&broken, "pptx")?;
    assert_eq!(findings[0]["code"], "pptx_negative_bounds");
    assert_eq!(findings[1]["code"], "pptx_out_of_bounds");
    assert_eq!(findings[1]["location"], json!({"slide":1,"shape":1}));
    let missing = repackage(&bytes, |parts| {
        parts.remove("ppt/media/image1.png");
    })?;
    let traversal = repackage(&bytes, |parts| {
        parts.insert("../outside.xml".to_owned(), vec![]);
    })?;
    let external = repackage(&bytes, |parts| {
        let rel = parts.get_mut("_rels/.rels").unwrap();
        *rel = String::from_utf8_lossy(rel)
            .replacen("Target=", r#"TargetMode="External" Target="#, 1)
            .into_bytes();
    })?;
    let dtd = repackage(&bytes, |parts| {
        parts.insert(
            "ppt/theme/theme1.xml".to_owned(),
            br#"<!DOCTYPE foo [<!ENTITY x "text">]><foo>&x;</foo>"#.to_vec(),
        );
    })?;
    for malformed in [&missing, &traversal, &external, &dtd, &bytes[1..].to_vec()] {
        assert_eq!(
            validate(malformed, "pptx")?[0]["code"],
            "artifact_parse_failed"
        );
    }
    assert!(normalized_sha256(&traversal).is_err());
    assert_eq!(
        validate(&bytes, "docx")?[0]["code"],
        "artifact_parse_failed"
    );
    assert_eq!(validate(&[], "docx")?[0]["code"], "empty_payload");
    Ok(())
}

#[test]
fn invalid_specs_and_mid_build_cancellation_never_return_partial_output() -> Result<()> {
    let mut image = picture(ImageFormat::Png)?;
    image["x_in"] = 12.0.into();
    assert!(build(&json!({"blocks":[image]}), "pptx", &|| false).is_err());
    image["mime_type"] = "image/jpeg".into();
    assert!(build(&json!({"blocks":[image]}), "docx", &|| false).is_err());
    for (spec, format) in [
        (json!({"slides":[],"blocks":[{}]}), "pptx"),
        (
            json!({"slides":[{"blocks":[{"type":"page_break"}]}]}),
            "pptx",
        ),
        (
            json!({"blocks":[{"type":"image","path":"mutable.png"}]}),
            "docx",
        ),
        (
            json!({"blocks":[{"type":"paragraph","text":"text\u{0}"}]}),
            "docx",
        ),
        (json!({"rows":[[{"object":true}]]}), "xlsx"),
        (json!({"blocks":[picture(ImageFormat::Png)?]}), "xlsx"),
        (json!({"blocks":[{"type":"unsupported"}]}), "docx"),
        (json!({"sheets":[]}), "xlsx"),
        (json!({"slides":[]}), "xlsx"),
    ] {
        assert!(build(&spec, format, &|| false).is_err());
    }
    for (format, spec) in [
        ("docx", report()?),
        ("pptx", report()?),
        ("xlsx", workbook()),
    ] {
        let polls = Cell::new(0);
        let error = build(&spec, format, &|| {
            polls.set(polls.get() + 1);
            polls.get() > 7
        })
        .unwrap_err();
        assert!(error.is::<crate::artifact_tools::Cancelled>());
    }
    Ok(())
}

#[test]
#[ignore = "requires the backend Python environment with python-docx, python-pptx, openpyxl"]
fn python_reopens_native_artifacts_and_rust_accepts_reference_documents() -> Result<()> {
    let backend = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../backend");
    let python = backend.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let mut word = report()?;
    word["blocks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"page_break"}));
    let slides = json!({"slides":[report()?,{"title":"Next","body":"Second slide"}]});
    let data = json!({"docx":word,"pptx":slides,"xlsx":workbook()});
    fs::write(root.join("input.json"), serde_json::to_vec(&data)?)?;
    for format in ["docx", "pptx", "xlsx"] {
        let payload = build(&data[format], format, &|| false)?;
        fs::write(root.join(format!("native.{format}")), &payload)?;
        fs::write(
            root.join(format!("native-{format}.sha256")),
            normalized_sha256(&payload)?,
        )?;
    }
    let run = Command::new(python)
        .current_dir(root)
        .args([
            "-B",
            "-I",
            "-c",
            r#"
import json, sys
from pathlib import Path
sys.path.insert(0,sys.argv[1])
from artifacts.builders import _docx, _pptx, _xlsx, normalized_sha256
from artifacts.validation import validate_payload
from docx import Document
from pptx import Presentation
from openpyxl import load_workbook
spec=json.loads(Path('input.json').read_text(encoding='utf-8'))
for kind,render in [('docx',_docx),('pptx',_pptx),('xlsx',_xlsx)]:
    data=Path('native.'+kind).read_bytes()
    assert normalized_sha256(kind,data)==Path('native-'+kind+'.sha256').read_text()
    status,findings,metrics=validate_payload(kind,data)
    assert status=='passed',(status,findings,metrics)
    reference=render(spec[kind])
    Path('reference.'+kind).write_bytes(reference)
    Path('reference-'+kind+'.sha256').write_text(normalized_sha256(kind,reference))
doc=Document('native.docx')
assert doc.core_properties.title==doc.paragraphs[0].text=='R&D <Q2> 研究'
assert doc.paragraphs[1].style.name=='Heading 2'
assert doc.paragraphs[3].style.name=='List Bullet'
assert doc.tables[0].style.name=='Table Grid'
assert doc.tables[0].cell(1,1).text=='0' and doc.tables[0].cell(1,2).text=='False'
assert doc.tables[0].cell(2,1).text==''
assert doc.inline_shapes[0].width==1828800
assert 'x = 1\n\tprint(x)' in [p.text for p in doc.paragraphs]
assert len(doc.sections)==1
slides=Presentation('native.pptx')
assert len(slides.slides)==2 and slides.slide_width==12191999
slide=slides.slides[0]
assert slide.shapes.title.text=='R&D <Q2> 研究'
table=next(shape.table for shape in slide.shapes if shape.has_table)
assert table.cell(1,2).text=='False' and table.cell(2,0).text=='Beta'
photo=next(shape for shape in slide.shapes if shape.name=='Blue & Green')
assert photo.image.size==(48,24) and photo.width==1828800
assert slides.slides[1].shapes[1].text=='Second slide'
book=load_workbook('native.xlsx',data_only=False)
assert book.sheetnames==['R&D_Team','r&d_Team1']
sheet=book.active
assert sheet.freeze_panes=='A2' and sheet.auto_filter.ref=='A1:D4'
assert sheet['A1'].font.bold and sheet['A1'].fill.fgColor.rgb.endswith('2C3E50')
assert sheet['B2'].value==0 and sheet['C2'].value is False and sheet['C3'].value is True
assert sheet['D2'].data_type=='f' and sheet['D2'].value=='=B2+1'
assert sheet['C4'].value=='=IF(B3<13,1,0)' and sheet['B4'].value=='  spaces  '
"#,
        ])
        .arg(&backend)
        .output()?;
    ensure!(
        run.status.success(),
        "Python Office compatibility check failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    for format in ["docx", "pptx", "xlsx"] {
        let bytes = fs::read(root.join(format!("reference.{format}")))?;
        assert_eq!(
            normalized_sha256(&bytes)?,
            fs::read_to_string(root.join(format!("reference-{format}.sha256")))?
        );
        let issues = validate(&bytes, format)?;
        assert!(issues.is_empty(), "{format}: {issues:?}");
    }
    Ok(())
}
