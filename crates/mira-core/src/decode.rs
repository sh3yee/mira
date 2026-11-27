use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use image::{ImageReader, RgbaImage};

use crate::{Error, Result};

/// 图片的逻辑尺寸（已按 EXIF 方向校正，宽高可能和像素存储方向相反）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

impl ImageSize {
    pub fn pixels(self) -> u64 {
        self.width as u64 * self.height as u64
    }

    pub fn as_f32(self) -> (f32, f32) {
        (self.width as f32, self.height as f32)
    }
}

/// 只读文件头拿尺寸（不做完整解码），并按 EXIF 方向交换宽高。
/// 用于开窗时按图片比例定窗口大小，耗时 < 1ms。
pub fn probe(path: impl AsRef<Path>) -> Result<ImageSize> {
    let path = path.as_ref();
    let reader = ImageReader::open(path)
        .map_err(|e| Error::Decode(e.to_string()))?
        .with_guessed_format()
        .map_err(|e| Error::Decode(e.to_string()))?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|e| Error::Decode(e.to_string()))?;

    Ok(if swaps_axes(read_orientation(path)) {
        ImageSize { width: height, height: width }
    } else {
        ImageSize { width, height }
    })
}

/// 完整解码为 RGBA8，并应用 EXIF 方向（手机竖拍照片靠它才不会横躺）。
pub fn decode(path: impl AsRef<Path>) -> Result<RgbaImage> {
    let path = path.as_ref();
    let image = ImageReader::open(path)
        .map_err(|e| Error::Decode(e.to_string()))?
        .with_guessed_format()
        .map_err(|e| Error::Decode(e.to_string()))?
        .decode()
        .map_err(|e| Error::Decode(e.to_string()))?
        .to_rgba8();

    Ok(apply_orientation(image, read_orientation(path)))
}

/// 读 EXIF Orientation（1–8）。读不到就当 1（正常）。
fn read_orientation(path: &Path) -> u32 {
    use exif::{In, Reader, Tag};

    let Ok(file) = File::open(path) else {
        return 1;
    };
    let mut reader = BufReader::new(file);
    let Ok(exif) = Reader::new().read_from_container(&mut reader) else {
        return 1;
    };
    exif.get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .unwrap_or(1)
}

fn swaps_axes(orientation: u32) -> bool {
    (5..=8).contains(&orientation)
}

fn apply_orientation(image: RgbaImage, orientation: u32) -> RgbaImage {
    use image::imageops;

    match orientation {
        2 => imageops::flip_horizontal(&image),
        3 => imageops::rotate180(&image),
        4 => imageops::flip_vertical(&image),
        // 5 = 沿主对角线转置；7 = 沿副对角线转置
        5 => imageops::flip_horizontal(&imageops::rotate90(&image)),
        6 => imageops::rotate90(&image),
        7 => imageops::flip_vertical(&imageops::rotate90(&image)),
        8 => imageops::rotate270(&image),
        _ => image,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn tiny() -> RgbaImage {
        // 2x1：左红右蓝
        let mut img = RgbaImage::new(2, 1);
        img.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        img.put_pixel(1, 0, Rgba([0, 0, 255, 255]));
        img
    }

    #[test]
    fn orientation_swaps_dimensions() {
        assert!(swaps_axes(6));
        assert!(swaps_axes(8));
        assert!(!swaps_axes(1));
        assert!(!swaps_axes(3));
    }

    #[test]
    fn rotate90_turns_landscape_into_portrait() {
        let rotated = apply_orientation(tiny(), 6);
        assert_eq!(rotated.dimensions(), (1, 2));
        // 顺时针 90°：原来的左边（红）转到顶部
        assert_eq!(rotated.get_pixel(0, 0), &Rgba([255, 0, 0, 255]));
    }

    #[test]
    fn orientation_one_is_identity() {
        assert_eq!(apply_orientation(tiny(), 1), tiny());
    }
}
