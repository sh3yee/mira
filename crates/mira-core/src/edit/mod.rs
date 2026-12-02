//! 编辑文档：源图 + 操作栈 + 撤销/重做。
//!
//! E0 只实现裁剪，但文档结构按后续旋转/标注/调色扩展：所有操作都是
//! `EditOp`，撤销时从源图重放，避免为每一步克隆整张图。

pub mod export;

use image::{Rgba, RgbaImage, imageops};

use crate::{Error, Result};

/// 裁剪区域，单位是源图像素。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl CropRect {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            x,
            y,
            width,
            height,
        })
    }

    /// 把浮点选区裁到图像内，并至少保留 1×1。
    pub fn from_f32(x: f32, y: f32, width: f32, height: f32, image: (u32, u32)) -> Option<Self> {
        if image.0 == 0 || image.1 == 0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let left = x.round().clamp(0.0, image.0 as f32) as u32;
        let top = y.round().clamp(0.0, image.1 as f32) as u32;
        let requested_width = width.round().max(1.0) as u32;
        let requested_height = height.round().max(1.0) as u32;
        let right = left.saturating_add(requested_width).min(image.0);
        let bottom = top.saturating_add(requested_height).min(image.1);
        Self::new(left, top, right.saturating_sub(left), bottom.saturating_sub(top))
    }

    fn right(self) -> u32 {
        self.x + self.width
    }

    fn bottom(self) -> u32 {
        self.y + self.height
    }

    fn fits(self, image: (u32, u32)) -> bool {
        self.width > 0
            && self.height > 0
            && self.x < image.0
            && self.y < image.1
            && self.right() <= image.0
            && self.bottom() <= image.1
    }
}

/// 裁剪后的形状。矩形之外，导出图在形状外部保留透明像素。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum CropShape {
    #[default]
    Rectangle,
    Ellipse,
    Rounded,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum AnnotationShape {
    #[default]
    Rectangle,
    Ellipse,
}

/// 一次可撤销的编辑操作。坐标相对于执行该操作时的图像。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EditOp {
    Crop(CropRect),
    /// 按形状裁剪；矩形以外的区域变成透明像素。
    CropShape { rect: CropRect, shape: CropShape },
    /// 顺时针或逆时针旋转 90°。
    Rotate90 { clockwise: bool },
    FlipHorizontal,
    FlipVertical,
    /// 拉直：顺时针旋转（单位 0.1°），并自动裁到无空白角的最大内接画幅。
    Straighten { angle_tenths: i32 },
    /// 输出尺寸（像素）。不锁比例时允许非等比缩放。
    Resize { width: u32, height: u32 },
    /// 在图上画一个矩形/椭圆描边。
    AnnotateShape {
        rect: CropRect,
        shape: AnnotationShape,
        color: [u8; 4],
        thickness: u32,
    },
    /// 将矩形区域像素化（马赛克），块越大遮挡越强。
    Mosaic { rect: CropRect, block: u32 },
}

/// 输出图允许的最大像素数，避免误输入把内存打爆。
const MAX_OUTPUT_PIXELS: u64 = 100_000_000;

/// 圆角半径按短边的比例计算，保证预览与导出比例一致。
pub const ROUNDED_RADIUS_RATIO: f32 = 0.12;

fn apply_shape_mask(image: &mut RgbaImage, shape: CropShape) {
    if shape == CropShape::Rectangle || image.width() == 0 || image.height() == 0 {
        return;
    }
    let width = image.width() as f32;
    let height = image.height() as f32;
    let radius = (width.min(height) * ROUNDED_RADIUS_RATIO).min(width * 0.5).min(height * 0.5);
    for y in 0..image.height() {
        for x in 0..image.width() {
            let mut covered = 0u8;
            for sy in [0.25, 0.75] {
                for sx in [0.25, 0.75] {
                    let px = x as f32 + sx;
                    let py = y as f32 + sy;
                    let inside = match shape {
                        CropShape::Rectangle => true,
                        CropShape::Ellipse => {
                            let nx = (px - width * 0.5) / (width * 0.5);
                            let ny = (py - height * 0.5) / (height * 0.5);
                            nx * nx + ny * ny <= 1.0
                        }
                        CropShape::Rounded => {
                            let cx = px.clamp(radius, width - radius);
                            let cy = py.clamp(radius, height - radius);
                            let dx = px - cx;
                            let dy = py - cy;
                            dx * dx + dy * dy <= radius * radius
                        }
                    };
                    if inside {
                        covered += 1;
                    }
                }
            }
            if covered < 4 {
                let pixel = image.get_pixel_mut(x, y);
                pixel[3] = ((u16::from(pixel[3]) * u16::from(covered)) / 4) as u8;
            }
        }
    }
}

