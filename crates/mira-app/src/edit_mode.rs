//! Edit 态的骨架与 E0 裁剪工具。
//!
//! View 态保持纯图；只有进入 Edit 才出现 32px 全局栏、44px 左轨、右侧检查器
//! 和 24px 状态条。E0 的目标是把「进入编辑 → 框选裁剪 → 保存 → 回到 View」
//! 这条链路跑通，其余工具在左轨上留位、标明后续阶段。

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, CursorStyle, Entity, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, RenderImage, ScrollDelta, ScrollWheelEvent,
    Window, canvas, div, point, prelude::*, px, rgb, rgba, size, svg,
};
use image::RgbaImage;
use mira_core::edit::{
    AnnotationShape, CropRect, CropShape, EditDoc, EditOp, MAX_ANNOTATION_THICKNESS,
    MAX_STRAIGHTEN_TENTHS, ROUNDED_RADIUS_RATIO, export,
};
use mira_core::{decode, fileops, resize, view};

use crate::text_input::TextInput;
use crate::theme::Palette;
use crate::{Viewer, center_next_dialog, chrome, icons};

pub(crate) const BAR_H: f32 = 42.0;
/// 最右侧一级工具竖轨与 header 同厚，避免竖轨看起来比顶栏粗。
pub(crate) const RAIL_W: f32 = BAR_H;
/// 二级参数浮动卡的宽度。
pub(crate) const INSPECTOR_W: f32 = 292.0;
/// 底部状态栏与 header 同厚。
pub(crate) const STATUS_H: f32 = BAR_H;
const CARD_MARGIN: f32 = 8.0;
/// 编辑态浮卡与缩放胶囊共用同一个底边距，避免贴底。
const FLOATING_BOTTOM: f32 = 20.0;
/// 窗口窄于这个宽度时收起右侧卡片，优先保住画布。
const INSPECTOR_MIN_WINDOW: f32 = 680.0;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditMode {
    View,
    Edit,
}

/// 用户想从哪里离开编辑：返回看图，还是直接关窗。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExitIntent {
    Edit,
    Window,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditTool {
    Crop,
    Rotate,
    Annotate,
    Mosaic,
    Adjust,
    Filter,
    Watermark,
    Sticker,
    Ai,
}

pub(crate) const TOOLS: [EditTool; 8] = [
    EditTool::Crop,
    EditTool::Annotate,
    EditTool::Mosaic,
    EditTool::Adjust,
    EditTool::Filter,
    EditTool::Watermark,
    EditTool::Sticker,
    EditTool::Ai,
];

impl EditTool {
    pub(crate) fn icon(self) -> &'static str {
        match self {
            EditTool::Crop => "crop",
            EditTool::Rotate => "rotate",
            EditTool::Annotate => "annotate",
            EditTool::Mosaic => "mosaic",
            EditTool::Adjust => "adjust",
            EditTool::Filter => "filter",
            EditTool::Watermark => "watermark",
            EditTool::Sticker => "sticker",
            EditTool::Ai => "ai",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            EditTool::Crop => "裁剪",
            EditTool::Rotate => "旋转",
            EditTool::Annotate => "标注",
            EditTool::Mosaic => "马赛克",
            EditTool::Adjust => "调色",
            EditTool::Filter => "滤镜",
            EditTool::Watermark => "水印",
            EditTool::Sticker => "素材",
            EditTool::Ai => "AI",
        }
    }

    /// 一级入口归集：WPS 把裁剪、旋转、翻转、改尺寸放在同一个「裁剪旋转」里。
    pub(crate) fn group(self) -> Self {
        match self {
            EditTool::Rotate => EditTool::Crop,
            other => other,
        }
    }

    pub(crate) fn category_label(self) -> &'static str {
        if matches!(self, EditTool::Crop | EditTool::Rotate) {
            "裁剪旋转"
        } else {
            self.label()
        }
    }

    pub(crate) fn ready(self) -> bool {
        matches!(
            self,
            EditTool::Crop | EditTool::Rotate | EditTool::Annotate | EditTool::Mosaic
        )
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct CropRectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl CropRectF {
    fn from_points(a: (f32, f32), b: (f32, f32), bounds: (f32, f32)) -> Self {
        let left = a.0.min(b.0).clamp(0.0, bounds.0);
        let top = a.1.min(b.1).clamp(0.0, bounds.1);
        let right = a.0.max(b.0).clamp(0.0, bounds.0);
        let bottom = a.1.max(b.1).clamp(0.0, bounds.1);
        Self {
            x: left,
            y: top,
            width: (right - left).max(0.0),
            height: (bottom - top).max(0.0),
        }
    }

    fn from_edges(left: f32, top: f32, right: f32, bottom: f32, bounds: (f32, f32)) -> Self {
        Self::from_points((left, top), (right, bottom), bounds)
    }

    fn right(self) -> f32 {
        self.x + self.width
    }

    fn bottom(self) -> f32 {
        self.y + self.height
    }

    fn contains(self, point: (f32, f32)) -> bool {
        point.0 >= self.x
            && point.0 <= self.right()
            && point.1 >= self.y
            && point.1 <= self.bottom()
    }

    fn is_tiny(self) -> bool {
        self.width < 2.0 || self.height < 2.0
    }

    fn is_full(self, bounds: (f32, f32)) -> bool {
        self.x <= 0.5
            && self.y <= 0.5
            && self.right() >= bounds.0 - 0.5
            && self.bottom() >= bounds.1 - 0.5
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum CropAspect {
    Free,
    Original,
    Square,
    FourThree,
    ThreeTwo,
    SixteenNine,
}

impl CropAspect {
    pub(crate) const ALL: [CropAspect; 6] = [
        CropAspect::Free,
        CropAspect::Original,
        CropAspect::Square,
        CropAspect::FourThree,
        CropAspect::ThreeTwo,
        CropAspect::SixteenNine,
    ];

    fn label(self) -> &'static str {
        match self {
            CropAspect::Free => "自由",
            CropAspect::Original => "原图",
            CropAspect::Square => "1:1",
            CropAspect::FourThree => "4:3",
            CropAspect::ThreeTwo => "3:2",
            CropAspect::SixteenNine => "16:9",
        }
    }

    fn id(self) -> &'static str {
        match self {
            CropAspect::Free => "crop-aspect-free",
            CropAspect::Original => "crop-aspect-original",
            CropAspect::Square => "crop-aspect-square",
            CropAspect::FourThree => "crop-aspect-4-3",
            CropAspect::ThreeTwo => "crop-aspect-3-2",
            CropAspect::SixteenNine => "crop-aspect-16-9",
        }
    }

    /// 返回“宽 / 高”；自由裁剪返回 None。
    fn ratio(self, bounds: (f32, f32)) -> Option<f32> {
        match self {
            CropAspect::Free => None,
            CropAspect::Original if bounds.0 > 0.0 && bounds.1 > 0.0 => Some(bounds.0 / bounds.1),
            CropAspect::Original => Some(1.0),
            CropAspect::Square => Some(1.0),
            CropAspect::FourThree => Some(4.0 / 3.0),
            CropAspect::ThreeTwo => Some(3.0 / 2.0),
            CropAspect::SixteenNine => Some(16.0 / 9.0),
        }
    }
}

const CROP_SHAPES: [CropShape; 3] = [
    CropShape::Rectangle,
    CropShape::Ellipse,
    CropShape::Rounded,
];

const ANNOTATION_SHAPES: [AnnotationShape; 2] =
    [AnnotationShape::Rectangle, AnnotationShape::Ellipse];

const ANNOTATION_COLORS: [(&str, [u8; 4]); 6] = [
    ("红", [232, 64, 58, 255]),
    ("橙", [243, 156, 18, 255]),
    ("黄", [247, 203, 55, 255]),
    ("绿", [39, 174, 96, 255]),
    ("蓝", [43, 108, 255, 255]),
    ("黑", [30, 31, 34, 255]),
];

const ANNOTATION_WIDTHS: [u32; 4] = [4, 8, 16, 32];

const MOSAIC_BLOCKS: [u32; 4] = [8, 16, 24, 32];

fn annotation_shape_label(shape: AnnotationShape) -> &'static str {
    match shape {
        AnnotationShape::Rectangle => "矩形",
        AnnotationShape::Ellipse => "椭圆",
    }
}

fn annotation_shape_id(shape: AnnotationShape) -> &'static str {
    match shape {
        AnnotationShape::Rectangle => "annotate-shape-rectangle",
        AnnotationShape::Ellipse => "annotate-shape-ellipse",
    }
}

fn annotation_color(color: [u8; 4]) -> Hsla {
    Hsla::from(gpui::rgba(u32::from_be_bytes(color)))
}

/// 输出尺寸预设：标签、宽、高。
const RESIZE_PRESETS: [(&str, u32, u32); 4] = [
    ("1080p", 1920, 1080),
    ("720p", 1280, 720),
    ("方形", 1080, 1080),
    ("A4", 2480, 3508),
];

fn crop_shape_label(shape: CropShape) -> &'static str {
    match shape {
        CropShape::Rectangle => "矩形",
        CropShape::Ellipse => "椭圆",
        CropShape::Rounded => "圆角",
    }
}

fn crop_shape_id(shape: CropShape) -> &'static str {
    match shape {
        CropShape::Rectangle => "crop-shape-rectangle",
        CropShape::Ellipse => "crop-shape-ellipse",
        CropShape::Rounded => "crop-shape-rounded",
    }
}

/// 在图像中央放一个 80% 大小的固定比例选框。
fn centered_aspect_crop(bounds: (f32, f32), ratio: f32) -> CropRectF {
    let mut width = bounds.0 * 0.8;
    let mut height = width / ratio;
    if height > bounds.1 * 0.8 {
        height = bounds.1 * 0.8;
        width = height * ratio;
    }
    CropRectF {
        x: ((bounds.0 - width) / 2.0).max(0.0),
        y: ((bounds.1 - height) / 2.0).max(0.0),
        width: width.max(1.0).min(bounds.0.max(1.0)),
        height: height.max(1.0).min(bounds.1.max(1.0)),
    }
}

/// 保持中心点，把已有选框调成指定比例并夹回图像内。
fn fit_crop_to_aspect(rect: CropRectF, ratio: f32, bounds: (f32, f32)) -> CropRectF {
    let center = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    let mut width = rect.width.max(1.0);
    let mut height = width / ratio;
    if height > bounds.1 {
        height = bounds.1;
        width = height * ratio;
    }
    if width > bounds.0 {
        width = bounds.0;
        height = width / ratio;
    }
    width = width.clamp(1.0, bounds.0.max(1.0));
    height = height.clamp(1.0, bounds.1.max(1.0));
    CropRectF {
        x: (center.0 - width / 2.0).clamp(0.0, (bounds.0 - width).max(0.0)),
        y: (center.1 - height / 2.0).clamp(0.0, (bounds.1 - height).max(0.0)),
        width,
        height,
    }
}

