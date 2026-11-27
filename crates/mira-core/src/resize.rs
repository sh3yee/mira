use fast_image_resize as fr;
use image::RgbaImage;

use crate::{Error, Result};

/// 纹理长边上限（D3D11 上限 16384，留余量）。
pub const MAX_TEXTURE_SIDE: u32 = 8192;

/// 纹理按视口长边的倍数采样：2× 保证小幅放大不糊，又不至于把 50MP 塞给 GPU。
pub const SUPERSAMPLE: f32 = 2.0;

/// 根据源尺寸和视口算出纹理尺寸。源比目标还小就原样返回（绝不放大）。
pub fn target_size(src: (u32, u32), viewport: (u32, u32)) -> (u32, u32) {
    let (width, height) = src;
    let long = width.max(height) as f32;
    if long <= 0.0 {
        return src;
    }

    let target_long = (viewport.0.max(viewport.1) as f32 * SUPERSAMPLE)
        .min(MAX_TEXTURE_SIDE as f32)
        .min(long);

    if target_long >= long {
        return src;
    }

    let scale = target_long / long;
    let tw = ((width as f32 * scale).round() as u32).max(1);
    let th = ((height as f32 * scale).round() as u32).max(1);
    (tw, th)
}

/// Lanczos3 降采样到视口纹理。输入所有权移入，避免多留一份原图。
pub fn fit_to_viewport(src: RgbaImage, viewport: (u32, u32)) -> Result<RgbaImage> {
    let (width, height) = src.dimensions();
    let (tw, th) = target_size((width, height), viewport);
    if (tw, th) == (width, height) {
        return Ok(src);
    }

    let src_image = fr::images::Image::from_vec_u8(width, height, src.into_raw(), fr::PixelType::U8x4)
        .map_err(|e| Error::Resize(e.to_string()))?;
    let mut dst = fr::images::Image::new(tw, th, fr::PixelType::U8x4);
    let mut resizer = fr::Resizer::new();
    resizer
        .resize(&src_image, &mut dst, None)
        .map_err(|e| Error::Resize(e.to_string()))?;

    RgbaImage::from_raw(tw, th, dst.into_vec())
        .ok_or_else(|| Error::Resize("输出缓冲区尺寸不匹配".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_images_are_not_upscaled() {
        assert_eq!(target_size((800, 600), (3840, 2160)), (800, 600));
    }

    #[test]
    fn huge_images_shrink_to_two_viewports() {
        // 视口 1920×1080 → 目标长边 3840
        assert_eq!(target_size((8000, 6000), (1920, 1080)), (3840, 2880));
    }

    #[test]
    fn texture_side_is_capped() {
        let (w, h) = target_size((30000, 20000), (7680, 4320));
        assert_eq!(w, MAX_TEXTURE_SIDE);
        assert_eq!(h, 5461);
    }

    #[test]
    fn resize_keeps_aspect_ratio() {
        let src = RgbaImage::new(400, 200);
        let out = fit_to_viewport(src, (100, 100)).unwrap();
        assert_eq!(out.dimensions(), (200, 100));
    }
}
