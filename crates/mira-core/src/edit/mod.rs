//! 编辑文档保留源图与操作历史，撤销时重放操作。

pub mod export;
mod repair;
pub use repair::RepairRegion;

use std::{collections::HashMap, sync::Arc};

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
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
        self.x.saturating_add(self.width)
    }

    fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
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
    Line,
    Arrow,
    Cross,
    Check,
    Question,
    Number,
    Flag,
    Text,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ArrowEnds {
    #[default]
    None,
    Start,
    End,
    Both,
}

impl ArrowEnds {
    pub fn segments(
        self,
        start: (f32, f32),
        end: (f32, f32),
        thickness: f32,
    ) -> impl Iterator<Item = ([(f32, f32); 2], (f32, f32))> {
        [
            matches!(self, Self::Start | Self::Both).then_some((end, start)),
            matches!(self, Self::End | Self::Both).then_some((start, end)),
        ]
        .into_iter()
        .flatten()
        .map(move |(from, tip)| (arrow_wings(from, tip, thickness), tip))
    }
}

/// 一次可撤销的编辑操作。坐标相对于执行该操作时的图像。
#[derive(Clone, Debug, PartialEq, Eq)]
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
        /// 形状内部的填充色；`None` 表示不填充。
        fill: Option<[u8; 4]>,
        /// 边框使用虚线。
        dashed: bool,
    },
    /// 自由手绘标注：按点序列画圆头折线。
    AnnotateStroke {
        points: Vec<(u32, u32)>,
        color: [u8; 4],
        thickness: u32,
    },
    AnnotateLine {
        start: (u32, u32),
        end: (u32, u32),
        ends: ArrowEnds,
        color: [u8; 4],
        thickness: u32,
        dashed: bool,
    },
    AnnotationNumber {
        rect: CropRect,
        number: u32,
        color: [u8; 4],
        thickness: u32,
    },
    /// 将矩形区域像素化（马赛克），块越大遮挡越强。
    Mosaic {
        rect: CropRect,
        block: u32,
    },
    /// 画笔式马赛克：在圆形笔触覆盖的像素上做块状平均。
    MosaicBrush {
        points: Vec<(u32, u32)>,
        radius: u32,
        block: u32,
    },
    MosaicErase {
        points: Vec<(u32, u32)>,
        radius: u32,
    },
    LocalRepair(RepairRegion),
    RestoreRepair {
        points: Vec<(u32, u32)>,
        radius: u32,
    },
    OverlayImage {
        x: u32,
        y: u32,
        pixels: Arc<RgbaImage>,
    },
    /// 把一块预先截取的像素贴回原处；马赛克橡皮用它恢复涂抹前的像素。
    PastePatch {
        rect: CropRect,
        pixels: Vec<u8>,
    },
    /// 调色：滤镜 + 色彩参数。重复下发时由 `EditDoc::apply_tone` 合并成一步。
    Tone(ToneParams),
    /// 在图上绘制一行文字；字体数据随操作保存，撤销重放不依赖系统状态。
    Text {
        text: String,
        font: Arc<Vec<u8>>,
        font_index: u32,
        x: i32,
        y: i32,
        size: u32,
        color: [u8; 4],
        angle_tenths: i32,
        opacity: u8,
        style: TextStyle,
    },
    /// 水印：按参数把文字平铺或单次盖在整张图上。
    Watermark(WatermarkParams),
    /// 删除历史里的一条标注；只在重建历史时生效，不直接改动像素。
    RemoveAnnotation {
        target: usize,
    },
    ReplaceAnnotation {
        target: usize,
        op: Box<EditOp>,
    },
    /// 任意角度旋转（顺时针为正，画布随之扩大，空出的角落保持透明）。
    RotateFree {
        angle_tenths: i32,
    },
}

/// 调色参数。滤镜索引对应应用层的「基础」滤镜顺序（0 = 原图）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ToneParams {
    pub filter: u8,
    pub strength: u8,
    pub brightness: i16,
    pub contrast: i16,
    pub saturation: i16,
    pub temperature: i16,
    pub tint: i16,
    pub opacity: u8,
}