/// 从固定锚点拖出的、受比例约束的选框。
fn aspect_rect_from_anchor(
    anchor: (f32, f32),
    current: (f32, f32),
    ratio: f32,
    bounds: (f32, f32),
) -> CropRectF {
    let dx = current.0 - anchor.0;
    let dy = current.1 - anchor.1;
    let sx = if dx < 0.0 { -1.0 } else { 1.0 };
    let sy = if dy < 0.0 { -1.0 } else { 1.0 };
    let mut width = dx.abs();
    let mut height = dy.abs();

    if height <= f32::EPSILON || (width > f32::EPSILON && width / height >= ratio) {
        height = width / ratio;
    } else {
        width = height * ratio;
    }

    let max_width = if sx > 0.0 {
        bounds.0 - anchor.0
    } else {
        anchor.0
    }
    .max(0.0);
    let max_height = if sy > 0.0 {
        bounds.1 - anchor.1
    } else {
        anchor.1
    }
    .max(0.0);

    if width > max_width {
        width = max_width;
        height = width / ratio;
    }
    if height > max_height {
        height = max_height;
        width = height * ratio;
    }

    CropRectF::from_edges(
        anchor.0,
        anchor.1,
        anchor.0 + sx * width,
        anchor.1 + sy * height,
        bounds,
    )
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ResizeUnit {
    Px,
    Cm,
    Mm,
    In,
}

impl ResizeUnit {
    const ALL: [ResizeUnit; 4] = [
        ResizeUnit::Px,
        ResizeUnit::Cm,
        ResizeUnit::Mm,
        ResizeUnit::In,
    ];

    fn label(self) -> &'static str {
        match self {
            ResizeUnit::Px => "px",
            ResizeUnit::Cm => "cm",
            ResizeUnit::Mm => "mm",
            ResizeUnit::In => "in",
        }
    }

    /// 96 DPI 下的每单位像素数。
    fn factor(self) -> f32 {
        match self {
            ResizeUnit::Px => 1.0,
            ResizeUnit::Cm => 96.0 / 2.54,
            ResizeUnit::Mm => 96.0 / 25.4,
            ResizeUnit::In => 96.0,
        }
    }

    fn format(self, pixels: u32) -> String {
        match self {
            ResizeUnit::Px => pixels.to_string(),
            _ => format!("{:.1}", pixels as f32 / self.factor()),
        }
    }

    fn parse(self, text: &str) -> Option<u32> {
        let value = text.trim().parse::<f32>().ok()?;
        if !value.is_finite() || value <= 0.0 {
            return None;
        }
        let pixels = (value * self.factor()).round();
        if !(1.0..=100_000.0).contains(&pixels) {
            return None;
        }
        Some(pixels as u32)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ResizeField {
    Width,
    Height,
}

struct ResizeInput {
    field: ResizeField,
    input: Entity<TextInput>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DragKind {
    New,
    Move,
    Nw,
    Ne,
    Sw,
    Se,
}

#[derive(Copy, Clone, Debug)]
struct CropDrag {
    kind: DragKind,
    anchor: (f32, f32),
    base: Option<CropRectF>,
}

pub(crate) struct EditSession {
    doc: EditDoc,
    tool: EditTool,
    crop: Option<CropRectF>,
    crop_drag: Option<CropDrag>,
    crop_aspect: CropAspect,
    crop_shape: CropShape,
    annotate_shape: AnnotationShape,
    annotate_color: [u8; 4],
    annotate_thickness: u32,
    annotate_rect: Option<CropRectF>,
    annotate_drag: Option<(f32, f32)>,
    mosaic_block: u32,
    mosaic_rect: Option<CropRectF>,
    mosaic_drag: Option<(f32, f32)>,
    straighten_angle: f32,
    straighten_input: Option<Entity<TextInput>>,
    resize_width: u32,
    resize_height: u32,
    resize_unit: ResizeUnit,
    resize_lock: bool,
    resize_input: Option<ResizeInput>,
    texture: Option<Arc<RenderImage>>,
    texture_generation: u64,
    view: view::View,
    fit: bool,
    saved: bool,
}

impl EditSession {
    fn new(source: RgbaImage) -> Self {
        let width = source.width();
        let height = source.height();
        Self {
            doc: EditDoc::new(source),
            tool: EditTool::Crop,
            crop: None,
            crop_drag: None,
            crop_aspect: CropAspect::Free,
            crop_shape: CropShape::Rectangle,
            annotate_shape: AnnotationShape::Rectangle,
            annotate_color: ANNOTATION_COLORS[0].1,
            annotate_thickness: 16,
            annotate_rect: None,
            annotate_drag: None,
            mosaic_block: 16,
            mosaic_rect: None,
            mosaic_drag: None,
            straighten_angle: 0.0,
            straighten_input: None,
            resize_width: width,
            resize_height: height,
            resize_unit: ResizeUnit::Px,
            resize_lock: true,
            resize_input: None,
            texture: None,
            texture_generation: 0,
            view: view::View {
                scale: 1.0,
                offset: (0.0, 0.0),
            },
            fit: true,
            saved: false,
        }
    }

    fn dimensions(&self) -> (f32, f32) {
        (self.doc.width() as f32, self.doc.height() as f32)
    }

    fn sync_resize_fields(&mut self) {
        self.resize_width = self.doc.width();
        self.resize_height = self.doc.height();
    }

    fn set_resize_value(&mut self, field: ResizeField, value: u32) {
        let value = value.max(1);
        let (width, height) = self.doc.dimensions();
        match field {
            ResizeField::Width => {
                self.resize_width = value;
                if self.resize_lock && width > 0 {
                    self.resize_height =
                        ((u128::from(value) * u128::from(height) + u128::from(width) / 2)
                            / u128::from(width))
                        .max(1)
                        .min(u128::from(u32::MAX)) as u32;
                }
            }
            ResizeField::Height => {
                self.resize_height = value;
                if self.resize_lock && height > 0 {
                    self.resize_width =
                        ((u128::from(value) * u128::from(width) + u128::from(height) / 2)
                            / u128::from(height))
                        .max(1)
                        .min(u128::from(u32::MAX)) as u32;
                }
            }
        }
    }

    fn resize_target(&self) -> (u32, u32) {
        (self.resize_width, self.resize_height)
    }

    fn resize_is_changed(&self) -> bool {
        (self.resize_width, self.resize_height) != self.doc.dimensions()
    }
}

#[derive(Copy, Clone, Debug)]
struct EditGeom {
    /// 画布在窗口里的位置
    canvas_x: f32,
    canvas_y: f32,
    canvas_w: f32,
    canvas_h: f32,
    scale: f32,
    offset_x: f32,
    offset_y: f32,
    image_w: f32,
    image_h: f32,
}

impl EditGeom {
    fn image_x(self) -> f32 {
        self.canvas_x + self.offset_x
    }

    fn image_y(self) -> f32 {
        self.canvas_y + self.offset_y
    }

    fn image_rect(self) -> (f32, f32, f32, f32) {
        (
            self.image_x(),
            self.image_y(),
            self.image_w,
            self.image_h,
        )
    }

    fn screen_to_image(self, point: (f32, f32)) -> Option<(f32, f32)> {
        if self.scale <= 0.0 {
            return None;
        }
        let x = (point.0 - self.image_x()) / self.scale;
        let y = (point.1 - self.image_y()) / self.scale;
        if x < 0.0 || y < 0.0 || x > self.image_w / self.scale || y > self.image_h / self.scale {
            return None;
        }
        Some((x, y))
    }

    fn screen_to_image_clamped(self, point: (f32, f32)) -> (f32, f32) {
        let width = self.image_w / self.scale.max(f32::EPSILON);
        let height = self.image_h / self.scale.max(f32::EPSILON);
        (
            ((point.0 - self.image_x()) / self.scale).clamp(0.0, width),
            ((point.1 - self.image_y()) / self.scale).clamp(0.0, height),
        )
    }

    fn image_to_screen(self, point: (f32, f32)) -> (f32, f32) {
        (
            self.image_x() + point.0 * self.scale,
            self.image_y() + point.1 * self.scale,
        )
    }
}

impl Viewer {
    pub(crate) fn enter_edit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditMode::Edit {
            return;
        }
        let path = self.path.clone();
        let generation = self.generation;

        self.mode = EditMode::Edit;
        self.editor = None;
        self.edit_loading = true;
        self.edit_error = None;
        self.chrome_visible = true;
        self.chrome_anim_epoch = self.chrome_anim_epoch.wrapping_add(1);
        self.edit_restore = Some((self.view, self.fit));
        self.edge_hint = None;
        self.drag_last = None;
        self.toast = None;
        self.title_pending = Some(self.title());

        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { decode::decode(&path) })
                .await;

            this.update(cx, |viewer, cx| {
                if viewer.mode != EditMode::Edit || viewer.generation != generation {
                    return;
                }
                viewer.edit_loading = false;
                match decoded {
                    Ok(rgba) => {
                        let mut editor = EditSession::new(rgba);
                        let bounds = editor.dimensions();
                        editor.crop = Some(CropRectF {
                            x: 0.0,
                            y: 0.0,
                            width: bounds.0.max(1.0),
                            height: bounds.1.max(1.0),
                        });
                        viewer.editor = Some(editor);
                        viewer.refresh_edit_texture(cx);
                    }
                    Err(error) => {
                        viewer.edit_error = Some(error.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn refresh_edit_texture(&mut self, cx: &mut Context<Self>) {
        let (canvas_w, canvas_h) = self.edit_canvas_size();
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let rgba = editor.doc.working().clone();
        editor.texture_generation += 1;
        let generation = editor.texture_generation;
        editor.texture = None;

        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn(async move {
                    resize::fit_to_viewport(
                        rgba,
                        (canvas_w.max(1.0) as u32, canvas_h.max(1.0) as u32),
                    )
                })
                .await;

            this.update(cx, |viewer, cx| {
                let Some(editor) = viewer.editor.as_mut() else {
                    return;
                };
                if editor.texture_generation != generation {
                    return;
                }
                match prepared {
                    Ok(rgba) => {
                        editor.texture =
                            Some(Arc::new(crate::render_image_from_rgba(rgba)));
                    }
                    Err(error) => {
                        viewer.toast = Some(error.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn edit_canvas_size(&self) -> (f32, f32) {
        let inspector = if self.viewport.0 >= INSPECTOR_MIN_WINDOW {
            RAIL_W + INSPECTOR_W + CARD_MARGIN * 2.0
        } else {
            0.0
        };
        (
            (self.viewport.0 - inspector).max(1.0),
            (self.viewport.1 - BAR_H - STATUS_H).max(1.0),
        )
    }

    fn sync_edit_view(&mut self) {
        let canvas = self.edit_canvas_size();
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let image = (editor.doc.width() as f32, editor.doc.height() as f32);
        editor.view = if editor.fit {
            view::fitted_padded(image, canvas, view::FIT_PADDING)
        } else {
            view::clamp(image, canvas, editor.view)
        };
    }

    fn edit_geom(&self) -> Option<EditGeom> {
        let editor = self.editor.as_ref()?;
        let (canvas_w, canvas_h) = self.edit_canvas_size();
        let image = editor.dimensions();
        Some(EditGeom {
            canvas_x: 0.0,
            canvas_y: BAR_H,
            canvas_w,
            canvas_h,
            scale: editor.view.scale,
            offset_x: editor.view.offset.0,
            offset_y: editor.view.offset.1,
            image_w: image.0 * editor.view.scale,
            image_h: image.1 * editor.view.scale,
        })
    }

    fn select_tool(&mut self, tool: EditTool, cx: &mut Context<Self>) {
        if !tool.ready() {
            return;
        }
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.tool.group() == tool.group() && editor.tool != tool {
            // 已经在这个一级工具里（例如正停在「旋转」子页），点竖轨不要弹回「裁剪」。
            cx.notify();
            return;
        }
        if editor.tool != tool {
            editor.tool = tool;
            editor.crop = None;
            editor.crop_drag = None;
            editor.annotate_rect = None;
            editor.annotate_drag = None;
            editor.mosaic_rect = None;
            editor.mosaic_drag = None;
        }
        if tool == EditTool::Crop && editor.crop.is_none() {
            let bounds = editor.dimensions();
            editor.crop = Some(CropRectF {
                x: 0.0,
                y: 0.0,
                width: bounds.0.max(1.0),
                height: bounds.1.max(1.0),
            });
        }
        cx.notify();
    }

    fn apply_crop(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(selection) = editor.crop else {
            return;
        };
        let dimensions = editor.doc.dimensions();
        let shape = editor.crop_shape;
        if shape == CropShape::Rectangle
            && selection.is_full((dimensions.0 as f32, dimensions.1 as f32))
        {
            editor.crop = None;
            cx.notify();
            return;
        }
        let Some(rect) = CropRect::from_f32(
            selection.x,
            selection.y,
            selection.width,
            selection.height,
            dimensions,
        ) else {
            editor.crop = None;
            cx.notify();
            return;
        };

        let op = if shape == CropShape::Rectangle {
            EditOp::Crop(rect)
        } else {
            EditOp::CropShape { rect, shape }
        };
        match editor.doc.apply(op) {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.crop_shape = CropShape::Rectangle;
                editor.resize_input = None;
                editor.fit = true;
                editor.sync_resize_fields();
                self.refresh_edit_texture(cx);
            }
            Err(error) => {
                self.toast = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn apply_edit_op(&mut self, op: EditOp, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match editor.doc.apply(op) {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.annotate_rect = None;
                editor.annotate_drag = None;
                editor.mosaic_rect = None;
                editor.mosaic_drag = None;
                editor.resize_input = None;
                editor.fit = true;
                editor.sync_resize_fields();
                self.refresh_edit_texture(cx);
            }
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    fn rotate_edit(&mut self, clockwise: bool, cx: &mut Context<Self>) {
        self.apply_edit_op(EditOp::Rotate90 { clockwise }, cx);
    }

    fn flip_edit(&mut self, horizontal: bool, cx: &mut Context<Self>) {
        self.apply_edit_op(
            if horizontal {
                EditOp::FlipHorizontal
            } else {
                EditOp::FlipVertical
            },
            cx,
        );
    }

    fn set_crop_aspect(&mut self, aspect: CropAspect, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        editor.crop_aspect = aspect;
        let bounds = editor.dimensions();
        if let Some(ratio) = aspect.ratio(bounds) {
            let rect = editor
                .crop
                .map(|rect| fit_crop_to_aspect(rect, ratio, bounds))
                .unwrap_or_else(|| centered_aspect_crop(bounds, ratio));
            editor.crop = Some(rect);
            editor.crop_drag = None;
        }
        cx.notify();
    }

    fn set_crop_shape(&mut self, shape: CropShape, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.crop_shape = shape;
        }
        cx.notify();
    }

    fn set_annotate_shape(&mut self, shape: AnnotationShape, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_shape = shape;
        }
        cx.notify();
    }

    fn set_annotate_color(&mut self, color: [u8; 4], cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_color = color;
        }
        cx.notify();
    }

    fn set_annotate_thickness(&mut self, thickness: u32, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_thickness = thickness.clamp(1, MAX_ANNOTATION_THICKNESS);
        }
        cx.notify();
    }

    fn apply_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let Some(selection) = editor.annotate_rect else {
            self.toast = Some("请先在图上框选标注区域".to_owned());
            cx.notify();
            return;
        };
        let dimensions = editor.doc.dimensions();
        let Some(rect) = CropRect::from_f32(
            selection.x,
            selection.y,
            selection.width,
            selection.height,
            dimensions,
        ) else {
            self.toast = Some("标注区域无效".to_owned());
            cx.notify();
            return;
        };
        let shape = editor.annotate_shape;
        let color = editor.annotate_color;
        let thickness = editor.annotate_thickness;
        self.apply_edit_op(
            EditOp::AnnotateShape {
                rect,
                shape,
                color,
                thickness,
            },
            cx,
        );
        cx.notify();
    }


    fn set_mosaic_block(&mut self, block: u32, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.mosaic_block = block;
        }
        cx.notify();
    }

    fn apply_mosaic(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let Some(selection) = editor.mosaic_rect else {
            self.toast = Some("请先在图上框选马赛克区域".to_owned());
            cx.notify();
            return;
        };
        let dimensions = editor.doc.dimensions();
        let Some(rect) = CropRect::from_f32(
            selection.x,
            selection.y,
            selection.width,
            selection.height,
            dimensions,
        ) else {
            self.toast = Some("马赛克区域无效".to_owned());
            cx.notify();
            return;
        };
        let block = editor.mosaic_block;
        self.apply_edit_op(EditOp::Mosaic { rect, block }, cx);
    }

    fn begin_straighten_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_resize_input(None, cx);
        if let Some(input) = self
            .editor
            .as_ref()
            .and_then(|editor| editor.straighten_input.clone())
        {
            window.focus(&input.read(cx).focus_handle());
            return;
        }
        let Some(angle) = self.editor.as_ref().map(|editor| editor.straighten_angle) else {
            return;
        };
        let color = Hsla::from(rgb(Palette::for_window(window.appearance()).text));
        let input = cx.new(|cx| TextInput::new(format!("{angle:.1}"), color, cx));
        window.focus(&input.read(cx).focus_handle());
        if let Some(editor) = self.editor.as_mut() {
            editor.straighten_input = Some(input);
        }
        cx.notify();
    }

    fn commit_straighten_input(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(input) = editor.straighten_input.take() else {
            return;
        };
        let text = input.read(cx).text().trim().to_owned();
        match text.parse::<f32>() {
            Ok(value)
                if value.is_finite()
                    && value.abs() <= MAX_STRAIGHTEN_TENTHS as f32 / 10.0 =>
            {
                editor.straighten_angle = value;
            }
            _ => {
                self.toast = Some(format!(
                    "请输入 -{} 到 {} 之间的角度",
                    MAX_STRAIGHTEN_TENTHS / 10,
                    MAX_STRAIGHTEN_TENTHS / 10
                ));
            }
        }
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    fn cancel_straighten_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.straighten_input.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    fn adjust_straighten(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.commit_straighten_input(None, cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.straighten_angle = (editor.straighten_angle + delta)
                .clamp(
                    -(MAX_STRAIGHTEN_TENTHS as f32 / 10.0),
                    MAX_STRAIGHTEN_TENTHS as f32 / 10.0,
                )
                .round();
        }
        cx.notify();
    }

    fn apply_straighten(&mut self, cx: &mut Context<Self>) {
        self.commit_straighten_input(None, cx);
        let Some(angle) = self.editor.as_ref().map(|editor| editor.straighten_angle) else {
            return;
        };
        if angle.abs() < 0.05 {
            self.toast = Some("角度未变化".to_owned());
            cx.notify();
            return;
        }
        let angle_tenths = (angle * 10.0).round() as i32;
        let before = self
            .editor
            .as_ref()
            .map(|editor| editor.doc.op_count())
            .unwrap_or(0);
        self.apply_edit_op(EditOp::Straighten { angle_tenths }, cx);
        if let Some(editor) = self.editor.as_mut() {
            if editor.doc.op_count() != before {
                editor.straighten_angle = 0.0;
                editor.straighten_input = None;
            }
        }
        cx.notify();
    }

    fn begin_resize_input(
        &mut self,
        field: ResizeField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_straighten_input(None, cx);
        self.commit_resize_input(None, cx);
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        if editor.resize_input.as_ref().map(|state| state.field) == Some(field) {
            return;
        }
        let value = match field {
            ResizeField::Width => editor.resize_width,
            ResizeField::Height => editor.resize_height,
        };
        let value = editor.resize_unit.format(value);
        let color = Hsla::from(rgb(Palette::for_window(window.appearance()).text));
        let input = cx.new(|cx| TextInput::new(value, color, cx));
        window.focus(&input.read(cx).focus_handle());
        if let Some(editor) = self.editor.as_mut() {
            editor.resize_input = Some(ResizeInput { field, input });
        }
        cx.notify();
    }

    fn commit_resize_input(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(state) = editor.resize_input.take() else {
            return;
        };
        let text = state.input.read(cx).text().trim().to_owned();
        match editor.resize_unit.parse(&text) {
            Some(value) => editor.set_resize_value(state.field, value),
            None => {
                self.toast = Some("请输入有效的尺寸".to_owned());
            }
        }
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    fn cancel_resize_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.resize_input.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    fn set_resize_unit(&mut self, unit: ResizeUnit, cx: &mut Context<Self>) {
        self.commit_resize_input(None, cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.resize_unit = unit;
            editor.resize_input = None;
        }
        cx.notify();
    }

    fn set_resize_preset(&mut self, width: u32, height: u32, cx: &mut Context<Self>) {
        self.commit_resize_input(None, cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.resize_width = width.max(1);
            editor.resize_height = height.max(1);
            editor.resize_lock = false;
            editor.resize_input = None;
        }
        cx.notify();
    }

    fn apply_resize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_resize_input(Some(window), cx);
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        if !editor.resize_is_changed() {
            self.toast = Some("尺寸未变化".to_owned());
            cx.notify();
            return;
        }
        let (width, height) = editor.resize_target();
        self.apply_edit_op(EditOp::Resize { width, height }, cx);
    }

    fn undo_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match editor.doc.undo() {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.annotate_rect = None;
                editor.annotate_drag = None;
                editor.mosaic_rect = None;
                editor.mosaic_drag = None;
                editor.resize_input = None;
                editor.fit = true;
                editor.sync_resize_fields();
                self.refresh_edit_texture(cx);
            }
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    fn redo_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match editor.doc.redo() {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.annotate_rect = None;
                editor.annotate_drag = None;
                editor.mosaic_rect = None;
                editor.mosaic_drag = None;
                editor.resize_input = None;
                editor.fit = true;
                editor.sync_resize_fields();
                self.refresh_edit_texture(cx);
            }
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    pub(crate) fn request_exit_edit(
        &mut self,
        intent: ExitIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mode != EditMode::Edit {
            return true;
        }
        let dirty = self
            .editor
            .as_ref()
            .map(|editor| editor.doc.is_dirty())
            .unwrap_or(false);

        if dirty {
            if self.edit_exit_prompt.is_none() {
                self.edit_exit_prompt = Some(intent);
                cx.notify();
            }
            return false;
        }

        self.exit_edit(false, window, cx);
        true
    }

    fn confirm_exit_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(intent) = self.edit_exit_prompt.take() else {
            return;
        };
        if !self.save_editor(false, cx) {
            self.edit_exit_prompt = Some(intent);
            cx.notify();
            return;
        }
        self.exit_edit(true, window, cx);
        if intent == ExitIntent::Window {
            window.remove_window();
            cx.quit();
        }
    }

    fn confirm_exit_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(intent) = self.edit_exit_prompt.take() else {
            return;
        };
        self.exit_edit(false, window, cx);
        if intent == ExitIntent::Window {
            window.remove_window();
            cx.quit();
        }
    }

    fn cancel_exit_prompt(&mut self, cx: &mut Context<Self>) {
        if self.edit_exit_prompt.take().is_some() {
            cx.notify();
        }
    }

    /// 系统关闭（Alt+F4 / 任务栏关闭）先过未保存确认。
    pub(crate) fn allow_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.mode != EditMode::Edit {
            return true;
        }
        self.request_exit_edit(ExitIntent::Window, window, cx)
    }

    fn exit_edit(&mut self, reload: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = EditMode::View;
        self.editor = None;
        self.edit_loading = false;
        self.edit_error = None;
        self.drag_last = None;
        self.edge_hint = None;

        if reload {
            self.edit_restore = None;
            self.cache.retain(|entry| entry.path != self.path);
            self.texture = None;
            let index = self.index.min(self.list.len().saturating_sub(1));
            self.show(index, cx);
        } else if let Some((view, fit)) = self.edit_restore.take() {
            self.view = view;
            self.fit = fit;
            cx.notify();
        } else {
            cx.notify();
        }
        window.focus(&self.focus);
        self.title_pending = Some(self.title());
    }

    pub(crate) fn close_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditMode::Edit {
            if !self.request_exit_edit(ExitIntent::Window, window, cx) {
                return;
            }
        }
        window.remove_window();
        cx.quit();
    }

    fn save_editor(&mut self, save_as: bool, cx: &mut Context<Self>) -> bool {
        let Some(editor) = self.editor.as_ref() else {
            return false;
        };
        if !editor.doc.is_dirty() && !save_as {
            self.toast = Some("没有需要保存的修改".to_owned());
            cx.notify();
            return true;
        }

        let current = self.path.clone();
        let needs_save_as = save_as || !export::can_save_path(&current);
        let target = if needs_save_as {
            let Some(path) = pick_save_path(&current) else {
                return false;
            };
            path
        } else {
            current.clone()
        };

        if target.exists() {
            if let Err(error) = fileops::backup_file(&target) {
                self.toast = Some(format!("备份原文件失败：{error}"));
                cx.notify();
                return false;
            }
        }

        let result = {
            let editor = self.editor.as_ref().expect("editor checked above");
            export::save(editor.doc.working(), &target)
        };
        match result {
            Ok(()) => {
                let path_changed = target != current;
                if let Some(editor) = self.editor.as_mut() {
                    editor.doc.mark_saved();
                    editor.saved = true;
                }
                if path_changed {
                    self.path = target.clone();
                    if self.index < self.list.len() {
                        self.list[self.index] = target.clone();
                    } else if let Some(slot) = self
                        .list
                        .iter()
                        .position(|candidate| candidate == &target)
                    {
                        self.index = slot;
                    }
                    if let Ok(info) = decode::probe(&target) {
                        self.info = Some(info);
                        self.image = info.as_f32();
                    }
                    self.title_pending = Some(self.title());
                }
                self.toast = Some("已保存".to_owned());
                cx.notify();
                true
            }
            Err(error) => {
                self.toast = Some(error.to_string());
                cx.notify();
                false
            }
        }
    }

    pub(crate) fn on_edit_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_exit_prompt.is_some() {
            return;
        }
        let point = (f32::from(event.position.x), f32::from(event.position.y));
        let Some(geom) = self.edit_geom() else {
            return;
        };
        if point.1 < BAR_H
            || point.0 < geom.canvas_x
            || point.0 > geom.canvas_x + geom.canvas_w
            || point.1 < geom.canvas_y
            || point.1 > geom.canvas_y + geom.canvas_h
        {
            return;
        }
        let Some(image_point) = geom.screen_to_image(point) else {
            return;
        };
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.tool == EditTool::Annotate || editor.tool == EditTool::Mosaic {
            if editor.tool == EditTool::Annotate {
                editor.annotate_drag = Some(image_point);
                editor.annotate_rect = Some(CropRectF {
                    x: image_point.0,
                    y: image_point.1,
                    width: 0.0,
                    height: 0.0,
                });
            } else {
                editor.mosaic_drag = Some(image_point);
                editor.mosaic_rect = Some(CropRectF {
                    x: image_point.0,
                    y: image_point.1,
                    width: 0.0,
                    height: 0.0,
                });
            }
            self.toast = None;
            cx.notify();
            return;
        }
        if editor.tool != EditTool::Crop {
            self.drag_last = Some(point);
            self.toast = None;
            cx.notify();
            return;
        }

        let mut kind = DragKind::New;
        let mut base = None;
        if let Some(crop) = editor.crop {
            if let Some(handle) = crop_handle_at(crop, point, geom) {
                kind = handle;
                base = Some(crop);
            } else if crop.contains(image_point) {
                kind = DragKind::Move;
                base = Some(crop);
            }
        }
        editor.crop_drag = Some(CropDrag {
            kind,
            anchor: image_point,
            base,
        });
        self.toast = None;
        cx.notify();
    }

    pub(crate) fn on_edit_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = (f32::from(event.position.x), f32::from(event.position.y));
        let edge = chrome::edge_at(now.0, now.1, self.viewport.0, self.viewport.1);
        let mut changed = false;
        if self.edge_hint != edge {
            self.edge_hint = edge;
            changed = true;
        }

        let Some(geom) = self.edit_geom() else {
            if changed {
                cx.notify();
            }
            return;
        };

        if let Some(editor) = self.editor.as_mut() {
            if let Some(start) = editor.annotate_drag {
                let current = geom.screen_to_image_clamped(now);
                let bounds = (
                    editor.doc.width() as f32,
                    editor.doc.height() as f32,
                );
                editor.annotate_rect = Some(CropRectF::from_points(start, current, bounds));
                changed = true;
            } else if let Some(start) = editor.mosaic_drag {
                let current = geom.screen_to_image_clamped(now);
                let bounds = (
                    editor.doc.width() as f32,
                    editor.doc.height() as f32,
                );
                editor.mosaic_rect = Some(CropRectF::from_points(start, current, bounds));
                changed = true;
            } else if let Some(drag) = editor.crop_drag {
                let current = geom.screen_to_image_clamped(now);
                let bounds = (
                    editor.doc.width() as f32,
                    editor.doc.height() as f32,
                );
                let next = match drag.kind {
                    DragKind::New => {
                        if let Some(ratio) = editor.crop_aspect.ratio(bounds) {
                            aspect_rect_from_anchor(drag.anchor, current, ratio, bounds)
                        } else {
                            CropRectF::from_points(drag.anchor, current, bounds)
                        }
                    }
                    DragKind::Move => {
                        let base = drag.base.unwrap_or(CropRectF {
                            x: 0.0,
                            y: 0.0,
                            width: 0.0,
                            height: 0.0,
                        });
                        let dx = current.0 - drag.anchor.0;
                        let dy = current.1 - drag.anchor.1;
                        CropRectF {
                            x: (base.x + dx).clamp(0.0, (bounds.0 - base.width).max(0.0)),
                            y: (base.y + dy).clamp(0.0, (bounds.1 - base.height).max(0.0)),
                            width: base.width,
                            height: base.height,
                        }
                    }
                    handle => {
                        let base = drag.base.unwrap_or(CropRectF {
                            x: 0.0,
                            y: 0.0,
                            width: bounds.0,
                            height: bounds.1,
                        });
                        if let Some(ratio) = editor.crop_aspect.ratio(bounds) {
                            // 角柄拖动时，固定对角，比例从对角向拖动点展开。
                            let anchor = match handle {
                                DragKind::Nw => (base.right(), base.bottom()),
                                DragKind::Ne => (base.x, base.bottom()),
                                DragKind::Sw => (base.right(), base.y),
                                DragKind::Se => (base.x, base.y),
                                _ => (base.x, base.y),
                            };
                            aspect_rect_from_anchor(anchor, current, ratio, bounds)
                        } else {
                            let (mut left, mut top, mut right, mut bottom) =
                                (base.x, base.y, base.right(), base.bottom());
                            match handle {
                                DragKind::Nw => {
                                    left = current.0;
                                    top = current.1;
                                }
                                DragKind::Ne => {
                                    right = current.0;
                                    top = current.1;
                                }
                                DragKind::Sw => {
                                    left = current.0;
                                    bottom = current.1;
                                }
                                DragKind::Se => {
                                    right = current.0;
                                    bottom = current.1;
                                }
                                _ => {}
                            }
                            CropRectF::from_edges(left, top, right, bottom, bounds)
                        }
                    }
                };
                editor.crop = Some(next);
                editor.crop_drag = Some(drag);
                changed = true;
            } else if let Some(last) = self.drag_last {
                let canvas = (geom.canvas_w, geom.canvas_h);
                let image = editor.dimensions();
                editor.view = view::pan(
                    image,
                    canvas,
                    editor.view,
                    (now.0 - last.0, now.1 - last.1),
                );
                editor.fit = false;
                self.drag_last = Some(now);
                changed = true;
            }
        }

        if changed {
            cx.notify();
        }
    }

    pub(crate) fn on_edit_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_last = None;
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.annotate_drag.take().is_some() {
            if editor
                .annotate_rect
                .map(CropRectF::is_tiny)
                .unwrap_or(true)
            {
                editor.annotate_rect = None;
            }
        }
        if editor.mosaic_drag.take().is_some() {
            if editor
                .mosaic_rect
                .map(CropRectF::is_tiny)
                .unwrap_or(true)
            {
                editor.mosaic_rect = None;
            }
        }
        editor.crop_drag = None;
        if editor.crop.map(CropRectF::is_tiny).unwrap_or(false) {
            editor.crop = None;
        }
        cx.notify();
    }

    pub(crate) fn on_edit_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_exit_prompt.is_some() {
            return;
        }
        let Some(geom) = self.edit_geom() else {
            return;
        };
        let cursor = (f32::from(event.position.x), f32::from(event.position.y));
        if cursor.0 < geom.canvas_x
            || cursor.0 > geom.canvas_x + geom.canvas_w
            || cursor.1 < geom.canvas_y
            || cursor.1 > geom.canvas_y + geom.canvas_h
        {
            return;
        }
        let delta = match event.delta {
            ScrollDelta::Lines(pixels) => pixels.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 40.0,
        };
        if delta.abs() < f32::EPSILON {
            return;
        }
        let local = (cursor.0 - geom.canvas_x, cursor.1 - geom.canvas_y);
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let target = editor.view.scale * 1.2f32.powf(delta / 3.0);
        editor.view = view::zoom_at(
            editor.dimensions(),
            (geom.canvas_w, geom.canvas_h),
            editor.view,
            local,
            target,
        );
        editor.fit = false;
        cx.notify();
    }

    pub(crate) fn on_edit_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_exit_prompt.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_exit_prompt(cx),
                "enter" => self.confirm_exit_save(window, cx),
                _ => {}
            }
            return;
        }
        if self
            .editor
            .as_ref()
            .and_then(|editor| editor.straighten_input.as_ref())
            .is_some()
        {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_straighten_input(window, cx),
                "enter" => self.commit_straighten_input(Some(window), cx),
                _ => {}
            }
            return;
        }
        if self
            .editor
            .as_ref()
            .and_then(|editor| editor.resize_input.as_ref())
            .is_some()
        {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_resize_input(window, cx),
                "enter" => self.commit_resize_input(Some(window), cx),
                _ => {}
            }
            return;
        }
        let control = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;
        match event.keystroke.key.as_str() {
            "escape" => {
                let has_crop = self
                    .editor
                    .as_mut()
                    .map(|editor| {
                        let had = editor.crop.is_some();
                        editor.crop = None;
                        editor.crop_drag = None;
                        had
                    })
                    .unwrap_or(false);
                if has_crop {
                    cx.notify();
                } else {
                    self.request_exit_edit(ExitIntent::Edit, window, cx);
                }
            }
            "enter" => self.apply_crop(cx),
            "z" if control => {
                if shift {
                    self.redo_edit(cx);
                } else {
                    self.undo_edit(cx);
                }
            }
            "y" if control => self.redo_edit(cx),
            "s" if control => {
                self.save_editor(shift, cx);
            }
            "0" => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.fit = true;
                    cx.notify();
                }
            }
            "=" | "+" => {
                self.zoom_edit(1.25, cx);
            }
            "-" | "_" => {
                self.zoom_edit(1.0 / 1.25, cx);
            }
            "1" => {
                self.set_edit_zoom(1.0, cx);
            }
            _ => {}
        }
    }

    fn zoom_edit(&mut self, factor: f32, cx: &mut Context<Self>) {
        let Some(geom) = self.edit_geom() else {
            return;
        };
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let center = (geom.canvas_w / 2.0, geom.canvas_h / 2.0);
        let target = editor.view.scale * factor;
        editor.view = view::zoom_at(
            editor.dimensions(),
            (geom.canvas_w, geom.canvas_h),
            editor.view,
            center,
            target,
        );
        editor.fit = false;
        cx.notify();
    }

    fn set_edit_zoom(&mut self, scale: f32, cx: &mut Context<Self>) {
        let Some(geom) = self.edit_geom() else {
            return;
        };
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let center = (geom.canvas_w / 2.0, geom.canvas_h / 2.0);
        editor.view = view::zoom_at(
            editor.dimensions(),
            (geom.canvas_w, geom.canvas_h),
            editor.view,
            center,
            scale,
        );
        editor.fit = false;
        cx.notify();
    }

    fn fit_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.fit = true;
            cx.notify();
        }
    }

    pub(crate) fn render_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        palette: Palette,
    ) -> AnyElement {
        let editing_text = self
            .editor
            .as_ref()
            .map(|editor| editor.resize_input.is_some() || editor.straighten_input.is_some())
            .unwrap_or(false);
        if !editing_text {
            window.focus(&self.focus);
        }
        self.sync_edit_view();

        let editor_ready = self.editor.is_some();
        let canvas_layer = self.render_edit_canvas(palette, cx);
        let crop_layer = self.render_crop_overlay(palette);
        let annotate_layer = self.render_annotate_overlay();
        let mosaic_layer = self.render_mosaic_overlay();

        let root = div()
            .id("edit-root")
            .relative()
            .size_full()
            .bg(rgb(palette.bg))
            .track_focus(&self.focus)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && this.edge_hint.is_some() {
                    this.edge_hint = None;
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_click(cx.listener(Self::on_click))
            .child(canvas_layer)
            .children(crop_layer)
            .children(annotate_layer)
            .children(mosaic_layer)
            .children(self.render_edit_loading(palette))
            .child(self.render_edit_rail(palette, cx))
            .child(self.render_edit_global_bar(palette, window, cx))
            .child(self.render_edit_status_bar(palette, cx))
            .child(self.render_edit_tools_card(palette, cx))
            .children(self.render_edit_toast(palette))
            .child(
                self.resize_zone("edit-rz-top", CursorStyle::ResizeUpDown)
                    .top(px(0.))
                    .left(px(chrome::EDGE))
                    .right(px(chrome::EDGE))
                    .h(px(chrome::EDGE)),
            )
            .child(
                self.resize_zone("edit-rz-bottom", CursorStyle::ResizeUpDown)
                    .bottom(px(0.))
                    .left(px(chrome::EDGE))
                    .right(px(chrome::EDGE))
                    .h(px(chrome::EDGE)),
            )
            .child(
                self.resize_zone("edit-rz-left", CursorStyle::ResizeLeftRight)
                    .left(px(0.))
                    .top(px(chrome::EDGE))
                    .bottom(px(chrome::EDGE))
                    .w(px(chrome::EDGE)),
            )
            .child(
                self.resize_zone("edit-rz-right", CursorStyle::ResizeLeftRight)
                    .right(px(0.))
                    .top(px(chrome::EDGE))
                    .bottom(px(chrome::EDGE))
                    .w(px(chrome::EDGE)),
            )
            .child(
                self.resize_zone("edit-rz-top-left", CursorStyle::ResizeUpLeftDownRight)
                    .top(px(0.))
                    .left(px(0.))
                    .size(px(chrome::CORNER)),
            )
            .child(
                self.resize_zone("edit-rz-top-right", CursorStyle::ResizeUpRightDownLeft)
                    .top(px(0.))
                    .right(px(0.))
                    .size(px(chrome::CORNER)),
            )
            .child(
                self.resize_zone("edit-rz-bottom-left", CursorStyle::ResizeUpRightDownLeft)
                    .bottom(px(0.))
                    .left(px(0.))
                    .size(px(chrome::CORNER)),
            )
            .child(
                self.resize_zone("edit-rz-bottom-right", CursorStyle::ResizeUpLeftDownRight)
                    .bottom(px(0.))
                    .right(px(0.))
                    .size(px(chrome::CORNER))
                    .child(
                        div()
                            .absolute()
                            .right(px(3.))
                            .bottom(px(3.))
                            .w(px(1.))
                            .h(px(10.))
                            .bg(rgb(palette.faint))
                            .opacity(0.35),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(3.))
                            .bottom(px(3.))
                            .w(px(10.))
                            .h(px(1.))
                            .bg(rgb(palette.faint))
                            .opacity(0.35),
                    ),
            )
            .children(self.render_edit_exit_prompt(palette, cx));

        if !editor_ready {
            return root.into_any_element();
        }
        root.into_any_element()
    }

    fn render_edit_canvas(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let (canvas_w, canvas_h) = self.edit_canvas_size();
        let Some(editor) = self.editor.as_ref() else {
            return div()
                .absolute()
                .left(px(0.))
                .top(px(BAR_H))
                .w(px(canvas_w))
                .h(px(canvas_h))
                .bg(rgb(palette.bg))
                .into_any_element();
        };

        let image = editor.dimensions();
        let view = editor.view;
        // `window.paint_image` 使用窗口坐标；画布层从窗口左边 (0, BAR_H) 开始，
        // 所以图片原点直接用 view.offset。
        let bounds = gpui::Bounds {
            origin: point(px(view.offset.0), px(BAR_H + view.offset.1)),
            size: size(px(image.0 * view.scale), px(image.1 * view.scale)),
        };
        let paint: Option<(Arc<RenderImage>, gpui::Bounds<Pixels>)> =
            editor.texture.clone().map(|texture| (texture, bounds));

        let mut layer = div()
            .absolute()
            .left(px(0.))
            .top(px(BAR_H))
            .w(px(canvas_w))
            .h(px(canvas_h))
            .overflow_hidden()
            .cursor(if matches!(
                editor.tool,
                EditTool::Crop | EditTool::Annotate | EditTool::Mosaic
            ) {
                CursorStyle::Crosshair
            } else {
                CursorStyle::OpenHand
            })
            .child(
                canvas(
                    move |_bounds, _window, _cx| paint,
                    move |_bounds, state: Option<(Arc<RenderImage>, gpui::Bounds<Pixels>)>, window, _cx| {
                        if let Some((image, bounds)) = state {
                            let _ = window.paint_image(bounds, gpui::Corners::default(), image, 0, false);
                        }
                    },
                )
                .size_full(),
            );

        if editor.texture.is_none() {
            layer = layer.child(
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(rgb(palette.muted))
                    .child("正在生成预览…"),
            );
        }
        let _ = cx;
        layer.into_any_element()
    }

    fn render_edit_loading(&self, palette: Palette) -> Option<AnyElement> {
        if self.editor.is_some() {
            return None;
        }
        let message = if let Some(error) = &self.edit_error {
            error.clone()
        } else {
            "正在载入原图…".to_owned()
        };
        let color = if self.edit_error.is_some() {
            palette.error_text
        } else {
            palette.muted
        };
        Some(
            div()
                .absolute()
                .left(px(0.))
                .top(px(BAR_H))
                .right(px(if self.viewport.0 >= INSPECTOR_MIN_WINDOW {
                    RAIL_W + INSPECTOR_W + CARD_MARGIN * 2.0
                } else {
                    0.0
                }))
                .bottom(px(STATUS_H))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(rgb(color))
                .child(message)
                .into_any_element(),
        )
    }

    /// 最右侧一级工具竖轨：单列图标，和 WPS 编辑态一致。
    fn render_edit_rail(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.viewport.0 < INSPECTOR_MIN_WINDOW {
            return div().into_any_element();
        }
        let active = self
            .editor
            .as_ref()
            .map(|editor| editor.tool)
            .unwrap_or(EditTool::Crop);
        let ready_editor = self.editor.is_some();

        let mut rail = div()
            .absolute()
            .right(px(0.))
            .top(px(BAR_H))
            .bottom(px(STATUS_H))
            .w(px(RAIL_W))
            .bg(rgb(palette.bg))
            .flex()
            .flex_col()
            .items_center()
            .pt(px(10.))
            .gap(px(2.));
        for tool in TOOLS {
            let index = TOOLS
                .iter()
                .position(|candidate| *candidate == tool)
                .unwrap_or(0);
            let is_active = tool == active.group();
            let ready = tool.ready() && ready_editor;
            let icon_color = if is_active {
                0xFFFFFF
            } else if ready {
                palette.text
            } else {
                palette.faint
            };
            let mut item = div()
                .id(("edit-rail", index))
                .w(px(32.))
                .h(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor(if ready {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::Arrow
                })
                .child(
                    svg()
                        .path(icons::icon_path(tool.icon()))
                        .size(px(21.))
                        .text_color(rgb(icon_color)),
                );
            if is_active {
                item = item.bg(rgb(0x4A5058));
            } else if ready {
                item = item.hover(|style| style.bg(tint(palette.text, 0.08)));
            } else {
                item = item.opacity(0.38);
            }
            if ready {
                item = item.on_click(cx.listener(move |this, _, _, cx| {
                    this.select_tool(tool, cx);
                }));
            }
            rail = rail.child(item);
        }
        rail.into_any_element()
    }

    /// 二级参数浮动卡：浮在画布上、紧贴一级竖轨左侧。
    fn render_edit_tools_card(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.viewport.0 < INSPECTOR_MIN_WINDOW {
            return div().into_any_element();
        }
        let tool = self
            .editor
            .as_ref()
            .map(|editor| editor.tool)
            .unwrap_or(EditTool::Crop);
        let max_h = (self.viewport.1 - BAR_H - CARD_MARGIN - FLOATING_BOTTOM).max(220.0);

        div()
            .absolute()
            .right(px(RAIL_W + CARD_MARGIN))
            .top(px(BAR_H + CARD_MARGIN))
            .w(px(INSPECTOR_W))
            .h(px(max_h))
            .flex()
            .flex_col()
            .bg(rgb(palette.panel))
            .rounded(px(12.))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .overflow_hidden()
            .child(
                div()
                    .px(px(16.))
                    .pt(px(10.))
                    .pb(px(2.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.text))
                            .child(tool.category_label()),
                    ),
            )
            .child(self.render_edit_inspector_body(palette, cx))
            .into_any_element()
    }

    fn render_edit_inspector_body(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let tool = self
            .editor
            .as_ref()
            .map(|editor| editor.tool)
            .unwrap_or(EditTool::Crop);
        if tool == EditTool::Rotate {
            return self.render_rotate_inspector_content(palette, cx);
        }
        if tool == EditTool::Annotate {
            return self.render_annotate_inspector(palette, cx);
        }
        if tool == EditTool::Mosaic {
            return self.render_mosaic_inspector(palette, cx);
        }
        let crop = self.editor.as_ref().and_then(|editor| editor.crop);
        let dimensions = self
            .editor
            .as_ref()
            .map(EditSession::dimensions)
            .unwrap_or((0.0, 0.0));

        let mut body = div().flex().flex_col().gap(px(10.)).p(px(12.));
        let active_aspect = self
            .editor
            .as_ref()
            .map(|editor| editor.crop_aspect)
            .unwrap_or(CropAspect::Free);
        let active_shape = self
            .editor
            .as_ref()
            .map(|editor| editor.crop_shape)
            .unwrap_or(CropShape::Rectangle);
        body = body.child(
            div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(palette.muted))
                .child("比例"),
        );
        for row in CropAspect::ALL.chunks(3) {
            let mut line = div().flex().gap(px(6.));
            for &aspect in row {
                let active = aspect == active_aspect;
                let mut chip = div()
                    .id(aspect.id())
                    .flex_1()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if active {
                        Hsla::from(rgb(palette.accent))
                    } else {
                        Hsla::from(rgb(palette.panel_border))
                    })
                    .bg(if active {
                        tint(palette.accent, 0.14)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(11.))
                    .text_color(rgb(if active {
                        palette.accent
                    } else {
                        palette.muted
                    }))
                    .cursor(CursorStyle::PointingHand)
                    .child(aspect.label());
                if !active {
                    chip = chip.hover(|style| style.bg(tint(palette.panel_border, 0.5)));
                }
                line = line.child(chip.on_click(
                    cx.listener(move |this, _, _, cx| this.set_crop_aspect(aspect, cx)),
                ));
            }
            body = body.child(line);
        }
        body = body.child(
            div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(palette.muted))
                .child("形状"),
        );
        let mut shape_row = div().flex().gap(px(6.));
        for &shape in &CROP_SHAPES {
            let active = shape == active_shape;
            let mut chip = div()
                .id(crop_shape_id(shape))
                .flex_1()
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_1()
                .border_color(if active {
                    Hsla::from(rgb(palette.accent))
                } else {
                    Hsla::from(rgb(palette.panel_border))
                })
                .bg(if active {
                    tint(palette.accent, 0.14)
                } else {
                    Hsla::from(rgb(palette.panel))
                })
                .text_size(px(11.))
                .text_color(rgb(if active {
                    palette.accent
                } else {
                    palette.muted
                }))
                .cursor(CursorStyle::PointingHand)
                .child(crop_shape_label(shape));
            if !active {
                chip = chip.hover(|style| style.bg(tint(palette.panel_border, 0.5)));
            }
            shape_row = shape_row.child(
                chip.on_click(cx.listener(move |this, _, _, cx| this.set_crop_shape(shape, cx))),
            );
        }
        body = body.child(shape_row);
        body = body.child(
            div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(palette.muted))
                .child("裁剪区域"),
        );
        if let Some(crop) = crop {
            body = body
                .child(info_row("宽", &format!("{} px", crop.width.round() as u32), palette))
                .child(info_row("高", &format!("{} px", crop.height.round() as u32), palette))
                .child(info_row(
                    "位置",
                    &format!("x {} · y {}", crop.x.round() as u32, crop.y.round() as u32),
                    palette,
                ));
        }

        let can_apply = crop
            .map(|rect| {
                active_shape != CropShape::Rectangle
                    || !rect.is_full((dimensions.0 as f32, dimensions.1 as f32))
            })
            .unwrap_or(false);
        let mut actions = div().flex().gap(px(8.)).mt(px(4.));
        let reset = div()
            .id("edit-crop-reset")
            .flex_1()
            .h(px(34.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .text_size(px(11.))
            .text_color(rgb(palette.muted))
            .cursor(if can_apply {
                CursorStyle::PointingHand
            } else {
                CursorStyle::Arrow
            })
            .opacity(if can_apply { 1.0 } else { 0.35 })
            .child("重置")
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(editor) = this.editor.as_mut() {
                    let bounds = editor.dimensions();
                    editor.crop = Some(CropRectF {
                        x: 0.0,
                        y: 0.0,
                        width: bounds.0.max(1.0),
                        height: bounds.1.max(1.0),
                    });
                    editor.crop_shape = CropShape::Rectangle;
                    editor.crop_drag = None;
                }
                cx.notify();
            }));
        let apply_bg = if can_apply {
            Hsla::from(rgb(palette.accent))
        } else {
            tint(palette.panel_border, 0.55)
        };
        let apply_text = if can_apply {
            gpui::white()
        } else {
            Hsla::from(rgb(palette.faint))
        };
        let apply = div()
            .id("edit-crop-apply")
            .flex_1()
            .h(px(34.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .bg(apply_bg)
            .text_size(px(11.))
            .text_color(apply_text)
            .cursor(if can_apply {
                CursorStyle::PointingHand
            } else {
                CursorStyle::Arrow
            })
            .child("应用裁剪")
            .on_click(cx.listener(|this, _, _, cx| this.apply_crop(cx)));
        actions = actions.child(reset).child(apply);
        if tool.ready() {
            body = body
                .child(actions)
                .child(self.render_rotate_inspector_content(palette, cx));
        }

        body.id("edit-inspector-scroll")
            .flex_1()
            .overflow_y_scroll()
            .into_any_element()
    }

    fn render_mosaic_inspector(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let active_block = editor.mosaic_block;
        let can_apply = editor
            .mosaic_rect
            .map(|rect| !rect.is_tiny())
            .unwrap_or(false);

        let mut body = div().flex().flex_col().gap(px(10.)).p(px(12.));
        body = body.child(
            div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(palette.muted))
                .child("颗粒"),
        );
        let mut blocks = div().flex().gap(px(6.));
        for block in MOSAIC_BLOCKS {
            let active = block == active_block;
            blocks = blocks.child(
                div()
                    .id(("mosaic-block", block as usize))
                    .flex_1()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if active {
                        Hsla::from(rgb(palette.accent))
                    } else {
                        Hsla::from(rgb(palette.panel_border))
                    })
                    .bg(if active {
                        tint(palette.accent, 0.14)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(11.))
                    .text_color(rgb(if active { palette.accent } else { palette.muted }))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.bg(tint(palette.panel_border, 0.5)))
                    .child(format!("{block}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_mosaic_block(block, cx);
                    })),
            );
        }
        body = body.child(blocks);
        body = body.child(
            div()
                .id("mosaic-apply")
                .h(px(34.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .bg(if can_apply {
                    Hsla::from(rgb(palette.accent))
                } else {
                    Hsla::from(rgb(palette.panel_border))
                })
                .text_size(px(12.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(if can_apply { palette.panel } else { palette.muted }))
                .cursor(if can_apply {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::Arrow
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if can_apply {
                        this.apply_mosaic(cx);
                    }
                }))
                .child("应用马赛克"),
        );
        body.into_any_element()
    }

    fn render_annotate_inspector(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let active_shape = editor.annotate_shape;
        let active_color = editor.annotate_color;
        let active_width = editor.annotate_thickness;
        let can_apply = editor
            .annotate_rect
            .map(|rect| !rect.is_tiny())
            .unwrap_or(false);
        let section_label = |text: &'static str, palette: Palette| {
            div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(palette.muted))
                .child(text)
        };

        let mut body = div().flex().flex_col().gap(px(10.)).p(px(12.));
        body = body.child(section_label("形状", palette));
        let mut shapes = div().flex().gap(px(6.));
        for shape in ANNOTATION_SHAPES {
            let active = shape == active_shape;
            shapes = shapes.child(
                div()
                    .id(annotation_shape_id(shape))
                    .flex_1()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if active {
                        Hsla::from(rgb(palette.accent))
                    } else {
                        Hsla::from(rgb(palette.panel_border))
                    })
                    .bg(if active {
                        tint(palette.accent, 0.14)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(11.))
                    .text_color(rgb(if active { palette.accent } else { palette.muted }))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.bg(tint(palette.panel_border, 0.5)))
                    .child(annotation_shape_label(shape))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_annotate_shape(shape, cx);
                    })),
            );
        }
        body = body.child(shapes);

        body = body.child(section_label("颜色", palette));
        let mut colors = div().flex().gap(px(7.));
        for &(label, color) in &ANNOTATION_COLORS {
            let active = color == active_color;
            colors = colors.child(
                div()
                    .id(label)
                    .w(px(30.))
                    .h(px(24.))
                    .rounded(px(5.))
                    .bg(annotation_color(color))
                    .border_1()
                    .border_color(if active {
                        Hsla::from(rgb(palette.accent))
                    } else {
                        Hsla::from(rgb(palette.panel_border))
                    })
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.border_color(rgb(palette.accent)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_annotate_color(color, cx);
                    })),
            );
        }
        body = body.child(colors);

        body = body.child(section_label("粗细", palette));
        let mut widths = div().flex().gap(px(6.));
        for width in ANNOTATION_WIDTHS {
            let active = width == active_width;
            widths = widths.child(
                div()
                    .id(if width == 4 {
                        "annotate-width-4"
                    } else if width == 8 {
                        "annotate-width-8"
                    } else if width == 16 {
                        "annotate-width-16"
                    } else {
                        "annotate-width-32"
                    })
                    .flex_1()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if active {
                        Hsla::from(rgb(palette.accent))
                    } else {
                        Hsla::from(rgb(palette.panel_border))
                    })
                    .bg(if active {
                        tint(palette.accent, 0.14)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(10.))
                    .text_color(rgb(if active { palette.accent } else { palette.muted }))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.bg(tint(palette.panel_border, 0.5)))
                    .child(width.to_string())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_annotate_thickness(width, cx);
                    })),
            );
        }
        body = body.child(widths);

        body = body.child(
            div()
                .id("annotate-apply")
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .bg(if can_apply {
                    Hsla::from(rgb(palette.accent))
                } else {
                    tint(palette.panel_border, 0.55)
                })
                .text_size(px(11.))
                .text_color(if can_apply {
                    gpui::white()
                } else {
                    Hsla::from(rgb(palette.faint))
                })
                .cursor(if can_apply {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::Arrow
                })
                .child("应用标注")
                .on_click(cx.listener(|this, _, _, cx| this.apply_annotation(cx))),
        );

        body.into_any_element()
    }

    fn render_rotate_inspector_content(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let active_field = editor.resize_input.as_ref().map(|state| state.field);
        let can_resize = editor.resize_is_changed();
        let rotate_open = self.rotate_section_open;
        let resize_open = self.resize_section_open;

        let rotate_buttons = div()
            .flex()
            .gap(px(6.))
            .child(edit_icon_action(
                "edit-rotate-left",
                "rotate-left",
                palette,
                cx.listener(|this, _, _, cx| this.rotate_edit(false, cx)),
            ))
            .child(edit_icon_action(
                "edit-rotate-right",
                "rotate",
                palette,
                cx.listener(|this, _, _, cx| this.rotate_edit(true, cx)),
            ))
            .child(edit_icon_action(
                "edit-flip-h",
                "flip-h",
                palette,
                cx.listener(|this, _, _, cx| this.flip_edit(true, cx)),
            ))
            .child(edit_icon_action(
                "edit-flip-v",
                "flip-v",
                palette,
                cx.listener(|this, _, _, cx| this.flip_edit(false, cx)),
            ));

        let mut body = div().flex().flex_col().gap(px(8.));
        body = body.child(
            div()
                .id("edit-rotate-section")
                .h(px(30.))
                .flex()
                .items_center()
                .justify_between()
                .cursor(CursorStyle::PointingHand)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.rotate_section_open = !this.rotate_section_open;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(palette.muted))
                        .child("旋转与翻转"),
                )
                .child(
                    div()
                        .text_size(px(9.))
                        .text_color(rgb(palette.faint))
                        .child(if rotate_open { "▴" } else { "▾" }),
                ),
        );
        if rotate_open {
            body = body
                .child(rotate_buttons)
                .child(self.render_straighten_row(palette, cx));
        }
        body = body.child(
            div()
                .id("edit-resize-section")
                .h(px(30.))
                .flex()
                .items_center()
                .justify_between()
                .cursor(CursorStyle::PointingHand)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.resize_section_open = !this.resize_section_open;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(palette.muted))
                        .child("输出尺寸"),
                )
                .child(
                    div()
                        .text_size(px(9.))
                        .text_color(rgb(palette.faint))
                        .child(if resize_open { "▴" } else { "▾" }),
                ),
        );
        if resize_open {
            body = body
                .child(self.render_resize_units(palette, cx))
                .child(dimension_row(
                    "宽",
                    editor.resize_width,
                    active_field == Some(ResizeField::Width),
                    editor.resize_input.as_ref().map(|state| state.input.clone()),
                    editor.resize_unit,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.begin_resize_input(ResizeField::Width, window, cx);
                    }),
                ))
                .child(dimension_row(
                    "高",
                    editor.resize_height,
                    active_field == Some(ResizeField::Height),
                    editor.resize_input.as_ref().map(|state| state.input.clone()),
                    editor.resize_unit,
                    palette,
                    cx.listener(|this, _, window, cx| {
                        this.begin_resize_input(ResizeField::Height, window, cx);
                    }),
                ))
                .child(self.render_resize_presets(palette, cx));
        }

        if resize_open {
            let lock = editor.resize_lock;
            let mut lock_row = div()
                .id("edit-resize-lock")
                .h(px(24.))
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor(CursorStyle::PointingHand)
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(editor) = this.editor.as_mut() {
                        editor.resize_lock = !editor.resize_lock;
                        if editor.resize_lock {
                            let width = editor.resize_width;
                            editor.set_resize_value(ResizeField::Width, width);
                        }
                    }
                    cx.notify();
                }));
            lock_row = lock_row.child(
                div()
                    .w(px(14.))
                    .h(px(14.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(if lock {
                        Hsla::from(rgb(palette.accent))
                    } else {
                        Hsla::from(rgb(palette.panel_border))
                    })
                    .bg(if lock {
                        tint(palette.accent, 0.14)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(9.))
                    .text_color(rgb(palette.accent))
                    .child(if lock { "✓" } else { "" }),
            );
            lock_row = lock_row.child(
                div()
                    .text_size(px(10.))
                    .text_color(rgb(if lock { palette.text } else { palette.muted }))
                    .child("锁定比例"),
            );
            body = body.child(lock_row);

            let apply_bg = if can_resize {
                Hsla::from(rgb(palette.accent))
            } else {
                tint(palette.panel_border, 0.55)
            };
            let apply_text = if can_resize {
                gpui::white()
            } else {
                Hsla::from(rgb(palette.faint))
            };
            let apply = div()
                .id("edit-resize-apply")
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .bg(apply_bg)
                .text_size(px(11.))
                .text_color(apply_text)
                .cursor(if can_resize {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::Arrow
                })
                .child("应用尺寸")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.apply_resize(window, cx);
                }));
            body = body.child(apply);
        }

        body.into_any_element()
    }

    fn render_straighten_row(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let angle = editor.straighten_angle;
        let active = editor.straighten_input.is_some();
        let input = editor.straighten_input.clone();
        let can_apply = active || angle.abs() >= 0.05;

        let field: AnyElement = if let Some(input) = input.filter(|_| active) {
            div()
                .flex_1()
                .h(px(30.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(palette.accent))
                .bg(rgb(palette.bg))
                .child(input)
                .into_any_element()
        } else {
            div()
                .id("edit-straighten-value")
                .flex_1()
                .h(px(30.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(palette.panel_border))
                .bg(rgb(palette.bg))
                .text_size(px(11.))
                .text_color(rgb(palette.text))
                .cursor(CursorStyle::PointingHand)
                .hover(|style| style.border_color(rgb(palette.accent)))
                .child(format!("{angle:+.1}°"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.begin_straighten_input(window, cx);
                }))
                .into_any_element()
        };

        let minus = div()
            .id("edit-straighten-minus")
            .w(px(24.))
            .h(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .text_size(px(12.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.border_color(rgb(palette.accent)))
            .child("−")
            .on_click(cx.listener(|this, _, _, cx| this.adjust_straighten(-1.0, cx)));
        let plus = div()
            .id("edit-straighten-plus")
            .w(px(24.))
            .h(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .text_size(px(12.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.border_color(rgb(palette.accent)))
            .child("+")
            .on_click(cx.listener(|this, _, _, cx| this.adjust_straighten(1.0, cx)));

        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .w(px(28.))
                    .text_size(px(10.))
                    .text_color(rgb(palette.muted))
                    .child("拉直"),
            )
            .child(minus)
            .child(field)
            .child(plus)
            .child(
                div()
                    .id("edit-straighten-apply")
                    .w(px(48.))
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .bg(if can_apply {
                        Hsla::from(rgb(palette.accent))
                    } else {
                        tint(palette.panel_border, 0.55)
                    })
                    .text_size(px(10.))
                    .text_color(if can_apply {
                        gpui::white()
                    } else {
                        Hsla::from(rgb(palette.faint))
                    })
                    .cursor(if can_apply {
                        CursorStyle::PointingHand
                    } else {
                        CursorStyle::Arrow
                    })
                    .child("应用")
                    .on_click(cx.listener(|this, _, _, cx| this.apply_straighten(cx))),
            )
            .into_any_element()
    }

    fn render_resize_units(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let current = editor.resize_unit;
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .w(px(28.))
                    .text_size(px(10.))
                    .text_color(rgb(palette.muted))
                    .child("单位"),
            );
        for unit in ResizeUnit::ALL {
            let active = unit == current;
            row = row.child(
                div()
                    .id(unit.label())
                    .flex_1()
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if active {
                        Hsla::from(rgb(palette.accent))
                    } else {
                        Hsla::from(rgb(palette.panel_border))
                    })
                    .bg(if active {
                        tint(palette.accent, 0.14)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(10.))
                    .text_color(rgb(if active { palette.accent } else { palette.muted }))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.bg(tint(palette.panel_border, 0.5)))
                    .child(unit.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_resize_unit(unit, cx);
                    })),
            );
        }
        row.into_any_element()
    }

    fn render_resize_presets(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let mut row = div().flex().gap(px(6.)).mt(px(2.));
        for (label, width, height) in RESIZE_PRESETS {
            let active = editor.resize_width == width && editor.resize_height == height;
            let chip = div()
                .id(label)
                .flex_1()
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .border_1()
                .border_color(if active {
                    Hsla::from(rgb(palette.accent))
                } else {
                    Hsla::from(rgb(palette.panel_border))
                })
                .bg(if active {
                    tint(palette.accent, 0.14)
                } else {
                    Hsla::from(rgb(palette.panel))
                })
                .text_size(px(10.))
                .text_color(rgb(if active { palette.accent } else { palette.muted }))
                .cursor(CursorStyle::PointingHand)
                .hover(|style| style.bg(tint(palette.panel_border, 0.5)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_resize_preset(width, height, cx);
                }));
            row = row.child(chip);
        }
        row.into_any_element()
    }

    fn render_edit_global_bar(
        &self,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dirty = self
            .editor
            .as_ref()
            .map(|editor| editor.doc.is_dirty())
            .unwrap_or(false);
        let can_undo = self
            .editor
            .as_ref()
            .map(|editor| editor.doc.can_undo())
            .unwrap_or(false);
        let can_redo = self
            .editor
            .as_ref()
            .map(|editor| editor.doc.can_redo())
            .unwrap_or(false);

        let back = div()
            .id("edit-back")
            .w(px(30.))
            .h(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .child(
                svg()
                    .path(icons::icon_path("back"))
                    .size(px(18.))
                    .text_color(rgb(palette.text)),
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.request_exit_edit(ExitIntent::Edit, window, cx);
            }));

        let save = div()
            .id("edit-save")
            .h(px(30.))
            .px(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .bg(rgb(palette.accent))
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(gpui::white())
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.opacity(0.9))
            .child("保存")
            .on_click(cx.listener(|this, _, _, cx| {
                this.save_editor(false, cx);
            }));

        let undo = bar_icon(
            "edit-undo",
            "undo",
            can_undo,
            palette,
            cx.listener(|this, _, _, cx| this.undo_edit(cx)),
        );
        let redo = bar_icon(
            "edit-redo",
            "redo",
            can_redo,
            palette,
            cx.listener(|this, _, _, cx| this.redo_edit(cx)),
        );
        let save_as = div()
            .id("edit-save-as")
            .h(px(30.))
            .px(px(12.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .text_size(px(12.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| {
                style
                    .bg(tint(palette.panel_border, 0.35))
                    .border_color(rgb(palette.muted))
            })
            .child("另存为")
            .on_click(cx.listener(|this, _, _, cx| {
                this.save_editor(true, cx);
            }));

        let minimize = window_button(
            "edit-min",
            "window-min",
            false,
            palette,
            cx.listener(|_, _, window, _| chrome::minimize(window)),
        );
        let maximize = window_button(
            "edit-max",
            if window.is_maximized() {
                "window-restore"
            } else {
                "window-max"
            },
            false,
            palette,
            cx.listener(|_, _, window, _| chrome::toggle_maximize(window)),
        );
        let close = window_button(
            "edit-close",
            "window-close",
            true,
            palette,
            cx.listener(|this, _, window, cx| this.close_requested(window, cx)),
        );

        let left = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(back)
            .child(div().w(px(1.)).h(px(20.)).bg(rgb(palette.panel_border)))
            .child(save)
            .child(save_as)
            .child(div().w(px(1.)).h(px(20.)).bg(rgb(palette.panel_border)))
            .child(undo)
            .child(redo);

        let right = div()
            .flex()
            .items_center()
            .gap(px(0.))
            .child(minimize)
            .child(maximize)
            .child(close);

        let title_width = (self.viewport.0 - 620.0).clamp(120.0, 320.0);
        let title = div()
            .absolute()
            .left(px((self.viewport.0 - title_width) / 2.0))
            .top(px(0.))
            .w(px(title_width))
            .h(px(BAR_H))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .cursor(CursorStyle::OpenHand)
            .on_mouse_down(MouseButton::Left, cx.listener(|_, event: &MouseDownEvent, window, _| {
                if event.click_count == 2 {
                    chrome::toggle_maximize(window);
                } else {
                    chrome::begin_drag(window);
                }
            }))
            .child(
                div()
                    .max_w(px(420.))
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(palette.text))
                    .child(self.title()),
            )
            .children(dirty.then(|| {
                div()
                    .w(px(6.))
                    .h(px(6.))
                    .rounded_full()
                    .bg(rgb(palette.accent))
            }));

        div()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(BAR_H))
            .pl(px(16.))
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(palette.bg))
            .child(left)
            .child(title)
            .child(right)
            .into_any_element()
    }

    fn render_edit_status_bar(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let scale = self
            .editor
            .as_ref()
            .map(|editor| editor.view.scale)
            .unwrap_or(1.0);

        let zoom_out = div()
            .id("edit-zoom-out")
            .w(px(24.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(13.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .child("−")
            .on_click(cx.listener(|this, _, _, cx| this.zoom_edit(1.0 / 1.25, cx)));
        let zoom_in = div()
            .id("edit-zoom-in")
            .w(px(24.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(13.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .child("+")
            .on_click(cx.listener(|this, _, _, cx| this.zoom_edit(1.25, cx)));
        let zoom_label = div()
            .w(px(46.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.))
            .text_color(rgb(palette.text))
            .child(format!("{:.0}%", scale * 100.0));
        let fit = div()
            .id("edit-fit")
            .px(px(8.))
            .h(px(24.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .text_size(px(11.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| {
                style
                    .bg(tint(palette.panel_border, 0.5))
                    .text_color(rgb(palette.text))
            })
            .child("适应")
            .on_click(cx.listener(|this, _, _, cx| this.fit_edit(cx)));
        let one = div()
            .id("edit-one")
            .px(px(8.))
            .h(px(24.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .text_size(px(11.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| {
                style
                    .bg(tint(palette.panel_border, 0.5))
                    .text_color(rgb(palette.text))
            })
            .child("1:1")
            .on_click(cx.listener(|this, _, _, cx| this.set_edit_zoom(1.0, cx)));

        let right_inset = if self.viewport.0 >= INSPECTOR_MIN_WINDOW {
            RAIL_W + INSPECTOR_W + CARD_MARGIN
        } else {
            0.0
        };

        div()
            .absolute()
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(STATUS_H))
            .flex()
            .items_center()
            .bg(rgb(palette.bg))
            .text_size(px(11.))
            .child(
                div()
                    .absolute()
                    .right(px(right_inset + 12.0))
                    .bottom(px(FLOATING_BOTTOM))
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .h(px(30.))
                            .px(px(4.))
                            .rounded(px(15.))
                            .bg(rgb(palette.panel))
                            .border_1()
                            .border_color(rgb(palette.panel_border))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .h(px(26.))
                                    .child(zoom_out)
                                    .child(zoom_label)
                                    .child(zoom_in),
                            )
                            .child(fit)
                            .child(one),
                    ),
            )
            .into_any_element()
    }

    fn render_edit_exit_prompt(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let intent = self.edit_exit_prompt?;
        let closing = intent == ExitIntent::Window;
        let body = if closing {
            "关闭窗口前要保存这次修改吗？"
        } else {
            "退出编辑前要保存这次修改吗？"
        };
        let save_label = if closing { "保存并关闭" } else { "保存并退出" };

        let save = div()
            .id("exit-save")
            .h(px(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .bg(rgb(palette.accent))
            .text_size(px(11.))
            .text_color(rgb(palette.bg))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.opacity(0.9))
            .child(save_label)
            .on_click(cx.listener(|this, _, window, cx| {
                this.confirm_exit_save(window, cx);
            }));
        let discard = div()
            .id("exit-discard")
            .h(px(28.))
            .px(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .text_size(px(11.))
            .text_color(rgb(palette.error_text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.error_text, 0.10)))
            .child("不保存")
            .on_click(cx.listener(|this, _, window, cx| {
                this.confirm_exit_discard(window, cx);
            }));
        let cancel = div()
            .id("exit-cancel")
            .h(px(28.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .text_size(px(11.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .child("取消")
            .on_click(cx.listener(|this, _, _, cx| this.cancel_exit_prompt(cx)));

        let card = div()
            .w(px(300.))
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(10.))
            .bg(rgb(palette.panel))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(palette.text))
                    .child("未保存的修改"),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(17.))
                    .text_color(rgb(palette.muted))
                    .child(body),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.))
                    .child(cancel)
                    .child(discard)
                    .child(save),
            );

        Some(
            div()
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bottom(px(0.))
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(if palette.dark { 0.55 } else { 0.28 }))
                .occlude()
                .child(card)
                .into_any_element(),
        )
    }

    fn render_edit_toast(&self, palette: Palette) -> Option<AnyElement> {
        self.toast.clone().map(|message| {
            div()
                .absolute()
                .bottom(px(STATUS_H + 10.))
                .left(px(0.))
                .right(px(if self.viewport.0 >= INSPECTOR_MIN_WINDOW {
                    RAIL_W + INSPECTOR_W + CARD_MARGIN * 2.0
                } else {
                    0.0
                }))
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .bg(rgb(palette.toast_bg))
                        .border_1()
                        .border_color(rgb(palette.toast_border))
                        .text_size(px(12.))
                        .text_color(rgb(palette.toast_text))
                        .child(message),
                )
                .into_any_element()
        })
    }

    fn render_annotate_overlay(&self) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Annotate {
            return None;
        }
        let rect = editor.annotate_rect?;
        let geom = self.edit_geom()?;
        if geom.scale <= 0.0 || rect.is_tiny() {
            return None;
        }
        let (sel_x, sel_y) = geom.image_to_screen((rect.x, rect.y));
        let sel_w = rect.width * geom.scale;
        let sel_h = rect.height * geom.scale;
        if sel_w < 1.0 || sel_h < 1.0 {
            return None;
        }
        let shape = match editor.annotate_shape {
            AnnotationShape::Rectangle => CropShape::Rectangle,
            AnnotationShape::Ellipse => CropShape::Ellipse,
        };
        let color = annotation_color(editor.annotate_color);
        let thickness = (editor.annotate_thickness as f32 * geom.scale).max(1.5);
        let selection_rect = (sel_x, sel_y, sel_w, sel_h);
        Some(
            div()
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .child(
                    canvas(
                        move |_, _, _| (),
                        move |_, _, window, _| {
                            if let Some(path) =
                                shape_outline_path(shape, selection_rect, thickness)
                            {
                                window.paint_path(path, color);
                            }
                        },
                    )
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .size_full(),
                )
                .into_any_element(),
        )
    }

    fn render_mosaic_overlay(&self) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Mosaic {
            return None;
        }
        let rect = editor.mosaic_rect?;
        let geom = self.edit_geom()?;
        if geom.scale <= 0.0 || rect.is_tiny() {
            return None;
        }
        let (sel_x, sel_y) = geom.image_to_screen((rect.x, rect.y));
        let sel_w = rect.width * geom.scale;
        let sel_h = rect.height * geom.scale;
        if sel_w < 1.0 || sel_h < 1.0 {
            return None;
        }
        Some(
            div()
                .absolute()
                .left(px(sel_x))
                .top(px(sel_y))
                .w(px(sel_w))
                .h(px(sel_h))
                .border_1()
                .border_color(rgba(0x2b6cffff))
                .bg(rgba(0x2b6cff24))
                .into_any_element(),
        )
    }

    fn render_crop_overlay(&self, _palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Crop {
            return None;
        }
        let crop = editor.crop?;
        let shape = editor.crop_shape;
        let geom = self.edit_geom()?;
        if geom.scale <= 0.0 {
            return None;
        }
        let (image_x, image_y, image_w, image_h) = geom.image_rect();
        let (sel_x, sel_y) = geom.image_to_screen((crop.x, crop.y));
        let sel_w = crop.width * geom.scale;
        let sel_h = crop.height * geom.scale;
        if sel_w < 1.0 || sel_h < 1.0 {
            return None;
        }

        let dim = gpui::black().opacity(0.56);
        let mut overlay = div().absolute().left(px(0.)).top(px(0.)).size_full();
        let top_h = (sel_y - image_y).max(0.0);
        let bottom_y = sel_y + sel_h;
        let bottom_h = (image_y + image_h - bottom_y).max(0.0);
        let left_w = (sel_x - image_x).max(0.0);
        let right_x = sel_x + sel_w;
        let right_w = (image_x + image_w - right_x).max(0.0);
        if shape == CropShape::Rectangle {
            if top_h > 0.0 {
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px(image_x))
                        .top(px(image_y))
                        .w(px(image_w))
                        .h(px(top_h))
                        .bg(dim),
                );
            }
            if bottom_h > 0.0 {
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px(image_x))
                        .top(px(bottom_y))
                        .w(px(image_w))
                        .h(px(bottom_h))
                        .bg(dim),
                );
            }
            if left_w > 0.0 {
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px(image_x))
                        .top(px(sel_y))
                        .w(px(left_w))
                        .h(px(sel_h))
                        .bg(dim),
                );
            }
            if right_w > 0.0 {
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px(right_x))
                        .top(px(sel_y))
                        .w(px(right_w))
                        .h(px(sel_h))
                        .bg(dim),
                );
            }
        } else {
            let image_rect = (image_x, image_y, image_w, image_h);
            let selection_rect = (sel_x, sel_y, sel_w, sel_h);
            overlay = overlay.child(
                canvas(
                    move |_, _, _| (),
                    move |_, _, window, _| {
                        if let Some(path) =
                            shape_hole_path(shape, image_rect, selection_rect)
                        {
                            window.paint_path(path, dim);
                        }
                        if let Some(path) =
                            shape_outline_path(shape, selection_rect, 3.0)
                        {
                            window.paint_path(path, gpui::black().opacity(0.8));
                        }
                        if let Some(path) =
                            shape_outline_path(shape, selection_rect, 1.2)
                        {
                            window.paint_path(path, gpui::white().opacity(0.92));
                        }
                    },
                )
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full(),
            );
        }

        if shape == CropShape::Rectangle {
            let outline = div()
                .absolute()
                .left(px(sel_x - 1.0))
                .top(px(sel_y - 1.0))
                .w(px(sel_w + 2.0))
                .h(px(sel_h + 2.0))
                .border_1()
                .border_color(gpui::black().opacity(0.8));
            let border = div()
                .absolute()
                .left(px(sel_x))
                .top(px(sel_y))
                .w(px(sel_w))
                .h(px(sel_h))
                .border_1()
                .border_color(gpui::white().opacity(0.9));
            overlay = overlay.child(outline).child(border);
        }

        if shape == CropShape::Rectangle && sel_w > 24.0 && sel_h > 24.0 {
            for (left, top, width, height) in [
                (sel_x + sel_w / 3.0, sel_y, 1.0, sel_h),
                (sel_x + sel_w * 2.0 / 3.0, sel_y, 1.0, sel_h),
                (sel_x, sel_y + sel_h / 3.0, sel_w, 1.0),
                (sel_x, sel_y + sel_h * 2.0 / 3.0, sel_w, 1.0),
            ] {
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .h(px(height))
                        .bg(gpui::white().opacity(0.34)),
                );
            }
        }

        for (x, y) in [
            (sel_x, sel_y),
            (sel_x + sel_w, sel_y),
            (sel_x, sel_y + sel_h),
            (sel_x + sel_w, sel_y + sel_h),
        ] {
            overlay = overlay.child(
                div()
                    .absolute()
                    .left(px(x - 4.5))
                    .top(px(y - 4.5))
                    .w(px(9.))
                    .h(px(9.))
                    .rounded(px(2.))
                    .bg(gpui::white())
                    .border_1()
                    .border_color(gpui::black().opacity(0.45)),
            );
        }

        let label = format!(
            "{} × {}",
            crop.width.round() as u32,
            crop.height.round() as u32
        );
        let label_top = if sel_y - 22.0 >= BAR_H {
            sel_y - 22.0
        } else {
            sel_y + 4.0
        };
        overlay = overlay.child(
            div()
                .absolute()
                .left(px(sel_x))
                .top(px(label_top))
                .px(px(5.))
                .py(px(2.))
                .rounded(px(3.))
                .bg(gpui::black().opacity(0.68))
                .text_size(px(10.))
                .text_color(gpui::white())
                .child(label),
        );

        Some(overlay.into_any_element())
    }
}

