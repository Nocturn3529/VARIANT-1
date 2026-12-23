use super::MAX_BYTES;
use anyhow::{ensure, Context, Result};
use flate2::bufread::ZlibDecoder;
use std::{collections::HashMap, io::Read, str::from_utf8};

fn field<'a>(dict: &'a str, key: &str) -> Result<&'a str> {
    let mut hits = dict
        .lines()
        .filter_map(|line| line.trim().strip_prefix(key)?.strip_prefix(' '));
    let value = hits.next().context("missing PDF field")?;
    ensure!(hits.next().is_none(), "duplicate PDF field");
    Ok(value)
}

fn reference(value: &str) -> Result<usize> {
    Ok(value
        .strip_suffix(" 0 R")
        .context("invalid PDF reference")?
        .parse()?)
}

struct Document<'a> {
    objects: Vec<&'a [u8]>,
    tree: usize,
    remaining: usize,
}

impl<'a> Document<'a> {
    fn open(data: &'a [u8]) -> Result<Self> {
        ensure!(
            data.len() <= MAX_BYTES && data.starts_with(b"%PDF-"),
            "invalid PDF payload"
        );
        let mut tail = data.rsplit(|b| *b == b'\n');
        ensure!(tail.next() == Some(b"%%EOF".as_slice()), "incomplete PDF");
        let xref: usize = from_utf8(tail.next().context("missing PDF xref")?)?.parse()?;
        ensure!(
            tail.next() == Some(b"startxref".as_slice()),
            "invalid PDF trailer"
        );
        let table = data
            .get(xref..)
            .filter(|v| v.len() <= 512 * 1024)
            .context("invalid PDF xref offset")?;
        let (entries, trailer) = from_utf8(table)?
            .split_once("trailer\n")
            .context("missing PDF trailer")?;
        let mut lines = entries
            .strip_prefix("xref\n0 ")
            .context("unsupported PDF xref")?
            .lines();
        let size = lines
            .next()
            .context("missing PDF xref size")?
            .parse::<usize>()?;
        ensure!(
            size <= 16_384 && field(trailer, "/Size")?.parse::<usize>()? == size,
            "invalid PDF xref size"
        );
        let mut offsets = Vec::new();
        for id in 0..size {
            let row = lines.next().context("short PDF xref")?;
            if row.ends_with(" f") {
                continue;
            }
            let start: usize = row
                .strip_suffix(" 00000 n")
                .context("invalid PDF xref entry")?
                .parse()?;
            offsets.push((start, id));
        }
        ensure!(lines.next().is_none(), "extra PDF xref entries");
        offsets.sort_unstable();
        let mut objects = vec![&[][..]; size];
        let mut end = xref;
        for (start, id) in offsets.into_iter().rev() {
            let header = format!("{id} 0 obj\n");
            objects[id] = data
                .get(start..end)
                .and_then(|d| d.strip_prefix(header.as_bytes()))
                .and_then(|d| d.strip_suffix(b"\nendobj\n\n"))
                .context("invalid PDF object boundary")?;
            end = start;
        }
        let mut document = Self {
            objects,
            tree: 0,
            remaining: 512 * 1024 * 1024,
        };
        let root = document.dictionary(reference(field(trailer, "/Root")?)?)?;
        ensure!(field(root, "/Type")? == "/Catalog", "invalid PDF root");
        document.tree = reference(field(root, "/Pages")?)?;
        Ok(document)
    }

    fn object(&self, id: usize) -> Result<&'a [u8]> {
        self.objects
            .get(id)
            .copied()
            .filter(|v| !v.is_empty())
            .context("unresolved PDF reference")
    }

    fn dictionary(&self, id: usize) -> Result<&'a str> {
        let bytes = self.object(id)?;
        ensure!(
            bytes.len() <= 128 * 1024 && bytes.starts_with(b"<<") && bytes.ends_with(b">>"),
            "invalid PDF dictionary"
        );
        Ok(from_utf8(bytes)?)
    }

    fn stream(&mut self, id: usize, limit: usize) -> Result<Vec<u8>> {
        let object = self.object(id)?;
        let at = object
            .windows(8)
            .take(256)
            .position(|s| s == b"\nstream\n")
            .context("missing PDF stream")?;
        let dict = from_utf8(&object[..at])?;
        let payload = object[at + 8..]
            .strip_suffix(b"\nendstream")
            .context("invalid PDF stream")?;
        ensure!(
            field(dict, "/Filter")? == "/FlateDecode"
                && field(dict, "/Length")?.parse::<usize>()? == payload.len(),
            "unsupported PDF stream"
        );
        let mut decoder = ZlibDecoder::new(payload);
        let mut result = Vec::new();
        let bound = limit.min(self.remaining);
        decoder
            .by_ref()
            .take(bound as u64 + 1)
            .read_to_end(&mut result)?;
        ensure!(
            result.len() <= bound && decoder.total_in() == payload.len() as u64,
            "invalid PDF stream size"
        );
        self.remaining -= result.len();
        Ok(result)
    }
}