impl Default for ToneParams {
    fn default() -> Self {
        Self {
            filter: 0,
            strength: 100,
            brightness: 0,
            contrast: 0,
            saturation: 0,
            temperature: 0,
            tint: 0,
            opacity: 100,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TextStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StampBorder {
    Ring,
    DashedRing,
    Diamond,
    Triangle,
    Oval,
    DashedFrame,
    DoubleLine,
}

/// 水印参数。字号、透明度、角度、间距都允许实时调整。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatermarkParams {
    pub text: String,
    pub font: Arc<Vec<u8>>,
    pub font_index: u32,
    pub size: u32,
    pub color: [u8; 4],
    pub opacity: u8,
    pub angle_tenths: i32,
    pub spacing: u32,
    pub tile: bool,
    pub bold: bool,
    pub border: Option<StampBorder>,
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

/// 任意角度旋转：顺时针为正，画布扩大到包住整张图，空角保持透明。
fn rotate_free(image: &RgbaImage, angle_tenths: i32) -> Result<RgbaImage> {
    let normalized = angle_tenths.rem_euclid(3600);
    match normalized {
        0 => return Ok(image.clone()),
        900 => return Ok(imageops::rotate90(image)),
        1800 => return Ok(imageops::rotate180(image)),
        2700 => return Ok(imageops::rotate270(image)),
        _ => {}
    }
    let width = image.width() as f32;
    let height = image.height() as f32;
    if width == 0.0 || height == 0.0 {
        return Err(Error::Edit("图像尺寸为 0".to_owned()));
    }
    let theta = normalized as f32 / 10.0 * std::f32::consts::PI / 180.0;
    let cos = theta.cos();
    let sin = theta.sin();
    let out_width = (width * cos.abs() + height * sin.abs()).ceil().max(1.0) as u32;
    let out_height = (width * sin.abs() + height * cos.abs()).ceil().max(1.0) as u32;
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

fn draw_disc(image: &mut RgbaImage, cx: f32, cy: f32, radius: f32, color: [u8; 4]) {
    let radius = radius.max(0.5);
    let left = (cx - radius).floor().max(0.0) as u32;
    let top = (cy - radius).floor().max(0.0) as u32;
    let right = (cx + radius).ceil().min(image.width().saturating_sub(1) as f32) as u32;
    let bottom = (cy + radius).ceil().min(image.height().saturating_sub(1) as f32) as u32;
    if image.width() == 0 || image.height() == 0 {
        return;
    }
    for y in top..=bottom {
        for x in left..=right {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            if dx * dx + dy * dy <= radius * radius {
                blend_pixel(image.get_pixel_mut(x, y), color);
            }
        }
    }
}

fn draw_line(
    image: &mut RgbaImage,
    from: (f32, f32),
    to: (f32, f32),
    thickness: u32,
    color: [u8; 4],
) {
    let radius = thickness.max(1) as f32 * 0.5;
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let length = (dx * dx + dy * dy).sqrt();
    let steps = (length * 2.0).ceil().max(1.0) as u32;
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        draw_disc(image, from.0 + dx * t, from.1 + dy * t, radius, color);
    }
}

fn draw_line_dashed(
    image: &mut RgbaImage,
    from: (f32, f32),
    to: (f32, f32),
    thickness: u32,
    color: [u8; 4],
    dashed: bool,
) {
    if !dashed {
        draw_line(image, from, to, thickness, color);
        return;
    }
    let radius = thickness.max(1) as f32 * 0.5;
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let length = (dx * dx + dy * dy).sqrt();
    let steps = (length * 2.0).ceil().max(1.0) as u32;
    let unit = (thickness.max(1) as f32 * 2.5).max(4.0);
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        let along = length * t;
        if ((along / unit) as i32) % 2 != 0 {
            continue;
        }
        draw_disc(image, from.0 + dx * t, from.1 + dy * t, radius, color);
    }
}

pub fn arrow_wings(start: (f32, f32), end: (f32, f32), thickness: f32) -> [(f32, f32); 2] {
    let delta = (end.0 - start.0, end.1 - start.1);
    let length = delta.0.hypot(delta.1).max(f32::EPSILON);
    let unit = (delta.0 / length, delta.1 / length);
    let head = (thickness * 5.0).max(10.0).min(length * 0.4);
    let base = (end.0 - unit.0 * head, end.1 - unit.1 * head);
    [-0.5, 0.5].map(|side| (base.0 - unit.1 * head * side, base.1 + unit.0 * head * side))
}

fn draw_polyline(image: &mut RgbaImage, points: &[(f32, f32)], thickness: u32, color: [u8; 4]) {
    for pair in points.windows(2) {
        draw_line(image, pair[0], pair[1], thickness, color);
    }
}

fn draw_arc(
    image: &mut RgbaImage,
    center: (f32, f32),
    radius: f32,
    start: f32,
    end: f32,
    thickness: u32,
    color: [u8; 4],
) {
    let steps = ((end - start).abs() * radius * 2.0).ceil().max(8.0) as u32;
    let mut previous = (center.0 + radius * start.cos(), center.1 + radius * start.sin());
    for step in 1..=steps {
        let angle = start + (end - start) * step as f32 / steps as f32;
        let next = (center.0 + radius * angle.cos(), center.1 + radius * angle.sin());
        draw_line(image, previous, next, thickness, color);
        previous = next;
    }
}

fn fill_triangle(
    image: &mut RgbaImage,
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
    color: [u8; 4],
) {
    let min_x = a.0.min(b.0).min(c.0).floor().max(0.0) as u32;
    let max_x = a.0.max(b.0).max(c.0).ceil().min(image.width() as f32) as u32;
    let min_y = a.1.min(b.1).min(c.1).floor().max(0.0) as u32;
    let max_y = a.1.max(b.1).max(c.1).ceil().min(image.height() as f32) as u32;
    let edge = |p: (f32, f32), q: (f32, f32), r: (f32, f32)| {
        (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0)
    };
    let sign = edge(a, b, c).signum();
    if sign == 0.0 {
        return;
    }
    for y in min_y..max_y {
        for x in min_x..max_x {
            let p = (x as f32 + 0.5, y as f32 + 0.5);
            let e0 = edge(a, b, p) * sign;
            let e1 = edge(b, c, p) * sign;
            let e2 = edge(c, a, p) * sign;
            if e0 >= -0.5 && e1 >= -0.5 && e2 >= -0.5 {
                blend_pixel(image.get_pixel_mut(x, y), color);
            }
        }
    }
}

fn annotate_stroke(
    image: &RgbaImage,
    points: &[(u32, u32)],
    color: [u8; 4],
    thickness: u32,
) -> Result<RgbaImage> {
    if points.is_empty()
        || points
            .iter()
            .any(|&(x, y)| x >= image.width() || y >= image.height())
    {
        return Err(Error::Edit("手绘笔触超出图像或为空".to_owned()));
    }
    if thickness == 0 || thickness > MAX_ANNOTATION_THICKNESS {
        return Err(Error::Edit(format!(
            "标注线宽需要在 1–{} 像素之间",
            MAX_ANNOTATION_THICKNESS
        )));
    }
    let mut out = image.clone();
    let points: Vec<(f32, f32)> = points
        .iter()
        .map(|(x, y)| (*x as f32 + 0.5, *y as f32 + 0.5))
        .collect();
    if let [point] = points.as_slice() {
        draw_disc(&mut out, point.0, point.1, thickness as f32 * 0.5, color);
    } else {
        draw_polyline(&mut out, &points, thickness, color);
    }
    Ok(out)
}

fn annotate_shape(
    image: &RgbaImage,
    rect: CropRect,
    shape: AnnotationShape,
    color: [u8; 4],
    thickness: u32,
    fill: Option<[u8; 4]>,
    dashed: bool,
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

    match shape {
        AnnotationShape::Rectangle | AnnotationShape::Ellipse => {
            let inner = 1.0 - t / rx.min(ry);
            let dash_unit = (t * 2.5).max(4.0);
            for y in rect.y..rect.y + rect.height {
                for x in rect.x..rect.x + rect.width {
                    let px = x as f32 + 0.5;
                    let py = y as f32 + 0.5;
                    let (border, inside) = match shape {
                        AnnotationShape::Rectangle => {
                            let border = px < left + t
                                || px > right - t
                                || py < top + t
                                || py > bottom - t;
                            (border, !border)
                        }
                        AnnotationShape::Ellipse => {
                            let nx = (px - cx) / rx;
                            let ny = (py - cy) / ry;
                            let d = (nx * nx + ny * ny).sqrt();
                            (d <= 1.0 && d >= inner.max(0.0), d <= 1.0)
                        }
                        _ => (false, false),
                    };
                    if border {
                        // 虚线的相位必须沿周长量（矩形按四条边推进，椭圆按角度折算弧长）。
                        // 之前用“到最近边的距离”当相位：边框厚度 t 远小于 dash_unit，
                        // 整条边都落在同一个相位上，虚线就退化成实线了。
                        let along = match shape {
                            AnnotationShape::Rectangle => {
                                let dt = py - top;
                                let db = bottom - py;
                                let dl = px - left;
                                let dr = right - px;
                                let nearest = dt.min(db).min(dl).min(dr);
                                if nearest == dt {
                                    px - left
                                } else if nearest == dr {
                                    width + (py - top)
                                } else if nearest == db {
                                    width + height + (right - px)
                                } else {
                                    width * 2.0 + height + (bottom - py)
                                }
                            }
                            AnnotationShape::Ellipse => {
                                let theta = ((py - cy) / ry.max(f32::EPSILON))
                                    .atan2((px - cx) / rx.max(f32::EPSILON));
                                let theta = if theta < 0.0 {
                                    theta + std::f32::consts::TAU
                                } else {
                                    theta
                                };
                                theta * (rx + ry) * 0.5
                            }
                            _ => 0.0,
                        };
                        let visible = !dashed || ((along / dash_unit) as i32) % 2 == 0;
                        if visible {
                            blend_pixel(out.get_pixel_mut(x, y), color);
                        }
                    } else if inside {
                        if let Some(fill) = fill {
                            blend_pixel(out.get_pixel_mut(x, y), fill);
                        }
                    }
                }
            }
        }
        AnnotationShape::Line => {
            draw_line_dashed(&mut out, (left, top), (right, bottom), thickness, color, dashed)
        }
        AnnotationShape::Arrow => {
            draw_line_dashed(
                &mut out,
                (left, top),
                (right, bottom),
                thickness,
                color,
                dashed,
            );
            for wing in arrow_wings((left, top), (right, bottom), t) {
                draw_line(&mut out, wing, (right, bottom), thickness, color);
            }
        }
        AnnotationShape::Cross
        | AnnotationShape::Check
        | AnnotationShape::Question
        | AnnotationShape::Flag => {
            // WPS：实心彩色圆徽章 + 内部反色矢量图标；线宽不参与，尺寸随徽章。
            let (bx, by, r) = badge_base(&mut out, rect, color);
            let glyph = badge_glyph_color(color);
            let stroke = ((r * 0.16).round() as u32).max(1);
            match shape {
                AnnotationShape::Cross => {
                    let d = r * 0.34;
                    draw_line(&mut out, (bx - d, by - d), (bx + d, by + d), stroke, glyph);
                    draw_line(&mut out, (bx + d, by - d), (bx - d, by + d), stroke, glyph);
                }
                AnnotationShape::Check => draw_polyline(
                    &mut out,
                    &[
                        (bx - r * 0.38, by + r * 0.02),
                        (bx - r * 0.1, by + r * 0.3),
                        (bx + r * 0.4, by - r * 0.3),
                    ],
                    stroke,
                    glyph,
                ),
                AnnotationShape::Question => {
                    let radius = r * 0.3;
                    let center = (bx, by - r * 0.22);
                    draw_arc(
                        &mut out,
                        center,
                        radius,
                        std::f32::consts::PI,
                        std::f32::consts::PI * 2.5,
                        stroke,
                        glyph,
                    );
                    draw_line(
                        &mut out,
                        (bx, center.1 + radius),
                        (bx, by + r * 0.14),
                        stroke,
                        glyph,
                    );
                    draw_disc(&mut out, bx, by + r * 0.46, (r * 0.1).max(0.8), glyph);
                }
                _ => {
                    let pole = bx - r * 0.2;
                    draw_line(
                        &mut out,
                        (pole, by - r * 0.42),
                        (pole, by + r * 0.42),
                        stroke,
                        glyph,
                    );
                    fill_triangle(
                        &mut out,
                        (pole, by - r * 0.42),
                        (bx + r * 0.42, by - r * 0.1),
                        (pole, by + r * 0.22),
                        glyph,
                    );
                }
            }
        }
        AnnotationShape::Number => {
            badge_base(&mut out, rect, color);
        }
        AnnotationShape::Text => {
            // 文字工具先画一个可辨识的 T 占位字形；接入字体后替换为真实字形。
            draw_line(
                &mut out,
                (left + width * 0.15, top + height * 0.2),
                (right - width * 0.15, top + height * 0.2),
                thickness.max(2),
                color,
            );
            draw_line(
                &mut out,
                (cx, top + height * 0.2),
                (cx, bottom - height * 0.15),
                thickness.max(2),
                color,
            );
        }
    }
    Ok(out)
}

/// 马赛克块大小上限（像素）。
pub const MAX_MOSAIC_BLOCK: u32 = 128;
/// 马赛克画笔半径上限（图像像素）。
pub const MAX_MOSAIC_RADIUS: u32 = 100;

/// 画实心圆徽章，返回 (圆心x, 圆心y, 半径)。
fn badge_base(image: &mut RgbaImage, rect: CropRect, color: [u8; 4]) -> (f32, f32, f32) {
    let cx = rect.x as f32 + rect.width as f32 * 0.5;
    let cy = rect.y as f32 + rect.height as f32 * 0.5;
    let r = (rect.width.min(rect.height) as f32 * 0.5 - 0.5).max(1.0);
    draw_disc(image, cx, cy, r, color);
    (cx, cy, r)
}

/// 徽章内图标颜色：深底用白色，浅底（如白色标签）用 #1A1A1A。
fn badge_glyph_color(color: [u8; 4]) -> [u8; 4] {
    let luma = 0.299 * f32::from(color[0]) + 0.587 * f32::from(color[1]) + 0.114 * f32::from(color[2]);
    if luma > 190.0 {
        [26, 26, 26, 255]
    } else {
        [255, 255, 255, 255]
    }
}

fn annotation_number(
    image: &RgbaImage,
    rect: CropRect,
    number: u32,
    color: [u8; 4],
    thickness: u32,
) -> RgbaImage {
    const DIGITS: [[u8; 5]; 10] = [
        [7, 5, 5, 5, 7],
        [2, 6, 2, 2, 7],
        [7, 1, 7, 4, 7],
        [7, 1, 7, 1, 7],
        [5, 5, 7, 1, 1],
        [7, 4, 7, 1, 7],
        [7, 4, 7, 5, 7],
        [7, 1, 1, 1, 1],
        [7, 5, 7, 5, 7],
        [7, 5, 7, 1, 7],
    ];
    let _ = thickness;
    let mut out = image.clone();
    let diameter = rect.width.min(rect.height) as f32;
    let (cx, cy, _) = badge_base(&mut out, rect, color);
    let center = (cx, cy);
    let glyph = badge_glyph_color(color);
    let text = number.to_string();
    let columns = text.len() * 4 - 1;
    let cell = (diameter * 0.55 / columns.max(5) as f32).max(0.5);
    let origin = (
        center.0 - columns as f32 * cell / 2.0,
        center.1 - 2.5 * cell,
    );
    for (digit, ch) in text.bytes().enumerate() {
        for (row, mask) in DIGITS[usize::from(ch - b'0')].iter().enumerate() {
            for column in 0..3 {
                if mask & (4 >> column) != 0 {
                    draw_disc(
                        &mut out,
                        origin.0 + (digit * 4 + column) as f32 * cell + cell / 2.0,
                        origin.1 + row as f32 * cell + cell / 2.0,
                        cell * 0.66,
                        glyph,
                    );
                }
            }
        }
    }
    out
}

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

fn brush_spans(
    dimensions: (u32, u32),
    points: &[(u32, u32)],
    radius: u32,
    mut visit: impl FnMut(u32, u32, u32),
) {
    let mut stamp = |(x, y): (i64, i64)| {
        let r = i64::from(radius);
        for py in (y - r).max(0)..=(y + r).min(i64::from(dimensions.1) - 1) {
            let reach = ((r * r - (py - y).pow(2)) as f64).sqrt() as i64;
            let left = (x - reach).max(0);
            let right = (x + reach).min(i64::from(dimensions.0) - 1);
            if left <= right {
                visit(py as u32, left as u32, right as u32);
            }
        }
    };
    let Some(&(x, y)) = points.first() else {
        return;
    };
    stamp((i64::from(x), i64::from(y)));
    for pair in points.windows(2) {
        let (x, y) = (f64::from(pair[0].0), f64::from(pair[0].1));
        let (dx, dy) = (f64::from(pair[1].0) - x, f64::from(pair[1].1) - y);
        let spacing = f64::from((radius / 3).max(1));
        let steps = (dx.hypot(dy) / spacing).ceil() as u32;
        for step in 1..=steps {
            let t = f64::from(step) / f64::from(steps);
            stamp(((x + dx * t).round() as i64, (y + dy * t).round() as i64));
        }
    }
}

pub fn mosaic_preview(
    image: &RgbaImage,
    clear: Option<&RgbaImage>,
    points: &[(u32, u32)],
    radius: u32,
    block: u32,
) -> Result<RgbaImage> {
    if points.is_empty()
        || points
            .iter()
            .any(|&(x, y)| x >= image.width() || y >= image.height())
    {
        return Err(Error::Edit("马赛克笔触超出图像或为空".to_owned()));
    }
    if !(1..=MAX_MOSAIC_RADIUS).contains(&radius) {
        return Err(Error::Edit(format!(
            "马赛克半径需要在 1–{MAX_MOSAIC_RADIUS} 像素之间"
        )));
    }
    if !(2..=MAX_MOSAIC_BLOCK).contains(&block) {
        return Err(Error::Edit(format!(
            "马赛克块需要在 2–{MAX_MOSAIC_BLOCK} 像素之间"
        )));
    }
    let mut out = image.clone();
    if let Some(clear) = clear {
        if clear.dimensions() != image.dimensions() {
            return Err(Error::Edit("马赛克橡皮的图像尺寸不匹配".to_owned()));
        }
        brush_spans(image.dimensions(), points, radius, |y, left, right| {
            let start = ((y as usize * image.width() as usize) + left as usize) * 4;
            let end = start + (right - left + 1) as usize * 4;
            out.as_mut()[start..end].copy_from_slice(&clear.as_raw()[start..end]);
        });
        return Ok(out);
    }

    let mut blocks = HashMap::new();
    brush_spans(image.dimensions(), points, radius, |y, left, right| {
        for bx in left / block..=right / block {
            let by = y / block;
            let color = blocks.entry((bx, by)).or_insert_with(|| {
                let mut sums = [0u64; 3];
                let mut weight = 0u64;
                let x0 = bx * block;
                let y0 = by * block;
                for sy in y0..y0.saturating_add(block).min(image.height()) {
                    for sx in x0..x0.saturating_add(block).min(image.width()) {
                        let pixel = image.get_pixel(sx, sy);
                        let alpha = u64::from(pixel[3]);
                        for channel in 0..3 {
                            sums[channel] += u64::from(pixel[channel]) * alpha;
                        }
                        weight += alpha;
                    }
                }
                sums.map(|sum| (sum / weight.max(1)) as u8)
            });
            let block_left = bx * block;
            for x in left.max(block_left)..=right.min(block_left.saturating_add(block - 1)) {
                let alpha = image.get_pixel(x, y)[3];
                out.put_pixel(x, y, Rgba([color[0], color[1], color[2], alpha]));
            }
        }
    });
    Ok(out)
}

pub fn tone_preview(image: &RgbaImage, params: &ToneParams) -> Result<RgbaImage> {
    if params.filter > 23 {
        return Err(Error::Edit("滤镜索引超出范围".to_owned()));
    }
    if params.strength > 100 || params.opacity > 100 {
        return Err(Error::Edit("强度和不透明度需要在 0–100 之间".to_owned()));
    }
    for value in [
        params.brightness,
        params.contrast,
        params.saturation,
        params.temperature,
        params.tint,
    ] {
        if !(-100..=100).contains(&value) {
            return Err(Error::Edit("调色参数需要在 -100–100 之间".to_owned()));
        }
    }
    if params.filter == 0
        && params.brightness == 0
        && params.contrast == 0
        && params.saturation == 0
        && params.temperature == 0
        && params.tint == 0
        && params.opacity == 100
    {
        return Ok(image.clone());
    }

    let strength = params.strength as f32 / 100.0;
    let opacity = params.opacity as f32 / 100.0;
    let brightness = params.brightness as f32 * 1.27;
    let contrast = 1.0 + params.contrast as f32 / 100.0;
    let saturation = 1.0 + params.saturation as f32 / 100.0;
    let temperature = params.temperature as f32 * 0.6;
    let tint = params.tint as f32 * 0.4;

    let mut out = RgbaImage::new(image.width(), image.height());
    for (x, y, pixel) in image.enumerate_pixels() {
        let original = [
            f32::from(pixel[0]),
            f32::from(pixel[1]),
            f32::from(pixel[2]),
        ];
        let mut color = original;
        for channel in &mut color {
            *channel += brightness;
            *channel = (*channel - 128.0) * contrast + 128.0;
        }
        let luma = 0.299 * color[0] + 0.587 * color[1] + 0.114 * color[2];
        for channel in &mut color {
            *channel = luma + (*channel - luma) * saturation;
        }
        color[0] += temperature;
        color[2] -= temperature;
        color[1] += tint;
        color[0] -= tint * 0.5;
        color[2] -= tint * 0.5;

        let filtered = apply_filter(color, params.filter);
        for channel in 0..3 {
            let mixed = color[channel] + (filtered[channel] - color[channel]) * strength;
            let mixed = original[channel] + (mixed - original[channel]) * opacity;
            color[channel] = mixed.clamp(0.0, 255.0);
        }
        out.put_pixel(
            x,
            y,
            Rgba([
                color[0].round() as u8,
                color[1].round() as u8,
                color[2].round() as u8,
                pixel[3],
            ]),
        );
    }
    Ok(out)
}

fn apply_filter(mut color: [f32; 3], filter: u8) -> [f32; 3] {
    let luma = 0.299 * color[0] + 0.587 * color[1] + 0.114 * color[2];
    match filter {
        0 => {}
        1 => {
            color[0] = (color[0] - 128.0) * 1.05 + 128.0;
            color[1] = (color[1] - 128.0) * 1.05 + 128.0;
            color[2] = (color[2] - 128.0) * 1.05 + 128.0;
        }
        2 => {
            color[0] *= 1.08;
            color[2] *= 0.93;
        }
        3 => {
            color[0] *= 0.93;
            color[2] *= 1.08;
        }
        4 | 17 | 19 => {
            let value = if filter == 19 { luma * 0.9 + 12.0 } else { luma };
            color = [value, value, value];
        }
        5 => {
            color = [
                (color[0] - 128.0) * 0.85 + 138.0,
                (color[1] - 128.0) * 0.85 + 138.0,
                (color[2] - 128.0) * 0.85 + 138.0,
            ];
        }
        6 => {
            color = [
                (color[0] - 128.0) * 1.15 + 128.0,
                (color[1] - 128.0) * 1.15 + 128.0,
                (color[2] - 128.0) * 1.15 + 128.0,
            ];
        }
        7 | 21 => {
            for channel in &mut color {
                *channel = (*channel - 128.0) * 0.92 + 146.0;
            }
            color[0] *= 1.03;
            color[2] *= 1.02;
        }
        8 => {
            for channel in &mut color {
                *channel += 15.0;
            }
        }
        9 => {
            color[0] *= 1.06;
            color[1] *= 1.02;
            color[2] *= 0.98;
            for channel in &mut color {
                *channel += 8.0;
            }
        }
        10 => {
            for channel in &mut color {
                *channel = (*channel - 128.0) * 0.9 + 140.0;
            }
            color[2] *= 1.03;
        }
        11 => {
            color[0] = (color[0] - 128.0) * 1.2 + 128.0;
            color[1] = (color[1] - 128.0) * 1.05 + 128.0;
            color[2] = (color[2] - 128.0) * 0.95 + 128.0;
        }
        12 => {
            color[0] *= 0.9;
            color[1] *= 1.02;
            color[2] *= 1.12;
        }
        13 => {
            color[0] *= 1.1;
            color[1] *= 1.04;
            color[2] *= 0.92;
            for channel in &mut color {
                *channel += 5.0;
            }
        }
        14 => {
            color[0] *= 1.12;
            color[1] *= 0.98;
            color[2] *= 0.82;
        }
        15 => {
            color[0] *= 1.05;
            color[1] *= 1.05;
            color[2] *= 1.05;
        }
        16 => {
            for channel in &mut color {
                *channel = (*channel - 128.0) * 1.3 + 128.0;
            }
        }
        18 => {
            for channel in &mut color {
                *channel = (*channel - 128.0) * 0.9 + 136.0;
            }
        }
        20 => {
            color[0] *= 1.08;
            color[1] *= 1.04;
            color[2] *= 0.95;
        }
        22 => {
            color[0] *= 1.12;
            color[1] *= 1.02;
            color[2] *= 0.9;
        }
        23 => {
            color[0] *= 1.03;
            color[1] *= 1.06;
            color[2] *= 0.98;
            for channel in &mut color {
                *channel += 6.0;
            }
        }
        _ => {}
    }
    color
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    image: &RgbaImage,
    text: &str,
    font_data: &[u8],
    font_index: u32,
    x: i32,
    y: i32,
    size: u32,
    color: [u8; 4],
    angle_tenths: i32,
    opacity: u8,
    style: TextStyle,
) -> Result<RgbaImage> {
    let bitmap = rasterize_text(font_data, font_index, text, size, color, opacity, style)?;
    let mut out = image.clone();
    stamp_text_bitmap(&mut out, &bitmap, x, y, angle_tenths);
    Ok(out)
}

/// 把已经栅格化的文字块按指定角度盖到图上；绕文字块中心旋转。
fn stamp_text_bitmap(out: &mut RgbaImage, temp: &RgbaImage, x: i32, y: i32, angle_tenths: i32) {
    let temp_width = temp.width();
    let temp_height = temp.height();
    if angle_tenths == 0 {
        for (px, py, pixel) in temp.enumerate_pixels() {
            blend_image_pixel(out, x + px as i32, y + py as i32, *pixel);
        }
        return;
    }
    let angle = angle_tenths as f32 / 10.0 * std::f32::consts::PI / 180.0;
    let (sin, cos) = angle.sin_cos();
    let cx = x as f32 + temp_width as f32 * 0.5;
    let cy = y as f32 + temp_height as f32 * 0.5;
    let half_w = temp_width as f32 * 0.5;
    let half_h = temp_height as f32 * 0.5;
    let radius = (half_w * half_w + half_h * half_h).sqrt();
    let left = (cx - radius).floor().max(0.0) as i32;
    let top = (cy - radius).floor().max(0.0) as i32;
    let right = (cx + radius).ceil().min(out.width() as f32) as i32;
    let bottom = (cy + radius).ceil().min(out.height() as f32) as i32;
    for ty in top..bottom {
        for tx in left..right {
            let dx = tx as f32 + 0.5 - cx;
            let dy = ty as f32 + 0.5 - cy;
            let sx = cos * dx + sin * dy + half_w;
            let sy = -sin * dx + cos * dy + half_h;
            if sx < 0.0 || sy < 0.0 || sx >= temp_width as f32 || sy >= temp_height as f32 {
                continue;
            }
            let pixel = bilinear(temp, sx, sy);
            blend_image_pixel(out, tx, ty, pixel);
        }
    }
}

const TEXT_BITMAP_PADDING: f32 = 4.0;

fn text_bitmap_dimensions(
    font: &FontRef<'_>,
    text: &str,
    size: u32,
    style: TextStyle,
) -> (u32, u32) {
    let scaled = font.as_scaled(PxScale::from(size as f32));
    let advance: f32 = text.chars().map(|ch| scaled.h_advance(font.glyph_id(ch))).sum();
    let italic_width = if style.italic { scaled.ascent() * 0.22 } else { 0.0 };
    let padding = TEXT_BITMAP_PADDING * 2.0;
    let width = (advance + padding + italic_width).ceil() as u32;
    let height = (scaled.ascent() - scaled.descent() + padding).ceil() as u32;
    (width, height)
}

/// 测量与实际合成一致的文字大小，无需创建位图。
pub fn measure_text(
    font_data: &[u8],
    font_index: u32,
    text: &str,
    size: u32,
    style: TextStyle,
) -> Option<(u32, u32)> {
    let font = FontRef::try_from_slice_and_index(font_data, font_index).ok()?;
    Some(text_bitmap_dimensions(&font, text, size, style))
}

/// 把文字栅格化成一块可重复盖印的位图。
fn rasterize_text(
    font_data: &[u8],
    font_index: u32,
    text: &str,
    size: u32,
    color: [u8; 4],
    opacity: u8,
    style: TextStyle,
) -> Result<RgbaImage> {
    if text.trim().is_empty() {
        return Err(Error::Edit("文字内容不能为空".to_owned()));
    }
    if !(1..=4096).contains(&size) {
        return Err(Error::Edit("字号需要在 1–4096 之间".to_owned()));
    }
    let font = FontRef::try_from_slice_and_index(font_data, font_index)
        .map_err(|_| Error::Edit("字体解析失败".to_owned()))?;
    let scale = PxScale::from(size as f32);
    let scaled = font.as_scaled(scale);
    let pad = TEXT_BITMAP_PADDING;
    let ascent = scaled.ascent();
    let baseline = pad + ascent;
    let (width, height) = text_bitmap_dimensions(&font, text, size, style);
    if u64::from(width) * u64::from(height) > MAX_OUTPUT_PIXELS {
        return Err(Error::Edit("文字过长，请缩短文字或减小字号".to_owned()));
    }
    let mut bitmap = RgbaImage::new(width, height);
    let alpha = f32::from(color[3]) * f32::from(opacity) / 100.0;
    let mut caret = pad;
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(caret, baseline));
        if let Some(outline) = font.outline_glyph(glyph) {
            let bounds = outline.px_bounds();
            outline.draw(|x, y, coverage| {
                let mut x = bounds.min.x as i32 + x as i32;
                let y = bounds.min.y as i32 + y as i32;
                if style.italic {
                    x += ((baseline - y as f32) * 0.22).round() as i32;
                }
                for offset in 0..=i32::from(style.bold) {
                    let x = x + offset;
                    if x >= 0 && y >= 0 && x < width as i32 && y < height as i32 {
                        let pixel = bitmap.get_pixel_mut(x as u32, y as u32);
                        let alpha = (coverage * alpha).round() as u8;
                        *pixel = Rgba([color[0], color[1], color[2], pixel[3].max(alpha)]);
                    }
                }
            });
        }
        caret += scaled.h_advance(id);
    }
    let decoration = [color[0], color[1], color[2], alpha.round() as u8];
    let stroke = (size / 16).max(1);
    for (enabled, y) in [
        (style.underline, baseline + size as f32 * 0.10),
        (style.strikethrough, baseline - ascent * 0.32),
    ] {
        if enabled {
            draw_line(
                &mut bitmap,
                (pad, y),
                (caret, y),
                stroke,
                decoration,
            );
        }
    }
    Ok(bitmap)
}