fn push_arc(
    points: &mut Vec<(f32, f32)>,
    center: (f32, f32),
    radius: f32,
    start: f32,
    end: f32,
    steps: usize,
) {
    for step in 1..=steps {
        let t = start + (end - start) * step as f32 / steps as f32;
        points.push((center.0 + radius * t.cos(), center.1 + radius * t.sin()));
    }
}

fn shape_points(shape: CropShape, rect: (f32, f32, f32, f32)) -> Vec<(f32, f32)> {
    let (x, y, width, height) = rect;
    match shape {
        CropShape::Rectangle => vec![(x, y), (x + width, y), (x + width, y + height), (x, y + height)],
        CropShape::Ellipse => (0..96)
            .map(|step| {
                let angle = std::f32::consts::TAU * step as f32 / 96.0;
                (
                    x + width * 0.5 + width * 0.5 * angle.cos(),
                    y + height * 0.5 + height * 0.5 * angle.sin(),
                )
            })
            .collect(),
        CropShape::Rounded => {
            let radius = (width.min(height) * ROUNDED_RADIUS_RATIO)
                .min(width * 0.5)
                .min(height * 0.5);
            if radius <= 0.5 {
                return shape_points(CropShape::Rectangle, rect);
            }
            let mut points = Vec::new();
            points.push((x + radius, y));
            points.push((x + width - radius, y));
            push_arc(
                &mut points,
                (x + width - radius, y + radius),
                radius,
                -std::f32::consts::FRAC_PI_2,
                0.0,
                6,
            );
            points.push((x + width, y + radius));
            points.push((x + width, y + height - radius));
            push_arc(
                &mut points,
                (x + width - radius, y + height - radius),
                radius,
                0.0,
                std::f32::consts::FRAC_PI_2,
                6,
            );
            points.push((x + width - radius, y + height));
            points.push((x + radius, y + height));
            push_arc(
                &mut points,
                (x + radius, y + height - radius),
                radius,
                std::f32::consts::FRAC_PI_2,
                std::f32::consts::PI,
                6,
            );
            points.push((x, y + height - radius));
            points.push((x, y + radius));
            push_arc(
                &mut points,
                (x + radius, y + radius),
                radius,
                std::f32::consts::PI,
                std::f32::consts::PI * 1.5,
                6,
            );
            points
        }
    }
}