fn hex_word(input: &str) -> Result<u16> {
    let digits = input
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .filter(|s| s.len() == 4)
        .context("invalid PDF Unicode mapping")?;
    Ok(u16::from_str_radix(digits, 16)?)
}

fn unicode_map(doc: &mut Document<'_>, font: usize) -> Result<Vec<char>> {
    let face = doc.dictionary(font)?;
    ensure!(
        field(face, "/Subtype")? == "/Type0" && field(face, "/Encoding")? == "/Identity-H",
        "unsupported PDF font"
    );
    let data = doc.stream(reference(field(face, "/ToUnicode")?)?, 2 * 1024 * 1024)?;
    let (_, body) = from_utf8(&data)?
        .split_once("endcodespacerange\n")
        .context("invalid PDF codespace")?;
    let mut lines = body.lines();
    let mut codes = Vec::new();
    loop {
        let line = lines.next().context("unterminated PDF Unicode map")?;
        if line == "endcmap" {
            return Ok(codes);
        }
        let count = line
            .strip_suffix(" beginbfchar")
            .context("unsupported PDF Unicode map")?
            .parse::<usize>()?;
        ensure!((1..=100).contains(&count), "invalid PDF Unicode group");
        for _ in 0..count {
            let (cid, unicode) = lines
                .next()
                .and_then(|line| line.split_once(' '))
                .context("missing PDF mapping")?;
            ensure!(
                usize::from(hex_word(cid)?) == codes.len() + 1,
                "ambiguous PDF character mapping"
            );
            codes.push(
                char::from_u32(u32::from(hex_word(unicode)?)).context("invalid PDF character")?,
            );
        }
        ensure!(
            lines.next() == Some("endbfchar"),
            "incomplete PDF Unicode map"
        );
    }
}

fn decode(value: &str, out: &mut Vec<u8>) -> Result<()> {
    ensure!(
        value.is_ascii() && value.len() <= 32_770,
        "invalid PDF text span"
    );
    out.clear();
    if let Some(hex) = value.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        ensure!(hex.len().is_multiple_of(4), "partial PDF hex character");
        for pair in hex.as_bytes().as_chunks::<2>().0 {
            out.push(u8::from_str_radix(from_utf8(pair)?, 16)?);
        }
    } else {
        let literal = value
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .context("invalid PDF text literal")?;
        let mut bytes = literal.bytes();
        let mut depth = 0;
        while let Some(byte) = bytes.next() {
            out.push(match byte {
                b'\\' => match bytes.next().context("partial PDF escape")? {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'b' => 8,
                    b'f' => 12,
                    c @ (b'(' | b')' | b'\\') => c,
                    c @ b'0'..=b'3' => {
                        let high = bytes.next().context("partial PDF octal")?;
                        let low = bytes.next().context("partial PDF octal")?;
                        u8::from_str_radix(from_utf8(&[c, high, low])?, 8)?
                    }
                    _ => anyhow::bail!("unsupported PDF escape"),
                },
                b'(' => {
                    depth += 1;
                    byte
                }
                b')' => {
                    depth -= 1;
                    ensure!(depth >= 0, "invalid PDF text literal");
                    byte
                }
                c => c,
            });
        }
        ensure!(
            depth == 0 && out.len().is_multiple_of(2),
            "partial PDF character"
        );
    }
    Ok(())
}

