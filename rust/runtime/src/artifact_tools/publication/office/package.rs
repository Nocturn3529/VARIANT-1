use super::{check, escape, Picture, MAX_PACKAGE, MAX_PARTS, MIME, R, REL, TYPES};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    io::{Cursor, Write},
};
use zip::{write::SimpleFileOptions, CompressionMethod, DateTime, ZipWriter};

const DECLARATION: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;

#[derive(Default)]
pub(super) struct Relations {
    next: usize,
    entries: String,
}

impl Relations {
    pub fn link(&mut self, kind: &str, target: &str) -> String {
        self.next += 1;
        let id = format!("rId{}", self.next);
        let base = if kind == "metadata/core-properties" {
            REL
        } else {
            R
        };
        self.entries.push_str(&format!(
            r#"<Relationship Id="{id}" Type="{base}/{kind}" Target="{target}"/>"#
        ));
        id
    }
}

pub(super) struct Package<'a> {
    cancelled: &'a dyn Fn() -> bool,
    files: BTreeMap<String, Vec<u8>>,
    overrides: String,
    remaining: usize,
    images: usize,
}

impl<'a> Package<'a> {
    pub fn new(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            cancelled,
            files: BTreeMap::new(),
            overrides: String::new(),
            remaining: MAX_PACKAGE,
            images: 0,
        }
    }

    pub fn check(&self) -> Result<()> {
        check(self.cancelled)
    }

    pub fn check_size(&self, len: usize) -> Result<()> {
        self.check()?;
        ensure!(
            len <= self.remaining,
            "Office artifact exceeds output bound"
        );
        Ok(())
    }

    fn add(&mut self, name: &str, data: Vec<u8>) -> Result<()> {
        self.check_size(data.len())?;
        ensure!(
            self.files.len() < MAX_PARTS,
            "Office artifact exceeds part count bound"
        );
        self.remaining -= data.len();
        ensure!(
            self.files.insert(name.to_owned(), data).is_none(),
            "duplicate Office package part"
        );
        Ok(())
    }

    pub fn xml(&mut self, name: &str, kind: &str, body: String) -> Result<()> {
        if !kind.is_empty() {
            let mime = if kind.starts_with("application/") {
                ""
            } else {
                MIME
            };
            self.overrides.push_str(&format!(
                r#"<Override PartName="/{name}" ContentType="{mime}{kind}"/>"#
            ));
        }
        let mut data = Vec::with_capacity(DECLARATION.len() + body.len());
        data.extend_from_slice(DECLARATION.as_bytes());
        data.extend_from_slice(body.as_bytes());
        self.add(name, data)
    }

    pub fn rels(&mut self, source: &str, links: Relations) -> Result<()> {
        let name = if let Some((folder, file)) = source.rsplit_once('/') {
            format!("{folder}/_rels/{file}.rels")
        } else {
            format!("_rels/{source}.rels")
        };
        self.xml(
            &name,
            "",
            format!(
                r#"<Relationships xmlns="{REL}">{}</Relationships>"#,
                links.entries
            ),
        )
    }

    pub fn media(&mut self, directory: &str, image: Picture) -> Result<String> {
        self.images += 1;
        let path = format!("media/image{}.{}", self.images, image.extension);
        self.add(&format!("{directory}/{path}"), image.bytes)?;
        Ok(path)
    }

    pub fn finish(mut self, main: &str, title: &str) -> Result<Vec<u8>> {
        let mut root = Relations::default();
        root.link("officeDocument", main);
        root.link("metadata/core-properties", "docProps/core.xml");
        self.rels("", root)?;
        self.xml("docProps/core.xml","application/vnd.openxmlformats-package.core-properties+xml",format!(
            r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:title>{}</dc:title><dc:creator>VARIANT-1</dc:creator><dcterms:created xsi:type="dcterms:W3CDTF">2000-01-01T00:00:00Z</dcterms:created><dcterms:modified xsi:type="dcterms:W3CDTF">2000-01-01T00:00:00Z</dcterms:modified></cp:coreProperties>"#,escape(title)?
        ))?;
        let overrides = std::mem::take(&mut self.overrides);
        self.xml("[Content_Types].xml","",format!(
            r#"<Types xmlns="{TYPES}"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Default Extension="jpeg" ContentType="image/jpeg"/>{overrides}</Types>"#
        ))?;
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(DateTime::default())
            .unix_permissions(0o644);
        for (part, content) in self.files {
            check(self.cancelled)?;
            archive
                .start_file(part, options)
                .context("could not start Office package part")?;
            for chunk in content.chunks(64 * 1024) {
                check(self.cancelled)?;
                archive.write_all(chunk)?;
            }
        }
        let bytes = archive.finish()?.into_inner();
        check(self.cancelled)?;
        Ok(bytes)
    }
}