fn shape_hole_path(
    shape: CropShape,
    image_rect: (f32, f32, f32, f32),
    selection_rect: (f32, f32, f32, f32),
) -> Option<gpui::Path<Pixels>> {
    let outer = shape_points(CropShape::Rectangle, image_rect);
    let inner = shape_points(shape, selection_rect);
    if inner.len() < 3 {
        return None;
    }
    let mut builder = PathBuilder::fill();
    builder.move_to(point(px(outer[0].0), px(outer[0].1)));
    for (x, y) in outer.iter().skip(1) {
        builder.line_to(point(px(*x), px(*y)));
    }
    builder.close();
    if let Some((x, y)) = inner.last() {
        builder.move_to(point(px(*x), px(*y)));
    }
    for (x, y) in inner.iter().rev().skip(1) {
        builder.line_to(point(px(*x), px(*y)));
    }
    builder.close();
    builder.build().ok()
}

fn shape_outline_path(
    shape: CropShape,
    selection_rect: (f32, f32, f32, f32),
    width: f32,
) -> Option<gpui::Path<Pixels>> {
    let points = shape_points(shape, selection_rect);
    if points.len() < 3 {
        return None;
    }
    let mut builder = PathBuilder::stroke(px(width));
    builder.move_to(point(px(points[0].0), px(points[0].1)));
    for (x, y) in points.iter().skip(1) {
        builder.line_to(point(px(*x), px(*y)));
    }
    builder.close();
    builder.build().ok()
}