/// 最大拉直角度（0.1° 单位）。
pub const MAX_STRAIGHTEN_TENTHS: i32 = 600;

fn bilinear(image: &RgbaImage, x: f32, y: f32) -> Rgba<u8> {
    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 || x < 0.0 || y < 0.0 {
        return Rgba([0, 0, 0, 0]);
    }
    let max_x = width.saturating_sub(1) as f32;
    let max_y = height.saturating_sub(1) as f32;
    if x > max_x || y > max_y {
        return Rgba([0, 0, 0, 0]);
    }
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let tx = x - x0 as f32;
    let ty = y - y0 as f32;
    let p00 = image.get_pixel(x0, y0);
    let p10 = image.get_pixel(x1, y0);
    let p01 = image.get_pixel(x0, y1);
    let p11 = image.get_pixel(x1, y1);
    let mut out = [0u8; 4];
    for channel in 0..4 {
        let top = f32::from(p00[channel]) * (1.0 - tx) + f32::from(p10[channel]) * tx;
        let bottom = f32::from(p01[channel]) * (1.0 - tx) + f32::from(p11[channel]) * tx;
        out[channel] = (top * (1.0 - ty) + bottom * ty).round().clamp(0.0, 255.0) as u8;
    }
    Rgba(out)
}

/// 把图片顺时针旋转 `angle_tenths / 10` 度，并裁到没有空白角的最大同比例画幅。
fn straighten(image: &RgbaImage, angle_tenths: i32) -> Result<RgbaImage> {
    if angle_tenths.abs() > MAX_STRAIGHTEN_TENTHS {
        return Err(Error::Edit(format!(
            "拉直角度超过 ±{}°",
            MAX_STRAIGHTEN_TENTHS / 10
        )));
    }
    if angle_tenths == 0 {
        return Ok(image.clone());
    }
    let width = image.width() as f32;
    let height = image.height() as f32;
    if width == 0.0 || height == 0.0 {
        return Err(Error::Edit("图像尺寸为 0".to_owned()));
    }
    let theta = angle_tenths as f32 / 10.0 * std::f32::consts::PI / 180.0;
    let cos = theta.cos();
    let sin = theta.sin();
    let abs_cos = cos.abs();
    let abs_sin = sin.abs();
    let scale = (width / (width * abs_cos + height * abs_sin))
        .min(height / (width * abs_sin + height * abs_cos))
        .clamp(0.0, 1.0);
    let out_width = ((width * scale).round() as u32).max(1);
    let out_height = ((height * scale).round() as u32).max(1);
    let mut out = RgbaImage::new(out_width, out_height);
    let src_cx = width * 0.5;
    let src_cy = height * 0.5;
    let dst_cx = out_width as f32 * 0.5;
    let dst_cy = out_height as f32 * 0.5;
    for y in 0..out_height {
        for x in 0..out_width {
            let dx = x as f32 + 0.5 - dst_cx;
            let dy = y as f32 + 0.5 - dst_cy;
            let sx = src_cx + dx * cos + dy * sin;
            let sy = src_cy - dx * sin + dy * cos;
            out.put_pixel(x, y, bilinear(image, sx, sy));
        }
    }
    Ok(out)
}

/// 标注线宽上限（像素）。
pub const MAX_ANNOTATION_THICKNESS: u32 = 128;

fn blend_pixel(dst: &mut Rgba<u8>, src: [u8; 4]) {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return;
    }
    if sa == 255 {
        *dst = Rgba(src);
        return;
    }
    let da = u32::from(dst[3]);
    let out_a = sa + da * (255 - sa) / 255;
    if out_a == 0 {
        return;
    }
    let mut out = [0u8; 4];
    for channel in 0..3 {
        let s = u32::from(src[channel]) * sa;
        let d = u32::from(dst[channel]) * da * (255 - sa) / 255;
        out[channel] = ((s + d) / out_a).min(255) as u8;
    }
    out[3] = out_a as u8;
    *dst = Rgba(out);
}

