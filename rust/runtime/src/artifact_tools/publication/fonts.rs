use anyhow::{Context, Result};
use std::sync::OnceLock;
use ttf_parser::{Face, GlyphId};

const DATA: [&[u8]; 4] = [
    include_bytes!("../../../../../backend/artifacts/fonts/Variant1CJK-Regular.ttf"),
    include_bytes!("../../../../../backend/artifacts/fonts/Variant1CJK-Bold.ttf"),
    include_bytes!("../../../../../backend/artifacts/fonts/Variant1CJKKR-Regular.ttf"),
    include_bytes!("../../../../../backend/artifacts/fonts/Variant1CJKKR-Bold.ttf"),
];

pub(super) const COUNT: usize = 8;

#[cfg(target_os = "macos")]
const FALLBACK: [&str; 4] = [
    "/System/Library/Fonts/Supplemental/Arial.ttf",
    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
    "/Library/Fonts/Arial Unicode.ttf",
    "/System/Library/Fonts/Supplemental/Devanagari Sangam MN.ttc",
];
#[cfg(windows)]
const FALLBACK: [&str; 4] = [
    r"C:\Windows\Fonts\segoeui.ttf",
    r"C:\Windows\Fonts\segoeuib.ttf",
    r"C:\Windows\Fonts\Nirmala.ttf",
    r"C:\Windows\Fonts\NirmalaB.ttf",
];
#[cfg(not(any(windows, target_os = "macos")))]
const FALLBACK: [&str; 4] = [
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansDevanagari-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansDevanagari-Bold.ttf",
];

pub(super) fn bytes(index: usize) -> Option<&'static [u8]> {
    static EXTRA: [OnceLock<Option<Vec<u8>>>; 4] = [const { OnceLock::new() }; 4];
    if index < DATA.len() {
        return Some(DATA[index]);
    }
    let i = index - DATA.len();
    EXTRA[i]
        .get_or_init(|| {
            use std::io::Read;
            let file = std::fs::File::open(FALLBACK[i]).ok()?;
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
                return None;
            }
            let mut bytes = vec![];
            file.take(32 * 1024 * 1024).read_to_end(&mut bytes).ok()?;
            let face = Face::parse(&bytes, 0).ok()?;
            if face.tables().glyf.is_some()
                && face.is_outline_embedding_allowed()
                && face.is_subsetting_allowed()
                && matches!(
                    face.permissions(),
                    Some(
                        ttf_parser::Permissions::Installable
                            | ttf_parser::Permissions::Editable
                            | ttf_parser::Permissions::PreviewAndPrint
                    )
                )
            {
                Some(bytes)
            } else {
                None
            }
        })
        .as_deref()
}

pub(super) fn face(index: usize) -> Result<&'static Face<'static>> {
    static FACES: [OnceLock<Option<Face<'static>>>; COUNT] = [const { OnceLock::new() }; COUNT];
    FACES[index]
        .get_or_init(|| Face::parse(bytes(index)?, 0).ok())
        .as_ref()
        .context("invalid font")
}

#[derive(Clone, Copy)]
pub(super) struct Glyph {
    pub font: usize,
    pub id: GlyphId,
    pub width: f32,
}

pub(super) fn find(ch: char, strong: bool) -> Result<Option<Glyph>> {
    for i in 0..COUNT {
        let i = if strong { i ^ 1 } else { i };
        if !strong && i % 2 != 0 && i != 7 {
            continue;
        }
        if i >= DATA.len() && bytes(i).is_none() {
            continue;
        }
        let font = face(i)?;
        if let Some(id) = font.glyph_index(ch).filter(|id| id.0 != 0) {
            let width = f32::from(font.glyph_hor_advance(id).context("missing glyph width")?)
                / f32::from(font.units_per_em());
            return Ok(Some(Glyph { font: i, id, width }));
        }
    }
    Ok(None)
}