fn watermark_stamp(text: RgbaImage, params: &WatermarkParams, border: StampBorder) -> RgbaImage {
    let width = text.width() * 3 / 2;
    let height = (text.height() * 2).max(width * 3 / 5);
    let pad = (params.size / 8).max(2) as f32;
    let (w, h) = (width as f32, height as f32);
    let (cx, cy) = (w * 0.5, h * 0.5);
    let mut image = RgbaImage::new(width, height);
    let color = [
        params.color[0],
        params.color[1],
        params.color[2],
        (u16::from(params.color[3]) * u16::from(params.opacity) / 100) as u8,
    ];
    let thickness = (params.size / 14).max(1);
    let mut outline = |points: &[(f32, f32)], dashed| {
        for pair in points.windows(2) {
            draw_line_dashed(&mut image, pair[0], pair[1], thickness, color, dashed);
        }
    };
    match border {
        StampBorder::Ring | StampBorder::DashedRing | StampBorder::Oval => {
            let rx = cx - pad;
            let ry = if border == StampBorder::Oval {
                cy * 0.75
            } else {
                cy - pad
            };
            let points: Vec<_> = (0..=72)
                .map(|step| {
                    let angle = step as f32 * std::f32::consts::TAU / 72.0;
                    (cx + rx * angle.cos(), cy + ry * angle.sin())
                })
                .collect();
            for (index, pair) in points.windows(2).enumerate() {
                if border != StampBorder::DashedRing || (index / 3) % 2 == 0 {
                    draw_line(&mut image, pair[0], pair[1], thickness, color);
                }
            }
        }
        StampBorder::Diamond => outline(
            &[
                (cx, pad),
                (w - pad, cy),
                (cx, h - pad),
                (pad, cy),
                (cx, pad),
            ],
            false,
        ),
        StampBorder::Triangle => outline(
            &[(pad, pad), (w - pad, pad), (cx, h - pad), (pad, pad)],
            false,
        ),
        StampBorder::DashedFrame => outline(
            &[
                (pad, pad),
                (w - pad, pad),
                (w - pad, h - pad),
                (pad, h - pad),
                (pad, pad),
            ],
            true,
        ),
        StampBorder::DoubleLine => {
            outline(&[(pad, pad), (w - pad, pad)], false);
            outline(&[(pad, h - pad), (w - pad, h - pad)], false);
        }
    }
    let y = if border == StampBorder::Triangle {
        height / 3
    } else {
        height / 2
    };
    imageops::overlay(
        &mut image,
        &text,
        i64::from((width - text.width()) / 2),
        i64::from(y.saturating_sub(text.height() / 2)),
    );
    image
}