fn annotate_shape(
    image: &RgbaImage,
    rect: CropRect,
    shape: AnnotationShape,
    color: [u8; 4],
    thickness: u32,
) -> Result<RgbaImage> {
    if !rect.fits((image.width(), image.height())) {
        return Err(Error::Edit("标注区域超出图像".to_owned()));
    }
    if thickness == 0 || thickness > MAX_ANNOTATION_THICKNESS {
        return Err(Error::Edit(format!(
            "标注线宽需要在 1–{} 像素之间",
            MAX_ANNOTATION_THICKNESS
        )));
    }
    let mut out = image.clone();
    let left = rect.x as f32;
    let top = rect.y as f32;
    let width = rect.width as f32;
    let height = rect.height as f32;
    let right = left + width;
    let bottom = top + height;
    let t = thickness as f32;
    let cx = left + width * 0.5;
    let cy = top + height * 0.5;
    let rx = width * 0.5;
    let ry = height * 0.5;
    let inner = 1.0 - t / rx.min(ry);

    for y in rect.y..rect.y + rect.height {
        for x in rect.x..rect.x + rect.width {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let border = match shape {
                AnnotationShape::Rectangle => {
                    px < left + t || px > right - t || py < top + t || py > bottom - t
                }
                AnnotationShape::Ellipse => {
                    let nx = (px - cx) / rx;
                    let ny = (py - cy) / ry;
                    let d = (nx * nx + ny * ny).sqrt();
                    d <= 1.0 && d >= inner.max(0.0)
                }
            };
            if border {
                blend_pixel(out.get_pixel_mut(x, y), color);
            }
        }
    }
    Ok(out)
}

/// 马赛克块大小上限（像素）。
pub const MAX_MOSAIC_BLOCK: u32 = 128;

fn mosaic(image: &RgbaImage, rect: CropRect, block: u32) -> Result<RgbaImage> {
    if !rect.fits((image.width(), image.height())) {
        return Err(Error::Edit("马赛克区域超出图像".to_owned()));
    }
    if block < 2 || block > MAX_MOSAIC_BLOCK {
        return Err(Error::Edit(format!(
            "马赛克块需要在 2–{} 像素之间",
            MAX_MOSAIC_BLOCK
        )));
    }
    let mut out = image.clone();
    let right = rect.x + rect.width;
    let bottom = rect.y + rect.height;
    let mut by = rect.y;
    while by < bottom {
        let y_end = (by + block).min(bottom);
        let mut bx = rect.x;
        while bx < right {
            let x_end = (bx + block).min(right);
            let mut sums = [0u64; 4];
            let mut count = 0u64;
            for y in by..y_end {
                for x in bx..x_end {
                    let pixel = image.get_pixel(x, y);
                    for channel in 0..4 {
                        sums[channel] += u64::from(pixel[channel]);
                    }
                    count += 1;
                }
            }
            let avg = sums.map(|sum| (sum / count.max(1)) as u8);
            for y in by..y_end {
                for x in bx..x_end {
                    out.put_pixel(x, y, Rgba(avg));
                }
            }
            bx = x_end;
        }
        by = y_end;
    }
    Ok(out)
}

