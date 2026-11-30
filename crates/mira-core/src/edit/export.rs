//! 编辑结果的编码与保存。
//!
//! 只允许写回 Mira 能稳定编码的格式；GIF/ICO 等格式在 E0 里走“另存为 PNG”，
//! 避免把多帧/多尺寸容器悄悄压成单帧。

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use image::codecs::bmp::BmpEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage, RgbaImage};

use crate::{Error, Result};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SaveFormat {
    Png,
    Jpeg,
    Webp,
    Bmp,
}

impl SaveFormat {
    pub fn extension(self) -> &'static str {
        match self {
            SaveFormat::Png => "png",
            SaveFormat::Jpeg => "jpg",
            SaveFormat::Webp => "webp",
            SaveFormat::Bmp => "bmp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SaveFormat::Png => "PNG",
            SaveFormat::Jpeg => "JPEG",
            SaveFormat::Webp => "WebP",
            SaveFormat::Bmp => "BMP",
        }
    }
}

/// 按扩展名判断能否原地保存。
pub fn format_for_path(path: &Path) -> Option<SaveFormat> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some(SaveFormat::Png),
        "jpg" | "jpeg" => Some(SaveFormat::Jpeg),
        "webp" => Some(SaveFormat::Webp),
        "bmp" => Some(SaveFormat::Bmp),
        _ => None,
    }
}

pub fn can_save_path(path: &Path) -> bool {
    format_for_path(path).is_some()
}

/// 把编辑结果写入指定路径。JPEG/BMP 先铺白底，避免透明区域变黑。
///
/// 先写同目录临时文件，编码成功后再替换目标；这样编码中途失败不会把
/// 原图截成半截。
pub fn save(image: &RgbaImage, path: &Path) -> Result<()> {
    let format = format_for_path(path).ok_or_else(|| {
        Error::Edit(format!(
            "不支持写回 {} 格式，请另存为 PNG/JPEG/WebP/BMP",
            path.extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("该")
        ))
    })?;

    let temp = temp_path(path, format);
    let result = write_temp(image, &temp, format);
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(Error::Edit(format!("写入 {} 失败：{error}", path.display())));
    }
    Ok(())
}

fn temp_path(path: &Path, format: SaveFormat) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "image".to_owned());
    let serial = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    path.with_file_name(format!(
        ".{name}.mira-{}-{serial}.{}",
        std::process::id(),
        format.extension()
    ))
}

fn write_temp(image: &RgbaImage, path: &Path, format: SaveFormat) -> Result<()> {
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    match format {
        SaveFormat::Png => PngEncoder::new(&mut writer)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                ExtendedColorType::Rgba8,
            )
            .map_err(|error| Error::Edit(format!("PNG 编码失败：{error}")))?,
        SaveFormat::Jpeg => {
            let rgb = flatten_white(image);
            JpegEncoder::new_with_quality(&mut writer, 92)
                .encode_image(&rgb)
                .map_err(|error| Error::Edit(format!("JPEG 编码失败：{error}")))?;
        }
        SaveFormat::Webp => WebPEncoder::new_lossless(&mut writer)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                ExtendedColorType::Rgba8,
            )
            .map_err(|error| Error::Edit(format!("WebP 编码失败：{error}")))?,
        SaveFormat::Bmp => {
            let rgb = flatten_white(image);
            BmpEncoder::new(&mut writer)
                .encode(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    ExtendedColorType::Rgb8,
                )
                .map_err(|error| Error::Edit(format!("BMP 编码失败：{error}")))?;
        }
    }
    writer.flush()?;
    drop(writer);
    Ok(())
}

fn flatten_white(image: &RgbaImage) -> RgbImage {
    let mut rgb = RgbImage::new(image.width(), image.height());
    for (x, y, pixel) in image.enumerate_pixels() {
        let alpha = pixel[3] as f32 / 255.0;
        let blend = |channel: u8| {
            (channel as f32 * alpha + 255.0 * (1.0 - alpha)).round().clamp(0.0, 255.0) as u8
        };
        rgb.put_pixel(x, y, Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]));
    }
    rgb
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    fn temp_path(extension: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "mira-export-{}-{}.{extension}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn sample() -> RgbaImage {
        let mut image = RgbaImage::new(3, 2);
        image.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        image.put_pixel(2, 1, Rgba([0, 0, 0, 0]));
        image
    }

    #[test]
    fn png_round_trips_with_alpha() {
        let path = temp_path("png");
        save(&sample(), &path).unwrap();
        let decoded = image::open(&path).unwrap().to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (3, 2));
        assert_eq!(decoded.get_pixel(0, 0), &Rgba([255, 0, 0, 255]));
        assert_eq!(decoded.get_pixel(2, 1)[3], 0);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn jpeg_flattens_transparency_to_white() {
        let path = temp_path("jpg");
        save(&sample(), &path).unwrap();
        let decoded = image::open(&path).unwrap().to_rgb8();
        let white = decoded.get_pixel(2, 1);
        assert!(white[0] > 240 && white[1] > 240 && white[2] > 240);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn existing_file_is_replaced_only_after_encoding() {
        let path = temp_path("png");
        std::fs::write(&path, b"stale").unwrap();
        save(&sample(), &path).unwrap();
        let decoded = image::open(&path).unwrap().to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (3, 2));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn unsupported_extension_is_rejected() {
        let path = temp_path("gif");
        assert!(!can_save_path(&path));
        assert!(save(&sample(), &path).is_err());
    }
}