fn watermark_text(image: &RgbaImage, params: &WatermarkParams) -> Result<RgbaImage> {
    if params.text.trim().is_empty() {
        return Err(Error::Edit("水印内容不能为空".to_owned()));
    }
    if params.size == 0 || params.size > 4096 {
        return Err(Error::Edit("水印字号需要在 1–4096 之间".to_owned()));
    }
    if params.spacing > 1000 {
        return Err(Error::Edit("水印间距不能超过 1000".to_owned()));
    }
    let temp = rasterize_text(
        &params.font,
        params.font_index,
        &params.text,
        params.size,
        params.color,
        params.opacity,
        TextStyle {
            bold: params.bold,
            ..TextStyle::default()
        },
    )?;
    let temp = match params.border {
        Some(border) => watermark_stamp(temp, params, border),
        None => temp,
    };
    let mut out = image.clone();
    if params.tile {
        let step_x = (temp.width() + params.spacing).max(1) as i32;
        let step_y = (temp.height() + params.spacing).max(1) as i32;
        let radius = ((temp.width() as f32 * 0.5).powi(2)
            + (temp.height() as f32 * 0.5).powi(2))
        .sqrt()
        .ceil() as i32;
        let mut y = -radius;
        while y < out.height() as i32 + radius {
            let mut x = -radius;
            while x < out.width() as i32 + radius {
                stamp_text_bitmap(&mut out, &temp, x, y, params.angle_tenths);
                x += step_x;
            }
            y += step_y;
        }
    } else {
        let x = (out.width() as i32 - temp.width() as i32) / 2;
        let y = (out.height() as i32 - temp.height() as i32) / 2;
        stamp_text_bitmap(&mut out, &temp, x, y, params.angle_tenths);
    }
    Ok(out)
}