fn page_text(
    stream: &[u8],
    fonts: &HashMap<&str, usize>,
    maps: &HashMap<usize, Vec<char>>,
    counts: &mut HashMap<char, usize>,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool> {
    let mut in_text = false;
    let mut visible = false;
    let mut face = None;
    let mut bytes = Vec::new();
    for (index, line) in from_utf8(stream)?.lines().enumerate() {
        if index.is_multiple_of(256) {
            ensure!(!cancelled(), "PDF publication cancelled");
        }
        match line {
            "BT" if !in_text => in_text = true,
            "ET" if in_text => {
                in_text = false;
                face = None;
            }
            "q" | "Q" if !in_text => {}
            _ if !in_text && (line.ends_with(" cm") || line.ends_with(" Do")) => {}
            _ if in_text && line.ends_with(" Td") => {}
            _ if in_text && line.ends_with(" Tf") => {
                let (name, _) = line.split_once(' ').context("invalid PDF font selection")?;
                face = Some(
                    fonts
                        .get(name)
                        .and_then(|id| maps.get(id))
                        .context("missing PDF font resource")?,
                );
            }
            _ if in_text && line.ends_with(" Tj") => {
                let map = face.context("missing PDF text font")?;
                decode(&line[..line.len() - 3], &mut bytes)?;
                for pair in bytes.as_chunks::<2>().0 {
                    let cid = usize::from(u16::from_be_bytes(*pair));
                    let ch = cid
                        .checked_sub(1)
                        .and_then(|i| map.get(i))
                        .context("unmapped PDF character")?;
                    visible |= !ch.is_whitespace();
                    if let Some(needed) = counts.get_mut(ch) {
                        *needed = needed.saturating_sub(1);
                    }
                }
            }
            _ => anyhow::bail!("unexpected PDF content operation"),
        }
    }
    ensure!(!in_text, "unterminated PDF text");
    Ok(visible)
}

pub(super) fn pages(
    data: &[u8],
    cancelled: &dyn Fn() -> bool,
    counts: &mut HashMap<char, usize>,
) -> Result<Vec<bool>> {
    let mut doc = Document::open(data)?;
    let tree = doc.dictionary(doc.tree)?;
    ensure!(field(tree, "/Type")? == "/Pages", "invalid PDF page tree");
    let count = field(tree, "/Count")?.parse::<usize>()?;
    ensure!((1..=4096).contains(&count), "invalid PDF page count");
    let kids = field(tree, "/Kids")?
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .context("invalid PDF pages")?;
    let mut page_ids = kids.split_ascii_whitespace();
    let mut pages = Vec::with_capacity(count);
    let mut seen = std::collections::HashSet::new();
    let mut maps = HashMap::new();
    for _ in 0..count {
        ensure!(!cancelled(), "PDF publication cancelled");
        let id = page_ids
            .next()
            .context("missing PDF page")?
            .parse::<usize>()?;
        ensure!(
            seen.insert(id) && page_ids.next() == Some("0") && page_ids.next() == Some("R"),
            "invalid PDF page"
        );
        let page = doc.dictionary(id)?;
        ensure!(
            field(page, "/Type")? == "/Page" && reference(field(page, "/Parent")?)? == doc.tree,
            "misplaced PDF page"
        );
        let mut fonts = HashMap::new();
        if let Some((_, rest)) = page.split_once("/Font <<") {
            let entries = rest
                .split_once(">>")
                .context("unterminated PDF font resources")?
                .0;
            for line in entries.trim().lines() {
                let (name, value) = line
                    .trim()
                    .split_once(' ')
                    .context("invalid PDF font resource")?;
                let font = reference(value)?;
                ensure!(
                    fonts.insert(name, font).is_none() && fonts.len() <= super::fonts::COUNT,
                    "ambiguous PDF font resource"
                );
                if let std::collections::hash_map::Entry::Vacant(slot) = maps.entry(font) {
                    slot.insert(unicode_map(&mut doc, font)?);
                }
            }
        }
        ensure!(maps.len() <= super::fonts::COUNT, "too many PDF fonts");
        let content = doc.stream(reference(field(page, "/Contents")?)?, 16 * 1024 * 1024)?;
        pages.push(page_text(&content, &fonts, &maps, counts, cancelled)?);
    }
    ensure!(page_ids.next().is_none(), "extra PDF pages");
    Ok(pages)
}
