use crate::review::sha256;
use image::{ImageFormat, ImageResult};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::mpsc, thread, time::Duration};

fn inspect(bytes: &[u8]) -> ImageResult<Value> {
    let image = image::load_from_memory_with_format(bytes, ImageFormat::Png)?.into_rgb8();
    let center = image.get_pixel(image.width() / 2, image.height() / 2);
    Ok(json!({"sha256": sha256(bytes), "rgb": center.0}))
}

fn save_sample(path: PathBuf) -> ImageResult<()> {
    let sample = inspect(&fs::read(&path)?)?;
    fs::write(path.with_extension("png.json"), sample.to_string())?;
    Ok(())
}

pub(super) fn record(path: PathBuf) {
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = send.send(save_sample(path));
    });
    receive
        .recv_timeout(Duration::from_secs(5))
        .expect("tab preview decoder did not finish within five seconds")
        .expect("decode the saved tab preview PNG");
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use std::io::Cursor;

    #[test]
    fn sample_reports_the_actual_center_and_digest() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("tab-image.png");
        let mut image = RgbImage::from_pixel(4, 3, Rgb([0, 0, 255]));
        image.put_pixel(2, 1, Rgb([255, 0, 0]));
        image.save(&path).unwrap();
        record(path.clone());
        let sample: Value =
            serde_json::from_slice(&fs::read(path.with_extension("png.json")).unwrap()).unwrap();
        assert_eq!(sample["rgb"], json!([255, 0, 0]));
        assert_eq!(sample["sha256"], sha256(&fs::read(path).unwrap()));
    }

    #[test]
    fn header_alone_truncated_pixels_and_jpeg_are_rejected() {
        let image = RgbImage::new(8, 8);
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).unwrap();
        let bytes = png.into_inner();
        let data = bytes.windows(4).position(|v| v == b"IDAT").unwrap();
        assert!(inspect(&bytes[..8]).is_err());
        assert!(inspect(&bytes[..data + 5]).is_err());
        let mut jpeg = Cursor::new(Vec::new());
        image.write_to(&mut jpeg, ImageFormat::Jpeg).unwrap();
        assert!(inspect(jpeg.get_ref()).is_err());
    }
}
