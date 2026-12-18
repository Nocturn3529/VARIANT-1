use super::*;
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            &vec![42; (width * height * 3) as usize],
            width,
            height,
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

#[test]
fn tab_image_uses_safe_filenames_and_existing_attachment_limits() {
    let bytes = png(12, 9);
    let mut files = Files::default();
    files
        .add(vec![
            File::from_bytes("TAB IMAGE 1.png", b"note".to_vec()).unwrap(),
        ])
        .unwrap();
    for n in 2..=5 {
        let name = filename(&files).unwrap();
        assert_eq!(name, format!("Tab image {n}.png"));
        let result = prepare(&name, &bytes).unwrap();
        assert_eq!(result.size, [12, 9]);
        assert_eq!(result.preview.resolution(), [12, 9]);
        assert!(result.file.chip.image);
        files.add(vec![result.file]).unwrap();
    }
    assert!(filename(&files).is_none());
    files.remove(1);
    assert_eq!(filename(&files).unwrap(), "Tab image 2.png");
}

#[test]
fn tab_image_rejects_malformed_or_oversized_pixels_and_scales_preview_only() {
    for invalid in [
        b"not an image".to_vec(),
        png(3841, 1),
        png(1, 2161),
        png(12, 12)[..24].to_vec(),
    ] {
        assert!(prepare("Tab image 1.png", &invalid).is_none());
    }
    let result = prepare("Tab image 1.png", &png(2000, 200)).unwrap();
    assert_eq!(result.size, [2000, 200]);
    assert_eq!(result.preview.resolution(), [1280, 128]);
}