fn blend_image_pixel(image: &mut RgbaImage, x: i32, y: i32, src: Rgba<u8>) {
    if x < 0 || y < 0 || x >= image.width() as i32 || y >= image.height() as i32 || src[3] == 0 {
        return;
    }
    blend_pixel(image.get_pixel_mut(x as u32, y as u32), src.0);
}

impl EditOp {
    pub fn translate_annotation(&mut self, (dx, dy): (i32, i32)) -> bool {
        let translate =
            |(x, y): (u32, u32)| (x.saturating_add_signed(dx), y.saturating_add_signed(dy));
        match self {
            EditOp::AnnotateShape { rect, .. } | EditOp::AnnotationNumber { rect, .. } => {
                (rect.x, rect.y) = translate((rect.x, rect.y));
            }
            EditOp::AnnotateLine { start, end, .. } => {
                *start = translate(*start);
                *end = translate(*end);
            }
            EditOp::AnnotateStroke { points, .. } => {
                for point in points {
                    *point = translate(*point);
                }
            }
            EditOp::Text { x, y, .. } => {
                *x = x.saturating_add(dx);
                *y = y.saturating_add(dy);
            }
            EditOp::OverlayImage { x, y, .. } => (*x, *y) = translate((*x, *y)),
            _ => return false,
        }
        true
    }

    /// 用和最终合成相同的画法生成透明标注图层。
    pub fn render_annotation(self, width: u32, height: u32) -> Result<RgbaImage> {
        if !EditDoc::is_annotation(&self) || u64::from(width) * u64::from(height) > MAX_OUTPUT_PIXELS {
            return Err(Error::Edit("标注预览超出范围".to_owned()));
        }
        self.apply(&RgbaImage::new(width, height))
    }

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
                fill,
                dashed,
            } => annotate_shape(image, rect, shape, color, thickness, fill, dashed),
            EditOp::AnnotateStroke {
                points,
                color,
                thickness,
            } => annotate_stroke(image, &points, color, thickness),
            EditOp::AnnotateLine {
                start,
                end,
                ends,
                color,
                thickness,
                dashed,
            } => {
                if !(1..=MAX_ANNOTATION_THICKNESS).contains(&thickness)
                    || [start, end]
                        .iter()
                        .any(|&(x, y)| x >= image.width() || y >= image.height())
                {
                    return Err(Error::Edit("标注端点或线宽超出范围".to_owned()));
                }
                let mut out = image.clone();
                let [start, end] = [start, end].map(|(x, y)| (x as f32 + 0.5, y as f32 + 0.5));
                draw_line_dashed(&mut out, start, end, thickness, color, dashed);
                for (wings, tip) in ends.segments(start, end, thickness as f32) {
                    for wing in wings {
                        draw_line(&mut out, wing, tip, thickness, color);
                    }
                }
                Ok(out)
            }
            EditOp::AnnotationNumber {
                rect,
                number,
                color,
                thickness,
            } => {
                if !rect.fits(image.dimensions())
                    || !(1..=MAX_ANNOTATION_THICKNESS).contains(&thickness)
                {
                    return Err(Error::Edit("序号区域或线宽超出范围".to_owned()));
                }
                Ok(annotation_number(image, rect, number, color, thickness))
            }
            EditOp::Mosaic { rect, block } => mosaic(image, rect, block),
            EditOp::MosaicBrush {
                points,
                radius,
                block,
            } => mosaic_preview(image, None, &points, radius, block),
            EditOp::OverlayImage { x, y, pixels } => {
                let mut out = image.clone();
                for (dx, dy, pixel) in pixels.enumerate_pixels() {
                    if let Some(target) =
                        out.get_pixel_mut_checked(x.saturating_add(dx), y.saturating_add(dy))
                    {
                        blend_pixel(target, pixel.0);
                    }
                }
                Ok(out)
            }
            EditOp::LocalRepair(region) => repair::apply(image, &region),
            EditOp::MosaicErase { .. }
            | EditOp::RestoreRepair { .. }
            | EditOp::ReplaceAnnotation { .. } => Err(Error::Edit("该操作需要编辑历史".to_owned())),
            EditOp::Tone(params) => tone_preview(image, &params),
            EditOp::Watermark(params) => watermark_text(image, &params),
            EditOp::RemoveAnnotation { .. } => Ok(image.clone()),
            EditOp::RotateFree { angle_tenths } => rotate_free(image, angle_tenths),
            EditOp::Text {
                text,
                font,
                font_index,
                x,
                y,
                size,
                color,
                angle_tenths,
                opacity,
                style,
            } => draw_text(
                image,
                &text,
                &font,
                font_index,
                x,
                y,
                size,
                color,
                angle_tenths,
                opacity,
                style,
            ),
            EditOp::PastePatch { rect, pixels } => {
                if !rect.fits((image.width(), image.height())) {
                    return Err(Error::Edit("恢复区域超出图像".to_owned()));
                }
                let expected = rect.width as usize * rect.height as usize * 4;
                if pixels.len() != expected {
                    return Err(Error::Edit(format!(
                        "恢复区域像素长度不符：{}，应为 {}",
                        pixels.len(),
                        expected
                    )));
                }
                let mut out = image.clone();
                for row in 0..rect.height {
                    let src = row as usize * rect.width as usize * 4;
                    let dst = ((rect.y + row) as usize * image.width() as usize + rect.x as usize)
                        * 4;
                    out.as_mut()[dst..dst + rect.width as usize * 4]
                        .copy_from_slice(&pixels[src..src + rect.width as usize * 4]);
                }
                Ok(out)
            }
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

const SKIP_MOSAIC: usize = 1;
const SKIP_REPAIR: usize = 2;

/// 编辑会话。源图始终保留，working 是当前预览/导出结果。
pub struct EditDoc {
    source: Arc<RgbaImage>,
    working: RgbaImage,
    ops: Vec<EditOp>,
    redo: Vec<EditOp>,
    saved_ops: Vec<EditOp>,
}