fn crop_handle_at(crop: CropRectF, point: (f32, f32), geom: EditGeom) -> Option<DragKind> {
    let crops = [
        (crop.x, crop.y, DragKind::Nw),
        (crop.right(), crop.y, DragKind::Ne),
        (crop.x, crop.bottom(), DragKind::Sw),
        (crop.right(), crop.bottom(), DragKind::Se),
    ];
    for (x, y, kind) in crops {
        let screen = geom.image_to_screen((x, y));
        if (screen.0 - point.0).abs() <= 9.0 && (screen.1 - point.1).abs() <= 9.0 {
            return Some(kind);
        }
    }
    None
}

fn dimension_row(
    label: &'static str,
    value: u32,
    active: bool,
    input: Option<Entity<TextInput>>,
    unit: ResizeUnit,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let display = unit.format(value);
    let field: AnyElement = if active {
        if let Some(input) = input {
            div()
                .flex_1()
                .h(px(30.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(palette.accent))
                .bg(rgb(palette.bg))
                .child(input)
                .into_any_element()
        } else {
            div()
                .flex_1()
                .h(px(30.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(palette.panel_border))
                .text_size(px(11.))
                .text_color(rgb(palette.text))
                .child(display.clone())
                .into_any_element()
        }
    } else {
        div()
            .id(if label == "宽" {
                "edit-resize-width"
            } else {
                "edit-resize-height"
            })
            .flex_1()
            .h(px(30.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .bg(rgb(palette.bg))
            .text_size(px(11.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.border_color(rgb(palette.accent)))
            .child(display)
            .on_click(listener)
            .into_any_element()
    };

    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .w(px(20.))
                .text_size(px(10.))
                .text_color(rgb(palette.muted))
                .child(label),
        )
        .child(field)
        .child(
            div()
                .text_size(px(10.))
                .text_color(rgb(palette.faint))
                .child(unit.label()),
        )
        .into_any_element()
}

fn edit_icon_action(
    id: &'static str,
    icon: &'static str,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_1()
        .h(px(34.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(palette.panel_border))
        .bg(tint(palette.panel_border, 0.18))
        .cursor(CursorStyle::PointingHand)
        .hover(|style| {
            style
                .border_color(rgb(palette.accent))
                .bg(tint(palette.accent, 0.10))
        })
        .child(
            svg()
                .path(icons::icon_path(icon))
                .size(px(16.))
                .text_color(rgb(palette.accent)),
        )
        .on_click(listener)
        .into_any_element()
}

pub(crate) fn tint(color: u32, factor: f32) -> Hsla {
    Hsla::from(rgb(color)).opacity(factor)
}

fn info_row(label: &'static str, value: &str, palette: Palette) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .text_size(px(11.))
        .child(div().text_color(rgb(palette.muted)).child(label))
        .child(div().text_color(rgb(palette.text)).child(value.to_owned()))
        .into_any_element()
}

fn window_button(
    id: &'static str,
    icon: &'static str,
    danger: bool,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let hover_bg = if danger {
        Hsla::from(rgb(0xE5484D))
    } else {
        tint(palette.panel_border, 0.55)
    };
    let hover_fg = if danger {
        gpui::white()
    } else {
        Hsla::from(rgb(palette.text))
    };
    div()
        .id(id)
        .group(id)
        .w(px(42.))
        .h(px(32.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor(CursorStyle::PointingHand)
        .hover(move |style| style.bg(hover_bg))
        .child(
            svg()
                .path(icons::icon_path(icon))
                .size(px(14.))
                .text_color(rgb(palette.muted))
                .group_hover(id, move |style| style.text_color(hover_fg)),
        )
        .on_click(listener)
        .into_any_element()
}

fn bar_icon(
    id: &'static str,
    icon: &'static str,
    enabled: bool,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut button = div()
        .id(id)
        .w(px(30.))
        .h(px(30.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .opacity(if enabled { 1.0 } else { 0.3 })
        .cursor(if enabled {
            CursorStyle::PointingHand
        } else {
            CursorStyle::Arrow
        })
        .child(
            svg()
                .path(icons::icon_path(icon))
                .size(px(17.))
                .text_color(rgb(palette.text)),
        );
    if enabled {
        button = button
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .on_click(listener);
    }
    button.into_any_element()
}

fn pick_save_path(current: &PathBuf) -> Option<PathBuf> {
    #[cfg(windows)]
    center_next_dialog();
    let format = export::format_for_path(current).unwrap_or(export::SaveFormat::Png);
    let stem = current
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "image".to_owned());
    let directory = current.parent().map(|parent| parent.to_path_buf());
    let mut dialog = rfd::FileDialog::new()
        .set_title("Mira — 另存为")
        .set_file_name(format!("{stem}-编辑.{}", format.extension()))
        .add_filter("PNG", &["png"])
        .add_filter("JPEG", &["jpg", "jpeg"])
        .add_filter("WebP", &["webp"])
        .add_filter("BMP", &["bmp"]);
    if let Some(directory) = directory {
        dialog = dialog.set_directory(directory);
    }
    let mut path = dialog.save_file()?;
    if path.extension().is_none() {
        path.set_extension(format.extension());
    }
    Some(path)
}

pub(crate) fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::ResizeUnit;

    #[test]
    fn resize_unit_formats_pixels_in_the_selected_unit() {
        assert_eq!(ResizeUnit::Px.format(3840), "3840");
        assert_eq!(ResizeUnit::Cm.format(3840), "101.6");
        assert_eq!(ResizeUnit::Mm.format(3840), "1016.0");
        assert_eq!(ResizeUnit::In.format(3840), "40.0");
    }

    #[test]
    fn resize_unit_parses_back_to_pixels() {
        assert_eq!(ResizeUnit::Px.parse("3840"), Some(3840));
        assert_eq!(ResizeUnit::Cm.parse("101.6"), Some(3840));
        assert_eq!(ResizeUnit::In.parse("40"), Some(3840));
        assert_eq!(ResizeUnit::Mm.parse("0"), None);
        assert_eq!(ResizeUnit::Px.parse("abc"), None);
    }
}