impl EditOp {
    fn apply(self, image: &RgbaImage) -> Result<RgbaImage> {
        match self {
            EditOp::Crop(rect) => {
                if !rect.fits((image.width(), image.height())) {
                    return Err(Error::Edit(format!(
                        "裁剪区域超出图像：{}×{} @ {},{}（图像 {}×{}）",
                        rect.width,
                        rect.height,
                        rect.x,
                        rect.y,
                        image.width(),
                        image.height()
                    )));
                }
                Ok(imageops::crop_imm(image, rect.x, rect.y, rect.width, rect.height).to_image())
            }
            EditOp::CropShape { rect, shape } => {
                if !rect.fits((image.width(), image.height())) {
                    return Err(Error::Edit(format!(
                        "裁剪区域超出图像：{}×{} @ {},{}（图像 {}×{}）",
                        rect.width,
                        rect.height,
                        rect.x,
                        rect.y,
                        image.width(),
                        image.height()
                    )));
                }
                let mut out =
                    imageops::crop_imm(image, rect.x, rect.y, rect.width, rect.height).to_image();
                apply_shape_mask(&mut out, shape);
                Ok(out)
            }
            EditOp::Rotate90 { clockwise } => Ok(if clockwise {
                imageops::rotate90(image)
            } else {
                imageops::rotate270(image)
            }),
            EditOp::FlipHorizontal => Ok(imageops::flip_horizontal(image)),
            EditOp::FlipVertical => Ok(imageops::flip_vertical(image)),
            EditOp::Straighten { angle_tenths } => straighten(image, angle_tenths),
            EditOp::AnnotateShape {
                rect,
                shape,
                color,
                thickness,
            } => annotate_shape(image, rect, shape, color, thickness),
            EditOp::Mosaic { rect, block } => mosaic(image, rect, block),
            EditOp::Resize { width, height } => {
                if width == 0 || height == 0 {
                    return Err(Error::Edit("目标尺寸必须大于 0".to_owned()));
                }
                if u64::from(width) * u64::from(height) > MAX_OUTPUT_PIXELS {
                    return Err(Error::Edit(format!(
                        "目标尺寸过大：{}×{}，最多 {} 万像素",
                        width,
                        height,
                        MAX_OUTPUT_PIXELS / 10_000
                    )));
                }
                Ok(imageops::resize(
                    image,
                    width,
                    height,
                    imageops::FilterType::Lanczos3,
                ))
            }
        }
    }
}

/// 编辑会话。源图始终保留，`working` 是当前预览/导出结果。
pub struct EditDoc {
    source: RgbaImage,
    working: RgbaImage,
    ops: Vec<EditOp>,
    redo: Vec<EditOp>,
    saved_ops: Vec<EditOp>,
}

impl EditDoc {
    pub fn new(source: RgbaImage) -> Self {
        Self {
            working: source.clone(),
            source,
            ops: Vec::new(),
            redo: Vec::new(),
            saved_ops: Vec::new(),
        }
    }

    pub fn working(&self) -> &RgbaImage {
        &self.working
    }

    pub fn width(&self) -> u32 {
        self.working.width()
    }