impl EditDoc {
    pub fn new(source: RgbaImage) -> Self {
        Self {
            working: source.clone(),
            source: Arc::new(source),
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

    /// 历史操作只读视图，供编辑器做对象选中/命中测试。
    pub fn ops(&self) -> &[EditOp] {
        &self.ops
    }

    pub fn annotation(&self, index: usize) -> Option<&EditOp> {
        let mut op = self.ops.get(index)?;
        if !Self::is_annotation(op) {
            return None;
        }
        for change in &self.ops[index + 1..] {
            match change {
                EditOp::RemoveAnnotation { target } if *target == index => return None,
                EditOp::ReplaceAnnotation {
                    target,
                    op: replacement,
                } if *target == index => op = replacement,
                _ => {}
            }
        }
        Some(op)
    }

    pub fn annotations(&self) -> impl Iterator<Item = (usize, &EditOp)> + '_ {
        let start = self
            .ops
            .iter()
            .rposition(|op| {
                matches!(
                    op,
                    EditOp::Crop(_)
                        | EditOp::CropShape { .. }
                        | EditOp::Rotate90 { .. }
                        | EditOp::RotateFree { .. }
                        | EditOp::FlipHorizontal
                        | EditOp::FlipVertical
                        | EditOp::Straighten { .. }
                        | EditOp::Resize { .. }
                )
            })
            .map_or(0, |index| index + 1);
        self.ops
            .iter()
            .enumerate()
            .skip(start)
            .rev()
            .filter_map(|(index, _)| self.annotation(index).map(|op| (index, op)))
    }

    fn is_annotation(op: &EditOp) -> bool {
        matches!(
            op,
            EditOp::AnnotateShape { .. }
                | EditOp::AnnotateStroke { .. }
                | EditOp::AnnotateLine { .. }
                | EditOp::AnnotationNumber { .. }
                | EditOp::Text { .. }
                | EditOp::OverlayImage { .. }
        )
    }

    pub fn has_repair(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, EditOp::LocalRepair(_)))
    }

    pub fn has_mosaic(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, EditOp::Mosaic { .. } | EditOp::MosaicBrush { .. }))
    }

    pub fn without_mosaic(&self) -> Result<RgbaImage> {
        Self::replay(&self.source, &self.ops, SKIP_MOSAIC, None)
    }

    /// 快照只持有源图引用和当前操作，在后台恢复未合成目标标注的画布。
    pub fn annotation_background(
        &self,
        index: usize,
    ) -> Option<impl FnOnce() -> Result<RgbaImage> + use<>> {
        self.annotation(index)?;
        let source = self.source.clone();
        let ops = self.ops.clone();
        Some(move || Self::replay(&source, &ops, 0, Some(index)))
    }

    pub fn apply(&mut self, op: EditOp) -> Result<()> {
        let count = self.ops.len();
        self.apply_next(op)?;
        if self.ops.len() != count {
            self.redo.clear();
        }
        Ok(())
    }

    fn apply_next(&mut self, op: EditOp) -> Result<()> {
        let next = match &op {
            EditOp::MosaicErase { points, radius } => {
                if !self.has_mosaic() {
                    return Ok(());
                }
                let baseline = self.without_mosaic()?;
                let next = mosaic_preview(&self.working, Some(&baseline), points, *radius, 2)?;
                if next == self.working {
                    return Ok(());
                }
                next
            }
            EditOp::RestoreRepair { points, radius } => {
                if !self.has_repair() {
                    return Ok(());
                }
                let baseline = Self::replay(&self.source, &self.ops, SKIP_REPAIR, None)?;
                let next = mosaic_preview(&self.working, Some(&baseline), points, *radius, 2)?;
                if next == self.working {
                    return Ok(());
                }
                next
            }
            EditOp::RemoveAnnotation { target } | EditOp::ReplaceAnnotation { target, .. } => {
                if self.annotation(*target).is_none() {
                    return Err(Error::Edit("要编辑的标注不存在".to_owned()));
                }
                if let EditOp::ReplaceAnnotation { op, .. } = &op {
                    if !Self::is_annotation(op) {
                        return Err(Error::Edit("替换操作必须是标注".to_owned()));
                    }
                    if self.annotation(*target) == Some(op) {
                        return Ok(());
                    }
                }
                self.ops.push(op);
                match self.rebuild() {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        self.ops.pop();
                        return Err(error);
                    }
                }
            }
            _ => op.clone().apply(&self.working)?,
        };
        self.working = next;
        self.ops.push(op);
        Ok(())
    }

    pub fn remove_op(&mut self, target: usize) -> Result<()> {
        self.apply(EditOp::RemoveAnnotation { target })
    }

    pub fn update_annotation(&mut self, target: usize, op: EditOp) -> Result<()> {
        self.apply(EditOp::ReplaceAnnotation {
            target,
            op: Box::new(op),
        })
    }

    pub fn apply_tone(&mut self, params: ToneParams) -> Result<()> {
        if matches!(self.ops.last(), Some(EditOp::Tone(_))) && self.ops != self.saved_ops {
            self.replace_op(self.ops.len() - 1, EditOp::Tone(params))
        } else {
            self.apply(EditOp::Tone(params))
        }
    }

    pub fn replace_op(&mut self, index: usize, op: EditOp) -> Result<()> {
        let Some(previous) = self.ops.get_mut(index) else {
            return Err(Error::Edit("要替换的操作不存在".to_owned()));
        };
        if *previous == op {
            return Ok(());
        }
        if matches!(
            op,
            EditOp::RemoveAnnotation { .. } | EditOp::ReplaceAnnotation { .. }
        ) {
            return Err(Error::Edit("请通过标注编辑命令变更历史".to_owned()));
        }
        let previous = std::mem::replace(previous, op);
        if let Err(error) = self.rebuild() {
            self.ops[index] = previous;
            return Err(error);
        }
        self.redo.clear();
        Ok(())
    }

    pub fn undo(&mut self) -> Result<()> {
        let Some(op) = self.ops.pop() else {
            return Ok(());
        };
        if let Err(error) = self.rebuild() {
            self.ops.push(op);
            return Err(error);
        }
        self.redo.push(op);
        Ok(())
    }

    pub fn redo(&mut self) -> Result<()> {
        let Some(op) = self.redo.last().cloned() else {
            return Ok(());
        };
        self.apply_next(op)?;
        self.redo.pop();
        Ok(())
    }

    pub fn mark_saved(&mut self) {
        self.saved_ops = self.ops.clone();
    }

    fn rebuild(&mut self) -> Result<()> {
        self.working = Self::replay(&self.source, &self.ops, 0, None)?;
        Ok(())
    }

    fn replay(
        source: &RgbaImage,
        ops: &[EditOp],
        skip: usize,
        omit_annotation: Option<usize>,
    ) -> Result<RgbaImage> {
        let mut active = vec![None; ops.len()];
        let mut skipped_effects = 0;
        for (index, op) in ops.iter().enumerate() {
            match op {
                EditOp::RemoveAnnotation { target } => {
                    let slot = active
                        .get_mut(*target)
                        .filter(|_| *target < index)
                        .ok_or_else(|| Error::Edit("要删除的标注不存在".to_owned()))?;
                    *slot = None;
                }
                EditOp::ReplaceAnnotation { target, op } => {
                    let slot = active
                        .get_mut(*target)
                        .filter(|_| *target < index)
                        .ok_or_else(|| Error::Edit("要编辑的标注不存在".to_owned()))?;
                    *slot = Some(op.as_ref());
                }
                _ => active[index] = Some(op),
            }
            match op {
                EditOp::MosaicErase { .. } => skipped_effects |= SKIP_MOSAIC,
                EditOp::RestoreRepair { .. } => skipped_effects |= SKIP_REPAIR,
                _ => {}
            }
        }
        if let Some(index) = omit_annotation {
            active[index] = None;
        }
        // Each eraser copies from the same history with only its own effect removed.
        // If both tools are used, their baselines can also need the other eraser.
        let mut versions: [Option<RgbaImage>; 4] = std::array::from_fn(|_| None);
        for variant in 0..versions.len() {
            if variant & skip == skip && variant & !(skip | skipped_effects) == 0 {
                versions[variant] = Some(source.clone());
            }
        }
        for op in active.into_iter().flatten() {
            for variant in 0..versions.len() {
                let Some(image) = versions[variant].as_ref() else {
                    continue;
                };
                let next = match op {
                    EditOp::Mosaic { .. } | EditOp::MosaicBrush { .. }
                        if variant & SKIP_MOSAIC != 0 =>
                    {
                        continue;
                    }
                    EditOp::LocalRepair(_) if variant & SKIP_REPAIR != 0 => continue,
                    EditOp::MosaicErase { points, radius }
                    | EditOp::RestoreRepair { points, radius } => {
                        let effect = if matches!(op, EditOp::MosaicErase { .. }) {
                            SKIP_MOSAIC
                        } else {
                            SKIP_REPAIR
                        };
                        if variant & effect != 0 {
                            continue;
                        }
                        let Some(baseline) = versions[variant | effect].as_ref() else {
                            continue;
                        };
                        mosaic_preview(image, Some(baseline), points, *radius, 2)?
                    }
                    _ => op.clone().apply(image)?,
                };
                versions[variant] = Some(next);
            }
        }
        Ok(versions[skip].take().expect("requested replay version"))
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
    fn annotation_preview_removes_only_the_moving_object_without_editing_history() {
        let source = RgbaImage::from_pixel(80, 56, Rgba([245, 245, 245, 255]));
        let mut doc = EditDoc::new(source.clone());
        let arrow = EditOp::AnnotateLine {
            start: (13, 16),
            end: (61, 16),
            ends: ArrowEnds::End,
            color: [240, 30, 12, 255],
            thickness: 4,
            dashed: false,
        };
        doc.apply(arrow.clone()).unwrap();
        let other = EditOp::AnnotateShape {
            rect: CropRect::new(47, 9, 19, 18).unwrap(),
            shape: AnnotationShape::Ellipse,
            color: [25, 51, 205, 255],
            thickness: 2,
            fill: None,
            dashed: false,
        };
        doc.apply(other.clone()).unwrap();
        let original = doc.working().clone();
        let background = doc.annotation_background(0).unwrap()().unwrap();
        assert_eq!(background, other.apply(&source).unwrap());
        assert_eq!(doc.op_count(), 2);
        assert_eq!(&original, doc.working());

        // Translate once to a local preview texture, then paint it at the dragged position.
        let mut sprite = arrow.clone();
        assert!(sprite.translate_annotation((-10, -4)));
        let pixels = sprite.render_annotation(58, 28).unwrap();
        let preview = EditOp::OverlayImage { x: 10, y: 24, pixels: Arc::new(pixels) }
            .apply(&background)
            .unwrap();
        let mut moved = arrow;
        assert!(moved.translate_annotation((0, 20)));
        doc.update_annotation(0, moved).unwrap();
        assert_eq!(doc.working(), &preview);
        assert_eq!(doc.op_count(), 3);
        doc.undo().unwrap();
        assert_eq!(doc.working(), &original);
    }

    #[test]
    fn arrow_ends_follow_the_selected_direction() {
        let source = RgbaImage::from_pixel(80, 40, Rgba([255; 4]));
        let draw = |ends| EditOp::AnnotateLine {
            start: (16, 20),
            end: (64, 20),
            ends,
            color: [200, 30, 10, 255],
            thickness: 4,
            dashed: false,
        }.apply(&source).unwrap();
        let line = draw(ArrowEnds::None);
        let start = draw(ArrowEnds::Start);
        let end = draw(ArrowEnds::End);
        let both = draw(ArrowEnds::Both);
        let points = |image: &RgbaImage, left| {
            let (low, high) = if left { (12, 38) } else { (42, 68) };
            (low..high).any(|x| (8..33).any(|y| image.get_pixel(x, y) != line.get_pixel(x, y)))
        };
        assert!(points(&start, true));
        assert!(!points(&start, false));
        assert!(!points(&end, true));
        assert!(points(&end, false));
        assert!(points(&both, true) && points(&both, false));
    }

    #[test]
    fn directed_line_supports_both_axes_and_short_reversed_arrows() {
        let source = RgbaImage::from_pixel(48, 48, Rgba([255; 4]));
        for (start, end, changed) in [
            ((8, 10), (39, 10), (25, 10)),
            ((12, 43), (12, 6), (12, 25)),
            ((31, 26), (12, 26), (14, 28)),
            ((21, 21), (18, 20), (18, 20)),
        ] {
            let image = EditOp::AnnotateLine {
                start,
                end,
                ends: ArrowEnds::End,
                color: [8, 12, 90, 255],
                thickness: 2,
                dashed: false,
            }
            .apply(&source)
            .unwrap();
            assert_ne!(
                image.get_pixel(changed.0, changed.1),
                source.get_pixel(changed.0, changed.1)
            );
        }
    }

    #[test]
    fn sparse_mosaic_is_continuous_and_eraser_preserves_later_edits() {
        let original = RgbaImage::from_fn(80, 64, |x, y| {
            Rgba([(x * 7 % 256) as u8, (y * 7 % 256) as u8, 0, 255])
        });
        let mut doc = EditDoc::new(original.clone());
        doc.apply(EditOp::MosaicBrush {
            points: vec![(8, 20), (68, 20)],
            radius: 6,
            block: 12,
        })
        .unwrap();
        assert_ne!(doc.working().get_pixel(35, 22), original.get_pixel(35, 22));
        let line = EditOp::AnnotateLine {
            start: (4, 20),
            end: (70, 20),
            ends: ArrowEnds::None,
            color: [255, 40, 50, 255],
            thickness: 2,
            dashed: false,
        };
        doc.apply(line).unwrap();
        doc.apply(EditOp::FlipVertical).unwrap();
        let before = doc.working().clone();
        doc.apply(EditOp::MosaicErase {
            points: vec![(28, 43), (45, 43)],
            radius: 5,
        })
        .unwrap();
        assert_eq!(doc.working().get_pixel(35, 43), before.get_pixel(35, 43));
        assert_ne!(doc.working().get_pixel(35, 41), before.get_pixel(35, 41));
        assert_eq!(doc.working().get_pixel(35, 41), original.get_pixel(35, 22));
        assert_eq!(doc.working().get_pixel(49, 47), before.get_pixel(49, 47));
        let erased = doc.working().clone();
        doc.undo().unwrap();
        assert_eq!(doc.working(), &before);
        doc.redo().unwrap();
        assert_eq!(doc.working(), &erased);
    }

    #[test]
    fn transparent_overlay_preserves_the_canvas_and_blends_edges() {
        let background = RgbaImage::from_pixel(3, 2, Rgba([20, 40, 60, 255]));
        let pixels = RgbaImage::from_fn(2, 1, |x, _| {
            Rgba([220, 40, 60, if x == 0 { 0 } else { 128 }])
        });
        let out = EditOp::OverlayImage {
            x: 1,
            y: 1,
            pixels: Arc::new(pixels),
        }
        .apply(&background)
        .unwrap();
        assert_eq!(out.get_pixel(1, 1), background.get_pixel(1, 1));
        assert!((119..=121).contains(&out.get_pixel(2, 1)[0]));
        assert_eq!(out.get_pixel(2, 1)[3], 255);
    }

    #[test]
    fn annotation_revisions_and_deletion_are_independently_undoable() {
        let mut doc = EditDoc::new(sample(48, 48));
        let line = |color| EditOp::AnnotateLine {
            start: (8, 12),
            end: (32, 12),
            ends: ArrowEnds::None,
            color,
            thickness: 2,
            dashed: false,
        };
        let red = line([255, 0, 0, 255]);
        let green = line([0, 255, 0, 255]);
        doc.apply(red.clone()).unwrap();
        doc.update_annotation(0, green.clone()).unwrap();
        assert_eq!(doc.annotation(0), Some(&green));
        assert_eq!(doc.working().get_pixel(22, 12).0, [0, 255, 0, 255]);
        doc.remove_op(0).unwrap();
        assert_eq!(doc.annotations().count(), 0);
        doc.undo().unwrap();
        assert_eq!(doc.annotation(0), Some(&green));
        doc.undo().unwrap();
        assert_eq!(doc.annotation(0), Some(&red));
        doc.redo().unwrap();
        doc.redo().unwrap();
        assert_eq!(doc.annotations().count(), 0);
    }

    #[test]
    fn repair_fills_only_its_mask_and_can_be_erased() {
        let background = Rgba([40, 90, 140, 255]);
        let foreground = Rgba([200, 30, 90, 255]);
        let mut image = RgbaImage::from_pixel(25, 25, background);
        image.put_pixel(12, 12, foreground);
        image.put_pixel(8, 8, foreground);
        let mut doc = EditDoc::new(image.clone());
        let rect = CropRect::new(8, 8, 9, 9).unwrap();
        doc.apply(EditOp::LocalRepair(RepairRegion::Ellipse(rect)))
            .unwrap();
        assert_eq!(doc.working().get_pixel(12, 12), &background);
        assert_eq!(doc.working().get_pixel(8, 8), &foreground);
        doc.apply(EditOp::RestoreRepair {
            points: vec![(12, 12)],
            radius: 3,
        })
        .unwrap();
        assert_eq!(doc.working(), &image);
        doc.undo().unwrap();
        assert_eq!(doc.working().get_pixel(12, 12), &background);
    }

    #[test]
    fn failed_history_replacement_preserves_pixels_ops_and_redo() {
        let mut doc = EditDoc::new(sample(40, 40));
        doc.apply(EditOp::FlipHorizontal).unwrap();
        doc.apply(EditOp::FlipVertical).unwrap();
        doc.undo().unwrap();
        let original = doc.working().clone();
        assert!(
            doc.replace_op(
                0,
                EditOp::Resize {
                    width: 0,
                    height: 10
                }
            )
            .is_err()
        );
        assert_eq!(doc.working(), &original);
        assert_eq!(doc.ops(), &[EditOp::FlipHorizontal]);
        assert!(doc.can_redo());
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
            fill: None,
            dashed: false,
        }
        .apply(&image)
        .unwrap();
        assert_eq!(out.get_pixel(3, 7)[0], 255);
        assert_eq!(out.get_pixel(7, 7), image.get_pixel(7, 7));
        assert_eq!(out.get_pixel(1, 1), image.get_pixel(1, 1));
        assert_eq!(out.get_pixel(13, 7), image.get_pixel(13, 7));
    }

    #[test]
    fn removing_an_annotation_is_undoable() {
        let image = RgbaImage::from_pixel(20, 20, Rgba([255, 255, 255, 255]));
        let mut doc = EditDoc::new(image.clone());
        doc.apply(EditOp::AnnotateShape {
            rect: CropRect::new(2, 2, 10, 10).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 2,
            fill: None,
            dashed: false,
        })
        .unwrap();
        assert_eq!(doc.working().get_pixel(2, 7)[0], 255);
        doc.remove_op(0).unwrap();
        assert_eq!(doc.working().get_pixel(2, 7), image.get_pixel(2, 7));
        doc.undo().unwrap();
        assert_eq!(doc.working().get_pixel(2, 7)[0], 255);
        doc.redo().unwrap();
        assert_eq!(doc.working().get_pixel(2, 7), image.get_pixel(2, 7));
    }

    #[test]
    fn rectangle_annotation_can_fill_and_dash() {
        let image = RgbaImage::from_pixel(24, 24, Rgba([255, 255, 255, 255]));
        let filled = EditOp::AnnotateShape {
            rect: CropRect::new(2, 2, 16, 16).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 2,
            fill: Some([0, 0, 255, 255]),
            dashed: false,
        }
        .apply(&image)
        .unwrap();
        assert_eq!(*filled.get_pixel(10, 10), Rgba([0, 0, 255, 255]));
        assert_eq!(*filled.get_pixel(2, 10), Rgba([255, 0, 0, 255]));
        assert_eq!(*filled.get_pixel(0, 0), Rgba([255, 255, 255, 255]));
        let dashed = EditOp::AnnotateShape {
            rect: CropRect::new(2, 2, 16, 16).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 2,
            fill: None,
            dashed: true,
        }
        .apply(&image)
        .unwrap();
        let painted = (2..18)
            .filter(|x| dashed.get_pixel(*x, 2)[1] != 255)
            .count();
        assert!(painted > 0 && painted < 16);
        // 虚线必须真的断开：顶边至少有一个着色段和一个留白段。
        assert!(
            (2..18).any(|x| dashed.get_pixel(x, 2)[1] != 255),
            "虚线顶边没有任何着色像素"
        );
        assert!(
            (2..18).any(|x| dashed.get_pixel(x, 2) == image.get_pixel(x, 2)),
            "虚线顶边没有断开"
        );
        // 实线同一行必须整段连续，防止把“画不出来”误判为虚线。
        assert_eq!(
            (2..18)
                .filter(|x| filled.get_pixel(*x, 2)[1] != 255)
                .count(),
            16
        );
    }

    #[test]
    fn ellipse_annotation_keeps_the_center_and_corners() {
        let image = sample(20, 20);
        let out = EditOp::AnnotateShape {
            rect: CropRect::new(0, 0, 20, 20).unwrap(),
            shape: AnnotationShape::Ellipse,
            color: [0, 0, 255, 255],
            thickness: 3,
            fill: None,
            dashed: false,
        }
        .apply(&image)
        .unwrap();
        assert_eq!(out.get_pixel(10, 0)[2], 255);
        assert_eq!(out.get_pixel(10, 10), image.get_pixel(10, 10));
        assert_eq!(out.get_pixel(0, 0), image.get_pixel(0, 0));

        // 虚线椭圆同样必须沿圆周断开：按 0.85 半径采样一圈，着色与留白都要有。
        let dashed = EditOp::AnnotateShape {
            rect: CropRect::new(0, 0, 20, 20).unwrap(),
            shape: AnnotationShape::Ellipse,
            color: [0, 0, 255, 255],
            thickness: 3,
            fill: None,
            dashed: true,
        }
        .apply(&image)
        .unwrap();
        let (mut painted, mut blank) = (0, 0);
        for step in 0..72 {
            let angle = std::f32::consts::TAU * step as f32 / 72.0;
            let x = (10.0 + 8.5 * angle.cos()) as u32;
            let y = (10.0 + 8.5 * angle.sin()) as u32;
            if dashed.get_pixel(x, y)[2] == 255 {
                painted += 1;
            } else {
                blank += 1;
            }
        }
        assert!(painted > 0 && blank > 0, "虚线椭圆没有断开：{painted} 着色 / {blank} 留白");
    }

    #[test]
    fn annotation_rejects_out_of_bounds_and_invalid_thickness() {
        let image = sample(10, 10);
        let out_of_bounds = EditOp::AnnotateShape {
            rect: CropRect::new(9, 9, 4, 4).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 2,
            fill: None,
            dashed: false,
        };
        assert!(out_of_bounds.apply(&image).is_err());
        let zero_thickness = EditOp::AnnotateShape {
            rect: CropRect::new(1, 1, 4, 4).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 0,
            fill: None,
            dashed: false,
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
    fn mosaic_brush_paints_only_the_circle_and_leaves_the_rest() {
        let image = sample(16, 16);
        let out = EditOp::MosaicBrush {
            points: vec![(8, 8)],
            radius: 4,
            block: 2,
        }
        .apply(&image)
        .unwrap();
        assert_eq!(out.dimensions(), image.dimensions());
        assert_eq!(out.get_pixel(8, 8), out.get_pixel(9, 9));
        assert_ne!(out.get_pixel(8, 8), image.get_pixel(8, 8));
        assert_eq!(out.get_pixel(0, 0), image.get_pixel(0, 0));
        assert_eq!(out.get_pixel(15, 15), image.get_pixel(15, 15));
    }

    #[test]
    fn mosaic_brush_rejects_empty_points_and_out_of_range_radius() {
        let image = sample(16, 16);
        assert!(
            EditOp::MosaicBrush {
                points: Vec::new(),
                radius: 4,
                block: 2,
            }
            .apply(&image)
            .is_err()
        );
        assert!(
            EditOp::MosaicBrush {
                points: vec![(4, 4)],
                radius: 0,
                block: 2,
            }
            .apply(&image)
            .is_err()
        );
        assert!(
            EditOp::MosaicBrush {
                points: vec![(4, 4)],
                radius: MAX_MOSAIC_RADIUS + 1,
                block: 2,
            }
            .apply(&image)
            .is_err()
        );
    }

    #[test]
    fn freehand_annotation_draws_along_the_points() {
        let image = RgbaImage::from_pixel(16, 16, Rgba([0, 0, 0, 255]));
        let out = EditOp::AnnotateStroke {
            points: vec![(2, 8), (8, 8), (14, 8)],
            color: [255, 0, 0, 255],
            thickness: 3,
        }
        .apply(&image)
        .unwrap();
        assert_eq!(*out.get_pixel(8, 8), Rgba([255, 0, 0, 255]));
        assert_eq!(*out.get_pixel(2, 8), Rgba([255, 0, 0, 255]));
        assert_eq!(out.get_pixel(0, 0), image.get_pixel(0, 0));
    }

    #[test]
    fn paste_patch_restores_pixels_after_mosaic() {
        let image = sample(12, 12);
        let mosaic = EditOp::MosaicBrush {
            points: vec![(6, 6)],
            radius: 4,
            block: 4,
        }
        .apply(&image)
        .unwrap();
        let rect = CropRect::new(2, 2, 8, 8).unwrap();
        let mut pixels = Vec::new();
        for y in rect.y..rect.y + rect.height {
            for x in rect.x..rect.x + rect.width {
                pixels.extend_from_slice(&image.get_pixel(x, y).0);
            }
        }
        let restored = EditOp::PastePatch { rect, pixels }.apply(&mosaic).unwrap();
        assert_eq!(restored.get_pixel(6, 6), image.get_pixel(6, 6));
        assert_eq!(restored.get_pixel(1, 1), mosaic.get_pixel(1, 1));
    }

    #[test]
    fn tone_neutral_and_brightness_are_applied() {
        let image = RgbaImage::from_pixel(4, 4, Rgba([100, 100, 100, 255]));
        let neutral = EditOp::Tone(ToneParams::default()).apply(&image).unwrap();
        assert_eq!(neutral.get_pixel(0, 0), image.get_pixel(0, 0));

        let bright = EditOp::Tone(ToneParams {
            brightness: 40,
            ..ToneParams::default()
        })
        .apply(&image)
        .unwrap();
        assert!(bright.get_pixel(0, 0)[0] > 100);
        assert_eq!(bright.get_pixel(0, 0)[3], 255);
    }

    #[test]
    fn tone_rejects_invalid_filter_and_strength() {
        let image = sample(4, 4);
        assert!(EditOp::Tone(ToneParams {
            filter: 24,
            ..ToneParams::default()
        })
        .apply(&image)
        .is_err());
        assert!(EditOp::Tone(ToneParams {
            strength: 101,
            ..ToneParams::default()
        })
        .apply(&image)
        .is_err());
    }

    #[test]
    fn tone_merges_repeated_adjustments_into_one_undo_step() {
        let image = sample(6, 6);
        let mut doc = EditDoc::new(image);
        doc.apply_tone(ToneParams {
            brightness: 10,
            ..ToneParams::default()
        })
        .unwrap();
        doc.apply_tone(ToneParams {
            brightness: 20,
            ..ToneParams::default()
        })
        .unwrap();
        assert_eq!(doc.op_count(), 1);
        doc.undo().unwrap();
        assert_eq!(doc.op_count(), 0);
    }

    #[test]
    fn rotate_free_expands_the_canvas_for_small_angles() {
        let image = RgbaImage::from_pixel(40, 20, Rgba([200, 10, 10, 255]));
        let out = rotate_free(&image, 450).unwrap();
        assert!(out.width() > 40);
        assert!(out.height() > 20);
        assert_eq!(out.get_pixel(0, 0)[3], 0);
    }

    #[test]
    fn rotate_free_quarter_turn_matches_rotate90() {
        let image = sample(4, 2);
        let out = rotate_free(&image, 900).unwrap();
        assert_eq!((out.width(), out.height()), (2, 4));
    }

    #[test]
    fn text_draws_with_a_system_font() {
        let Ok(font) = std::fs::read(r"C:\Windows\Fonts\msyh.ttc") else {
            return;
        };
        let image = RgbaImage::from_pixel(240, 120, Rgba([255, 255, 255, 255]));
        let out = EditOp::Text {
            text: "测试 A".to_owned(),
            font: Arc::new(font),
            font_index: 0,
            x: 10,
            y: 10,
            size: 48,
            color: [0, 0, 0, 255],
            angle_tenths: 0,
            opacity: 100,
            style: TextStyle::default(),
        }
        .apply(&image)
        .unwrap();
        assert!(out.pixels().any(|pixel| pixel[0] < 200));
        assert_eq!(out.get_pixel(239, 119), image.get_pixel(239, 119));
    }

    #[test]
    fn watermark_tiles_text_across_the_image() {
        let Ok(font) = std::fs::read(r"C:\Windows\Fonts\msyh.ttc") else {
            return;
        };
        let image = RgbaImage::from_pixel(400, 300, Rgba([255, 255, 255, 255]));
        let params = WatermarkParams {
            text: "水印".to_owned(),
            font: Arc::new(font),
            font_index: 0,
            size: 32,
            color: [0, 0, 0, 255],
            opacity: 100,
            angle_tenths: -150,
            spacing: 20,
            tile: true,
            bold: false,
            border: None,
        };
        let out = watermark_text(&image, &params).unwrap();
        let dark = |x0: u32, x1: u32| {
            (x0..x1)
                .flat_map(|x| (0..300).map(move |y| (x, y)))
                .filter(|(x, y)| out.get_pixel(*x, *y)[0] < 160)
                .count()
        };
        assert!(dark(0, 200) > 0);
        assert!(dark(200, 400) > 0);
    }

    #[test]
    fn replace_op_updates_without_adding_an_undo_step() {
        let mut doc = EditDoc::new(sample(20, 20));
        doc.apply(EditOp::Resize {
            width: 16,
            height: 16,
        })
        .unwrap();
        assert_eq!(doc.op_count(), 1);
        doc.replace_op(
            0,
            EditOp::Resize {
                width: 12,
                height: 12,
            },
        )
        .unwrap();
        assert_eq!(doc.op_count(), 1);
        doc.undo().unwrap();
        assert_eq!(doc.op_count(), 0);
    }

    #[test]
    fn text_rejects_empty_content() {
        let image = sample(8, 8);
        assert!(
            EditOp::Text {
                text: "  ".to_owned(),
                font: Arc::new(Vec::new()),
                font_index: 0,
                x: 0,
                y: 0,
                size: 24,
                color: [0, 0, 0, 255],
                angle_tenths: 0,
                opacity: 100,
                style: TextStyle::default(),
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
