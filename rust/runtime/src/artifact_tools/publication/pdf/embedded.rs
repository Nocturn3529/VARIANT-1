use super::{deflate, fonts};
use anyhow::{ensure, Context, Result};
use pdf_writer::{
    types::{CidFontType, FontFlags, SystemInfo, UnicodeCmap},
    Filter, Finish, Name, Pdf, Rect, Ref, Str,
};
use std::collections::BTreeMap;
use subsetter::{subset, GlyphRemapper};

pub(super) const NAMES: [Name<'static>; fonts::COUNT] = [
    Name(b"FR"),
    Name(b"FB"),
    Name(b"KR"),
    Name(b"KB"),
    Name(b"AR"),
    Name(b"AB"),
    Name(b"XR"),
    Name(b"XB"),
];
const BASES: [Name<'static>; fonts::COUNT] = [
    Name(b"VARAAA+Variant1CJK-Regular"),
    Name(b"VARAAB+Variant1CJK-Bold"),
    Name(b"VARAAC+Variant1CJKKR-Regular"),
    Name(b"VARAAD+Variant1CJKKR-Bold"),
    Name(b"VARAAE+Supplement-Regular"),
    Name(b"VARAAF+Supplement-Bold"),
    Name(b"VARAAG+Fallback-Regular"),
    Name(b"VARAAH+Fallback-Bold"),
];

pub(super) struct Font {
    pub reference: Ref,
    characters: BTreeMap<char, u16>,
    glyphs: Vec<(char, fonts::Glyph)>,
}

impl Font {
    pub fn new(reference: Ref) -> Self {
        Self {
            reference,
            characters: BTreeMap::new(),
            glyphs: Vec::new(),
        }
    }

    pub fn cid(&mut self, ch: char, glyph: fonts::Glyph) -> Result<u16> {
        if let Some(id) = self.characters.get(&ch) {
            return Ok(*id);
        }
        let id = u16::try_from(self.glyphs.len() + 1)?;
        self.characters.insert(ch, id);
        self.glyphs.push((ch, glyph));
        Ok(id)
    }

    pub fn embed(self, pdf: &mut Pdf, next: &mut Ref, index: usize) -> Result<()> {
        if self.glyphs.is_empty() {
            return Ok(());
        }
        let face = fonts::face(index)?;
        let label = BASES[index];
        let mut unicode = UnicodeCmap::<u16>::new(
            label,
            SystemInfo {
                registry: Str(b"Adobe"),
                ordering: Str(b"UCS"),
                supplement: 0,
            },
        );
        let mut remap = GlyphRemapper::new();
        let mut lookup = vec![0, 0];
        let mut widths = Vec::with_capacity(self.glyphs.len());
        for (cid, (ch, glyph)) in self.glyphs.into_iter().enumerate() {
            ensure!(glyph.font == index, "inconsistent font selection");
            unicode.pair((cid + 1) as u16, ch);
            lookup.extend(remap.remap(glyph.id.0).to_be_bytes());
            widths.push(glyph.width * 1000.0);
        }
        let embedded = subset(fonts::bytes(index).context("missing face")?, 0, &remap)
            .map_err(|_| anyhow::anyhow!("font subsetting failed"))?;
        let checked = ttf_parser::Face::parse(&embedded, 0)
            .ok()
            .context("invalid embedded TrueType font")?;
        ensure!(
            lookup
                .as_chunks::<2>()
                .0
                .iter()
                .all(|g| u16::from_be_bytes(*g) < checked.number_of_glyphs()),
            "embedded font lacks a requested glyph"
        );
        let cid = next.bump();
        let descriptor = next.bump();
        let fontfile = next.bump();
        let mapping = next.bump();
        let to_unicode = next.bump();
        pdf.type0_font(self.reference)
            .base_font(label)
            .encoding_predefined(Name(b"Identity-H"))
            .descendant_font(cid)
            .to_unicode(to_unicode);
        let mut descendant = pdf.cid_font(cid);
        descendant
            .subtype(CidFontType::Type2)
            .base_font(label)
            .system_info(SystemInfo {
                registry: Str(b"Adobe"),
                ordering: Str(b"Identity"),
                supplement: 0,
            })
            .font_descriptor(descriptor)
            .cid_to_gid_map_stream(mapping);
        descendant.widths().consecutive(1, widths);
        descendant.finish();
        let unit = 1000.0 / f32::from(face.units_per_em());
        let scale = |value: i16| f32::from(value) * unit;
        let bounds = face.global_bounding_box();
        let bold = index % 2 == 1;
        pdf.font_descriptor(descriptor)
            .name(label)
            .flags(FontFlags::SYMBOLIC)
            .bbox(Rect::new(
                scale(bounds.x_min),
                scale(bounds.y_min),
                scale(bounds.x_max),
                scale(bounds.y_max),
            ))
            .italic_angle(0.0)
            .ascent(scale(face.ascender()))
            .descent(scale(face.descender()))
            .cap_height(scale(face.capital_height().unwrap_or(face.ascender())))
            .weight(if bold { 700 } else { 400 })
            .stem_v(if bold { 120.0 } else { 80.0 })
            .font_file2(fontfile);
        pdf.stream(fontfile, &deflate(&embedded)?)
            .filter(Filter::FlateDecode)
            .pair(Name(b"Length1"), i32::try_from(embedded.len())?);
        pdf.stream(mapping, &deflate(&lookup)?)
            .filter(Filter::FlateDecode);
        pdf.stream(to_unicode, &deflate(&unicode.finish())?)
            .filter(Filter::FlateDecode);
        Ok(())
    }
}