    pub fn height(&self) -> u32 {
        self.working.height()
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width(), self.height())
    }

    pub fn is_dirty(&self) -> bool {
        self.ops != self.saved_ops
    }

    pub fn can_undo(&self) -> bool {
        !self.ops.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn op_count(&self) -> usize {
        self.ops.len()
    }

    pub fn apply(&mut self, op: EditOp) -> Result<()> {
        let next = op.apply(&self.working)?;
        self.working = next;
        self.ops.push(op);
        self.redo.clear();
        Ok(())
    }

    pub fn undo(&mut self) -> Result<()> {
        let Some(op) = self.ops.pop() else {
            return Ok(());
        };
        self.redo.push(op);
        self.rebuild()
    }

    pub fn redo(&mut self) -> Result<()> {
        let Some(op) = self.redo.pop() else {
            return Ok(());
        };
        let next = op.apply(&self.working)?;
        self.working = next;
        self.ops.push(op);
        Ok(())
    }

    /// 保存成功后调用：此后只有新的操作才会重新变成“已修改”。
    pub fn mark_saved(&mut self) {
        self.saved_ops = self.ops.clone();
    }

    fn rebuild(&mut self) -> Result<()> {
        let mut image = self.source.clone();
        for op in &self.ops {
            image = op.apply(&image)?;
        }
        self.working = image;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    fn sample(width: u32, height: u32) -> RgbaImage {
        let mut image = RgbaImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                image.put_pixel(x, y, Rgba([x as u8, y as u8, (x + y) as u8, 255]));
            }
        }
        image
    }

    #[test]
    fn crop_keeps_the_requested_pixels() {
        let image = sample(4, 3);
        let crop = EditOp::Crop(CropRect::new(1, 1, 2, 2).unwrap());
        let out = crop.apply(&image).unwrap();
        assert_eq!((out.width(), out.height()), (2, 2));
        assert_eq!(out.get_pixel(0, 0), image.get_pixel(1, 1));
        assert_eq!(out.get_pixel(1, 1), image.get_pixel(2, 2));
    }

    #[test]
    fn ellipse_crop_clears_the_corners_but_keeps_the_center() {
        let image = sample(10, 10);
        let crop = EditOp::CropShape {
            rect: CropRect::new(0, 0, 10, 10).unwrap(),
            shape: CropShape::Ellipse,
        };
        let out = crop.apply(&image).unwrap();
        assert_eq!((out.width(), out.height()), (10, 10));
        assert_eq!(out.get_pixel(0, 0)[3], 0);
        assert_eq!(out.get_pixel(9, 9)[3], 0);
        assert_eq!(out.get_pixel(5, 5)[3], 255);
    }

    #[test]
    fn rounded_crop_clears_only_the_corners() {
        let image = sample(20, 10);
        let crop = EditOp::CropShape {
            rect: CropRect::new(0, 0, 20, 10).unwrap(),
            shape: CropShape::Rounded,
        };
        let out = crop.apply(&image).unwrap();
        assert!(out.get_pixel(0, 0)[3] < 255);
        assert!(out.get_pixel(19, 9)[3] < 255);
        assert_eq!(out.get_pixel(10, 5)[3], 255);
    }

    #[test]
    fn straighten_shrinks_to_an_inscribed_frame() {
        let image = sample(40, 30);
        let out = EditOp::Straighten { angle_tenths: 100 }
            .apply(&image)
            .unwrap();
        assert!(out.width() < 40);
        assert!(out.height() < 30);
        assert_eq!(out.get_pixel(0, 0)[3], 255);
        assert_eq!(out.get_pixel(out.width() / 2, out.height() / 2)[3], 255);
    }

    #[test]
    fn straighten_rejects_angles_over_sixty_degrees() {
        let image = sample(10, 10);
        let result = EditOp::Straighten { angle_tenths: 601 }.apply(&image);
        assert!(result.is_err());
    }

    #[test]
    fn rectangle_annotation_draws_only_the_border() {
        let image = sample(20, 20);
        let out = EditOp::AnnotateShape {
            rect: CropRect::new(2, 2, 10, 10).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 2,
        }
        .apply(&image)
        .unwrap();
        assert_eq!(out.get_pixel(3, 7)[0], 255);
        assert_eq!(out.get_pixel(7, 7), image.get_pixel(7, 7));
        assert_eq!(out.get_pixel(1, 1), image.get_pixel(1, 1));
        assert_eq!(out.get_pixel(13, 7), image.get_pixel(13, 7));
    }

    #[test]
    fn ellipse_annotation_keeps_the_center_and_corners() {
        let image = sample(20, 20);
        let out = EditOp::AnnotateShape {
            rect: CropRect::new(0, 0, 20, 20).unwrap(),
            shape: AnnotationShape::Ellipse,
            color: [0, 0, 255, 255],
            thickness: 3,
        }
        .apply(&image)
        .unwrap();
        assert_eq!(out.get_pixel(10, 0)[2], 255);
        assert_eq!(out.get_pixel(10, 10), image.get_pixel(10, 10));
        assert_eq!(out.get_pixel(0, 0), image.get_pixel(0, 0));
    }

    #[test]
    fn annotation_rejects_out_of_bounds_and_invalid_thickness() {
        let image = sample(10, 10);
        let out_of_bounds = EditOp::AnnotateShape {
            rect: CropRect::new(9, 9, 4, 4).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 2,
        };
        assert!(out_of_bounds.apply(&image).is_err());
        let zero_thickness = EditOp::AnnotateShape {
            rect: CropRect::new(1, 1, 4, 4).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 0,
        };
        assert!(zero_thickness.apply(&image).is_err());
    }

    #[test]
    fn mosaic_uniformizes_each_block_without_changing_size() {
        let image = sample(8, 8);
        let out = EditOp::Mosaic {
            rect: CropRect::new(2, 2, 4, 4).unwrap(),
            block: 2,
        }
        .apply(&image)
        .unwrap();
        assert_eq!(out.dimensions(), image.dimensions());
        assert_eq!(out.get_pixel(2, 2), out.get_pixel(3, 3));
        assert_eq!(out.get_pixel(4, 4), out.get_pixel(5, 5));
        assert_ne!(out.get_pixel(3, 3), image.get_pixel(3, 3));
        assert_eq!(out.get_pixel(0, 0), image.get_pixel(0, 0));
        assert_eq!(out.get_pixel(7, 7), image.get_pixel(7, 7));
    }

    #[test]
    fn mosaic_rejects_invalid_block_and_bounds() {
        let image = sample(10, 10);
        let rect = CropRect::new(1, 1, 4, 4).unwrap();
        assert!(EditOp::Mosaic { rect, block: 0 }.apply(&image).is_err());
        assert!(
            EditOp::Mosaic {
                rect,
                block: MAX_MOSAIC_BLOCK + 1
            }
            .apply(&image)
            .is_err()
        );
        assert!(
            EditOp::Mosaic {
                rect: CropRect::new(9, 9, 4, 4).unwrap(),
                block: 4
            }
            .apply(&image)
            .is_err()
        );
    }

    #[test]
    fn out_of_bounds_crop_is_rejected() {
        let image = sample(4, 3);
        let crop = EditOp::Crop(CropRect::new(3, 2, 2, 2).unwrap());
        assert!(crop.apply(&image).is_err());
    }

    #[test]
    fn from_f32_clamps_to_image() {
        let rect = CropRect::from_f32(-3.2, 1.2, 100.0, 100.0, (8, 6)).unwrap();
        assert_eq!(rect, CropRect::new(0, 1, 8, 5).unwrap());
    }

    #[test]
    fn from_f32_rounds_to_the_displayed_size() {
        let rect = CropRect::from_f32(10.4, 10.4, 100.2, 50.2, (400, 300)).unwrap();
        assert_eq!(rect, CropRect::new(10, 10, 100, 50).unwrap());
    }

    #[test]
    fn resize_produces_the_requested_dimensions() {
        let image = sample(8, 6);
        let out = EditOp::Resize {
            width: 4,
            height: 3,
        }
        .apply(&image)
        .unwrap();
        assert_eq!((out.width(), out.height()), (4, 3));
    }

    #[test]
    fn resize_rejects_zero_and_absurd_sizes() {
        let image = sample(4, 4);
        assert!(EditOp::Resize {
            width: 0,
            height: 4
        }
        .apply(&image)
        .is_err());
        assert!(EditOp::Resize {
            width: 20_000,
            height: 20_000
        }
        .apply(&image)
        .is_err());
    }

    #[test]
    fn rotate_and_flip_change_the_expected_pixels() {
        let mut image = RgbaImage::new(2, 1);
        image.put_pixel(0, 0, Rgba([10, 0, 0, 255]));
        image.put_pixel(1, 0, Rgba([20, 0, 0, 255]));

        let clockwise = EditOp::Rotate90 { clockwise: true }
            .apply(&image)
            .unwrap();
        assert_eq!((clockwise.width(), clockwise.height()), (1, 2));
        assert_eq!(clockwise.get_pixel(0, 0), image.get_pixel(0, 0));
        assert_eq!(clockwise.get_pixel(0, 1), image.get_pixel(1, 0));

        let counter = EditOp::Rotate90 { clockwise: false }
            .apply(&image)
            .unwrap();
        assert_eq!(counter.get_pixel(0, 0), image.get_pixel(1, 0));
        assert_eq!(counter.get_pixel(0, 1), image.get_pixel(0, 0));

        let flipped = EditOp::FlipHorizontal.apply(&image).unwrap();
        assert_eq!(flipped.get_pixel(0, 0), image.get_pixel(1, 0));
        assert_eq!(flipped.get_pixel(1, 0), image.get_pixel(0, 0));

        let vertical = EditOp::FlipVertical.apply(&clockwise).unwrap();
        assert_eq!(vertical.get_pixel(0, 0), clockwise.get_pixel(0, 1));
    }

    #[test]
    fn undo_replays_from_source_and_redo_reapplies() {
        let source = sample(8, 6);
        let mut doc = EditDoc::new(source.clone());
        doc.apply(EditOp::Crop(CropRect::new(1, 1, 5, 4).unwrap()))
            .unwrap();
        assert_eq!(doc.dimensions(), (5, 4));
        assert!(doc.is_dirty());

        doc.undo().unwrap();
        assert_eq!(doc.dimensions(), (8, 6));
        assert_eq!(doc.working().as_raw(), source.as_raw());
        assert!(!doc.is_dirty());

        doc.redo().unwrap();
        assert_eq!(doc.dimensions(), (5, 4));
        assert!(doc.is_dirty());
    }

    #[test]
    fn saved_ops_define_dirty_state() {
        let mut doc = EditDoc::new(sample(6, 6));
        doc.apply(EditOp::Crop(CropRect::new(0, 0, 3, 3).unwrap()))
            .unwrap();
        assert!(doc.is_dirty());
        doc.mark_saved();
        assert!(!doc.is_dirty());
        doc.undo().unwrap();
        assert!(doc.is_dirty());
    }
}
