//! 编辑模式的画布交互、工具面板与文件操作。

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, CursorStyle, Entity, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, RenderImage, ScrollDelta, ScrollWheelEvent,
    Window, canvas, div, point, prelude::*, px, rgb, rgba, size, svg,
};
use image::RgbaImage;
use mira_core::edit::{
    AnnotationShape, ArrowEnds, CropRect, CropShape, EditDoc, EditOp, MAX_ANNOTATION_THICKNESS,
    MAX_MOSAIC_RADIUS, MAX_STRAIGHTEN_TENTHS, ROUNDED_RADIUS_RATIO, StampBorder, TextStyle,
    ToneParams, export,
};
use mira_core::{decode, fileops, resize, view};

use crate::text_input::TextInput;
use crate::theme::Palette;
use crate::{Viewer, center_next_dialog, chrome, icons};

mod annotation_toolbar;
use annotation_toolbar::{AnnotationPicker, AnnotationTriggerBounds};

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
    Ai,
    Add,
    Adjust,
    Text,
    Cutout,
    Erase,
    Clarity,
    Tone,
}

/// WPS 右侧竖栏的固定顺序。
pub(crate) const TOOLS: [EditTool; 8] = [
    EditTool::Ai,
    EditTool::Add,
    EditTool::Adjust,
    EditTool::Text,
    EditTool::Cutout,
    EditTool::Erase,
    EditTool::Clarity,
    EditTool::Tone,
];

impl EditTool {
    pub(crate) fn icon(self) -> &'static str {
        match self {
            EditTool::Ai => "ai",
            EditTool::Add => "insert",
            EditTool::Adjust => "crop",
            EditTool::Text => "text",
            EditTool::Cutout => "cutout",
            EditTool::Erase => "erase",
            EditTool::Clarity => "clarity",
            EditTool::Tone => "adjust",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            EditTool::Ai => "AI改图",
            EditTool::Add => "添加",
            EditTool::Adjust => "调整",
            EditTool::Text => "识文改字",
            EditTool::Cutout => "抠图",
            EditTool::Erase => "消除",
            EditTool::Clarity => "变清晰",
            EditTool::Tone => "调色",
        }
    }

    pub(crate) fn ready(self) -> bool {
        true
    }

    fn panel_title(self) -> &'static str {
        match self {
            EditTool::Text => "文字识别",
            EditTool::Tone => "滤镜",
            other => other.label(),
        }
    }
}

/// 「添加」浮卡内的四个分组；同一时间只展开一个。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum AddSection {
    Annotate,
    Material,
    Watermark,
    Mosaic,
}

const ADD_SECTIONS: [AddSection; 4] = [
    AddSection::Annotate,
    AddSection::Material,
    AddSection::Watermark,
    AddSection::Mosaic,
];

impl AddSection {
    fn label(self) -> &'static str {
        match self {
            AddSection::Annotate => "标注",
            AddSection::Material => "素材",
            AddSection::Watermark => "水印",
            AddSection::Mosaic => "马赛克",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            AddSection::Annotate => "annotate",
            AddSection::Material => "material",
            AddSection::Watermark => "watermark",
            AddSection::Mosaic => "mosaic",
        }
    }

    fn id(self) -> &'static str {
        match self {
            AddSection::Annotate => "add-section-annotate",
            AddSection::Material => "add-section-material",
            AddSection::Watermark => "add-section-watermark",
            AddSection::Mosaic => "add-section-mosaic",
        }
    }
}

/// 标注 11 个工具，顺序与 WPS 一致。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum AnnotateKind {
    Text,
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    Brush,
    Cross,
    Check,
    Question,
    Number,
    Flag,
}

const ANNOTATE_KINDS: [AnnotateKind; 11] = [
    AnnotateKind::Text,
    AnnotateKind::Rectangle,
    AnnotateKind::Ellipse,
    AnnotateKind::Line,
    AnnotateKind::Arrow,
    AnnotateKind::Brush,
    AnnotateKind::Cross,
    AnnotateKind::Check,
    AnnotateKind::Question,
    AnnotateKind::Number,
    AnnotateKind::Flag,
];

impl AnnotateKind {
    fn from_op(op: &EditOp) -> Option<Self> {
        Some(match op {
            EditOp::Text { .. } => Self::Text,
            EditOp::AnnotateStroke { .. } => Self::Brush,
            EditOp::AnnotationNumber { .. } => Self::Number,
            EditOp::AnnotateLine { ends: ArrowEnds::None, .. } => Self::Line,
            EditOp::AnnotateLine { .. } => Self::Arrow,
            EditOp::AnnotateShape { shape, .. } => {
                ANNOTATE_KINDS.into_iter().find(|kind| kind.shape() == Some(*shape))?
            }
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            AnnotateKind::Text => "文字",
            AnnotateKind::Rectangle => "矩形",
            AnnotateKind::Ellipse => "圆形",
            AnnotateKind::Line => "线条",
            AnnotateKind::Arrow => "箭头",
            AnnotateKind::Brush => "画笔",
            AnnotateKind::Cross => "叉号",
            AnnotateKind::Check => "对勾",
            AnnotateKind::Question => "问号",
            AnnotateKind::Number => "序号",
            AnnotateKind::Flag => "红旗",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            AnnotateKind::Text => "text",
            AnnotateKind::Rectangle => "rectangle",
            AnnotateKind::Ellipse => "ellipse",
            AnnotateKind::Line => "line",
            AnnotateKind::Arrow => "arrow",
            AnnotateKind::Brush => "brush",
            AnnotateKind::Cross => "cross",
            AnnotateKind::Check => "check",
            AnnotateKind::Question => "question",
            AnnotateKind::Number => "number",
            AnnotateKind::Flag => "flag",
        }
    }

    fn id(self) -> &'static str {
        match self {
            AnnotateKind::Text => "annotate-tool-text",
            AnnotateKind::Rectangle => "annotate-tool-rectangle",
            AnnotateKind::Ellipse => "annotate-tool-ellipse",
            AnnotateKind::Line => "annotate-tool-line",
            AnnotateKind::Arrow => "annotate-tool-arrow",
            AnnotateKind::Brush => "annotate-tool-brush",
            AnnotateKind::Cross => "annotate-tool-cross",
            AnnotateKind::Check => "annotate-tool-check",
            AnnotateKind::Question => "annotate-tool-question",
            AnnotateKind::Number => "annotate-tool-number",
            AnnotateKind::Flag => "annotate-tool-flag",
        }
    }

    fn shape(self) -> Option<AnnotationShape> {
        match self {
            AnnotateKind::Text => Some(AnnotationShape::Text),
            AnnotateKind::Rectangle => Some(AnnotationShape::Rectangle),
            AnnotateKind::Ellipse => Some(AnnotationShape::Ellipse),
            AnnotateKind::Line => Some(AnnotationShape::Line),
            AnnotateKind::Arrow => Some(AnnotationShape::Arrow),
            AnnotateKind::Cross => Some(AnnotationShape::Cross),
            AnnotateKind::Check => Some(AnnotationShape::Check),
            AnnotateKind::Question => Some(AnnotationShape::Question),
            AnnotateKind::Number => Some(AnnotationShape::Number),
            AnnotateKind::Flag => Some(AnnotationShape::Flag),
            AnnotateKind::Brush => None,
        }
    }

    fn is_point_tool(self) -> bool {
        matches!(
            self,
            AnnotateKind::Cross
                | AnnotateKind::Check
                | AnnotateKind::Question
                | AnnotateKind::Number
                | AnnotateKind::Flag
        )
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum BrushMode {
    Paint,
    Erase,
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
    ThreeFour,
    ThreeTwo,
    TwoThree,
    SixteenNine,
    NineSixteen,
    FiveThree,
    EighteenNine,
    NineEighteen,
}

impl CropAspect {
    pub(crate) const ALL: [CropAspect; 12] = [
        CropAspect::Free,
        CropAspect::Original,
        CropAspect::Square,
        CropAspect::FourThree,
        CropAspect::ThreeFour,
        CropAspect::ThreeTwo,
        CropAspect::TwoThree,
        CropAspect::SixteenNine,
        CropAspect::NineSixteen,
        CropAspect::FiveThree,
        CropAspect::EighteenNine,
        CropAspect::NineEighteen,
    ];

    fn label(self) -> &'static str {
        match self {
            CropAspect::Free => "自由",
            CropAspect::Original => "原图",
            CropAspect::Square => "1:1",
            CropAspect::FourThree => "4:3",
            CropAspect::ThreeFour => "3:4",
            CropAspect::ThreeTwo => "3:2",
            CropAspect::TwoThree => "2:3",
            CropAspect::SixteenNine => "16:9",
            CropAspect::NineSixteen => "9:16",
            CropAspect::FiveThree => "5:3",
            CropAspect::EighteenNine => "18:9",
            CropAspect::NineEighteen => "9:18",
        }
    }

    fn id(self) -> &'static str {
        match self {
            CropAspect::Free => "crop-aspect-free",
            CropAspect::Original => "crop-aspect-original",
            CropAspect::Square => "crop-aspect-square",
            CropAspect::FourThree => "crop-aspect-4-3",
            CropAspect::ThreeFour => "crop-aspect-3-4",
            CropAspect::ThreeTwo => "crop-aspect-3-2",
            CropAspect::TwoThree => "crop-aspect-2-3",
            CropAspect::SixteenNine => "crop-aspect-16-9",
            CropAspect::NineSixteen => "crop-aspect-9-16",
            CropAspect::FiveThree => "crop-aspect-5-3",
            CropAspect::EighteenNine => "crop-aspect-18-9",
            CropAspect::NineEighteen => "crop-aspect-9-18",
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
            CropAspect::ThreeFour => Some(3.0 / 4.0),
            CropAspect::ThreeTwo => Some(3.0 / 2.0),
            CropAspect::TwoThree => Some(2.0 / 3.0),
            CropAspect::SixteenNine => Some(16.0 / 9.0),
            CropAspect::NineSixteen => Some(9.0 / 16.0),
            CropAspect::FiveThree => Some(5.0 / 3.0),
            CropAspect::EighteenNine => Some(18.0 / 9.0),
            CropAspect::NineEighteen => Some(9.0 / 18.0),
        }
    }
}

const CROP_SHAPES: [CropShape; 3] = [
    CropShape::Rectangle,
    CropShape::Ellipse,
    CropShape::Rounded,
];

/// 裁剪「尺寸」页签的预设；`None` 为自由裁剪。
const CROP_PRESETS: [(&str, Option<(u32, u32)>); 7] = [
    ("自由裁剪", None),
    ("原图尺寸", Some((800, 600))),
    ("公众号首图", Some((900, 383))),
    ("公众号次图", Some((200, 200))),
    ("朋友圈封面", Some((1080, 1080))),
    ("电脑壁纸", Some((1920, 1080))),
    ("A4", Some((2480, 3508))),
];

/// 水印九宫格：前两项是上传图片和文本水印，其余是模板。
const WATERMARK_TEMPLATES: [&str; 9] = [
    "上传图片",
    "文本水印",
    "内部资料",
    "保密",
    "绝密",
    "三角警示",
    "椭圆印章",
    "虚线印章",
    "双线印章",
];

const STAMP_BORDERS: [StampBorder; 7] = [
    StampBorder::Ring,
    StampBorder::DashedRing,
    StampBorder::Diamond,
    StampBorder::Triangle,
    StampBorder::Oval,
    StampBorder::DashedFrame,
    StampBorder::DoubleLine,
];

const BASIC_FILTERS: [&str; 25] = [
    "原图",
    "自然",
    "暖光",
    "冷调",
    "黑白",
    "褪色",
    "质感",
    "ins白",
    "明亮",
    "甜美",
    "日系",
    "港风",
    "大海",
    "阳光",
    "秋日",
    "乐园",
    "强对比",
    "黑白色",
    "柔和",
    "灰度",
    "鲜艳",
    "奶油",
    "美味",
    "野餐",
    "更多滤镜",
];

const AI_SHORTCUTS: [(&str, &str); 8] = [
    ("裁剪旋转", "crop"),
    ("标注", "annotate"),
    ("矫正", "rotate"),
    ("马赛克", "mosaic"),
    ("水印", "watermark"),
    ("素材", "sticker"),
    ("滤镜", "filter"),
    ("调色", "adjust"),
];

const TEXT_ACTIONS: [(&str, &str); 4] = [
    ("提取文字", "将图中文字提取为纯文本内容"),
    ("公式/表格提取", "支持对公式/表格的精准识别提取"),
    ("无痕改字", "无痕修改图中文字"),
    ("文字变清晰", "优化图片内容，使文字清晰立现"),
];

const CUTOUT_ACTIONS: [&str; 6] = ["抠图形", "抠文字", "抠商品", "抠人像", "手动涂抹", "智能点选"];

const ERASE_MODES: [&str; 4] = ["涂抹", "框选", "圈选", "点选"];

const CLARITY_TYPES: [&str; 4] = ["通用", "文本", "人像", "图纸"];

const CLARITY_ACTIONS: [(&str, [&str; 4]); 3] = [
    ("文本", ["画面柔和", "提升亮度", "黑白强化", "灰度提升"]),
    ("人像", ["人像美颜", "肤色修正", "老照片上色", "亮度增强"]),
    ("图纸", ["线条增强", "色彩增强", "屏纹去除", "去除杂色"]),
];

const ANNOTATION_COLORS: [(&str, [u8; 4]); 10] = [
    ("红", [232, 64, 58, 255]),
    ("橙", [243, 156, 18, 255]),
    ("黄", [247, 203, 55, 255]),
    ("绿", [39, 174, 96, 255]),
    ("蓝", [73, 91, 247, 255]),
    ("黑", [30, 31, 34, 255]),
    ("白", [255, 255, 255, 255]),
    ("灰", [116, 124, 139, 255]),
    ("青", [10, 122, 140, 255]),
    ("紫", [130, 79, 205, 255]),
];

fn annotation_color(color: [u8; 4]) -> Hsla {
    Hsla::from(gpui::rgba(u32::from_be_bytes(color)))
}

const EDIT_FONTS: [(&str, &str); 4] = [
    ("微软雅黑", "msyh.ttc"),
    ("宋体", "simsun.ttc"),
    ("黑体", "simhei.ttf"),
    ("Segoe UI", "segoeui.ttf"),
];

fn load_edit_fonts() -> Vec<(&'static str, Arc<Vec<u8>>)> {
    let directory = std::env::var_os("WINDIR")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
        .join("Fonts");
    EDIT_FONTS
        .iter()
        .filter_map(|&(name, filename)| {
            std::fs::read(directory.join(filename))
                .ok()
                .map(|data| (name, Arc::new(data)))
        })
        .collect()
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
enum CropField {
    Width,
    Height,
}

struct CropInput {
    field: CropField,
    input: Entity<TextInput>,
}

struct TextEdit {
    input: Entity<TextInput>,
    anchor: (f32, f32),
    initial_width: f32,
    target: Option<usize>,
    style: AnnotateStyle,
}

#[derive(Clone, Copy)]
struct AnnotateStyle {
    color: [u8; 4],
    thickness: u32,
    fill: Option<[u8; 4]>,
    dashed: bool,
    arrow_ends: ArrowEnds,
    marker_size: Option<u32>,
    text_size: u32,
    text_style: TextStyle,
    text_font: Option<usize>,
}

#[derive(Clone, Copy)]
struct AnnotationMove {
    anchor: (f32, f32),
    offset: (f32, f32),
    limits: AnnotationMoveLimits,
    started: bool,
}

#[derive(Clone, Copy)]
struct AnnotationMoveLimits {
    x: (f32, f32),
    y: (f32, f32),
}

impl AnnotationMoveLimits {
    fn new((x, y, w, h): (f32, f32, f32, f32), (width, height): (f32, f32)) -> Self {
        Self {
            x: ((-x).ceil().min(0.0), (width - x - w).floor().max(0.0)),
            y: ((-y).ceil().min(0.0), (height - y - h).floor().max(0.0)),
        }
    }

    fn clamp(self, (x, y): (f32, f32)) -> (f32, f32) {
        (x.clamp(self.x.0, self.x.1), y.clamp(self.y.0, self.y.1))
    }
}

type PositionedTexture = (Arc<RenderImage>, gpui::Bounds<Pixels>);

struct AnnotationTextures {
    background: Arc<RenderImage>,
    object: Arc<RenderImage>,
    origin: (i32, i32),
    dimensions: (u32, u32),
}

struct AnnotationPreview {
    index: usize,
    generation: u64,
    textures: Option<AnnotationTextures>,
    show_until_refresh: bool,
}

struct AnnotationHit {
    index: usize,
    interior: bool,
}

const ANNOTATION_DRAG_THRESHOLD: f32 = 3.0;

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
    add_section: AddSection,
    add_open: bool,
    crop: Option<CropRectF>,
    crop_drag: Option<CropDrag>,
    crop_aspect: CropAspect,
    crop_shape: CropShape,
    crop_tab: CropTab,
    crop_preset: usize,
    crop_input: Option<CropInput>,
    crop_lock: bool,
    crop_unit: ResizeUnit,
    annotate_kind: AnnotateKind,
    annotate_end: Option<(f32, f32)>,
    annotate_styles: [AnnotateStyle; ANNOTATE_KINDS.len()],
    annotate_rect: Option<CropRectF>,
    annotate_drag: Option<(f32, f32)>,
    annotate_points: Vec<(f32, f32)>,
    /// 当前选中的标注对象（历史操作下标）；属性条改动会回写到它。
    selected_annotation: Option<usize>,
    annotation_pick: Option<(usize, (f32, f32))>,
    annotation_move: Option<AnnotationMove>,
    annotation_preview: Option<AnnotationPreview>,
    annotation_menu: Option<(f32, f32)>,
    annotation_picker: Option<AnnotationPicker>,
    annotation_triggers: AnnotationTriggerBounds,
    text_edit: Option<TextEdit>,
    fonts: Vec<(&'static str, Arc<Vec<u8>>)>,
    mosaic_size: u32,
    mosaic_input: Option<Entity<TextInput>>,
    mosaic_mode: BrushMode,
    mosaic_style: usize,
    mosaic_block: u32,
    mosaic_hover: Option<(f32, f32)>,
    mosaic_points: Vec<(f32, f32)>,
    mosaic_clear_preview: Option<RgbaImage>,
    mosaic_preview_texture: Option<Arc<RenderImage>>,
    mosaic_preview_rendered: usize,
    preview_pixels: Option<RgbaImage>,
    straighten_angle: f32,
    straighten_input: Option<Entity<TextInput>>,
    clarity_tab: usize,
    repair_mode: usize,
    repair_eraser: bool,
    repair_size: u32,
    inspector_open: bool,
    pan_canvas: bool,
    filter_thumbnails: Vec<Arc<RenderImage>>,
    tone_filter: usize,
    tone_strength: u32,
    tone_brightness: i16,
    tone_contrast: i16,
    tone_saturation: i16,
    tone_temperature: i16,
    tone_tint: i16,
    tone_opacity: u32,
    resize_width: u32,
    resize_height: u32,
    resize_unit: ResizeUnit,
    resize_lock: bool,
    resize_input: Option<ResizeInput>,
    texture: Option<Arc<RenderImage>>,
    view: view::View,
    fit: bool,
    saved: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum WatermarkField {
    Opacity,
    Angle,
    Spacing,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToneField {
    Strength,
    Brightness,
    Contrast,
    Saturation,
    Temperature,
    Tint,
    Opacity,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum SliderId {
    Mosaic,
    Repair,
    Rotate,
    Watermark(WatermarkField),
    Tone(ToneField),
}

impl ToneField {
    fn label(self) -> &'static str {
        match self {
            ToneField::Strength => "强度",
            ToneField::Brightness => "亮度",
            ToneField::Contrast => "对比度",
            ToneField::Saturation => "饱和度",
            ToneField::Temperature => "色温",
            ToneField::Tint => "色调",
            ToneField::Opacity => "不透明度",
        }
    }

    fn min(self) -> i16 {
        match self {
            ToneField::Strength | ToneField::Opacity => 0,
            _ => -100,
        }
    }

    fn max(self) -> i16 {
        100
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum CropTab {
    Size,
    Ratio,
    Shape,
}

impl CropTab {
    const ALL: [CropTab; 3] = [CropTab::Size, CropTab::Ratio, CropTab::Shape];

    fn label(self) -> &'static str {
        match self {
            CropTab::Size => "尺寸",
            CropTab::Ratio => "比例",
            CropTab::Shape => "形状",
        }
    }

    fn id(self) -> &'static str {
        match self {
            CropTab::Size => "crop-tab-size",
            CropTab::Ratio => "crop-tab-ratio",
            CropTab::Shape => "crop-tab-shape",
        }
    }
}

/// WPS 马赛克样式缩略图；目前用本地块大小生成，后续可替换为在线样式。
const MOSAIC_STYLES: [u32; 12] = [4, 6, 8, 10, 12, 14, 18, 22, 28, 36, 48, 64];
const MOSAIC_STYLE_LABELS: [&str; 12] = [
    "4 px", "6 px", "8 px", "10 px", "12 px", "14 px", "18 px", "22 px", "28 px", "36 px", "48 px",
    "64 px",
];

impl EditSession {
    fn new(source: RgbaImage) -> Self {
        let width = source.width();
        let height = source.height();
        Self {
            doc: EditDoc::new(source),
            tool: EditTool::Add,
            add_section: AddSection::Annotate,
            add_open: true,
            crop: None,
            crop_drag: None,
            crop_aspect: CropAspect::Free,
            crop_shape: CropShape::Rectangle,
            crop_tab: CropTab::Size,
            crop_preset: 0,
            crop_input: None,
            crop_lock: false,
            crop_unit: ResizeUnit::Px,
            annotate_kind: AnnotateKind::Rectangle,
            annotate_end: None,
            annotate_styles: [AnnotateStyle {
                color: ANNOTATION_COLORS[0].1,
                thickness: 4,
                fill: None,
                dashed: false,
                arrow_ends: ArrowEnds::End,
                marker_size: None,
                text_size: 32,
                text_style: TextStyle::default(),
                text_font: Some(0),
            }; ANNOTATE_KINDS.len()],
            annotate_rect: None,
            annotate_drag: None,
            annotate_points: Vec::new(),
            selected_annotation: None,
            annotation_pick: None,
            annotation_move: None,
            annotation_preview: None,
            annotation_menu: None,
            annotation_picker: None,
            annotation_triggers: AnnotationTriggerBounds::default(),
            text_edit: None,
            fonts: load_edit_fonts(),
            mosaic_size: 20,
            mosaic_input: None,
            mosaic_mode: BrushMode::Paint,
            mosaic_style: 0,
            mosaic_block: MOSAIC_STYLES[0],
            mosaic_hover: None,
            mosaic_points: Vec::new(),
            mosaic_clear_preview: None,
            mosaic_preview_texture: None,
            mosaic_preview_rendered: 0,
            preview_pixels: None,
            straighten_angle: 0.0,
            straighten_input: None,
            clarity_tab: 0,
            repair_mode: 0,
            repair_eraser: false,
            repair_size: 20,
            inspector_open: true,
            pan_canvas: false,
            filter_thumbnails: Vec::new(),
            tone_filter: 0,
            tone_strength: 100,
            tone_brightness: 0,
            tone_contrast: 0,
            tone_saturation: 0,
            tone_temperature: 0,
            tone_tint: 0,
            tone_opacity: 100,
            resize_width: width,
            resize_height: height,
            resize_unit: ResizeUnit::Px,
            resize_lock: true,
            resize_input: None,
            texture: None,
            view: view::View {
                scale: 1.0,
                offset: (0.0, 0.0),
            },
            fit: true,
            saved: false,
        }
    }

    fn mosaic_radius(&self) -> u32 {
        self.mosaic_size.div_ceil(2).clamp(1, MAX_MOSAIC_RADIUS)
    }

    fn clear_gestures(&mut self) {
        self.crop_drag = None;
        self.annotate_rect = None;
        self.annotate_drag = None;
        self.annotate_end = None;
        self.annotate_points.clear();
        self.annotation_pick = None;
        self.annotation_move = None;
        self.annotation_menu = None;
        self.annotation_picker = None;
        self.mosaic_hover = None;
        self.mosaic_points.clear();
        self.mosaic_clear_preview = None;
    }

    fn annotations_active(&self) -> bool {
        self.tool == EditTool::Add && self.add_open && self.add_section == AddSection::Annotate
    }

    fn annotation_at(&self, point: (f32, f32), tolerance: f32) -> Option<AnnotationHit> {
        let mut interior = None;
        for (index, op) in self.doc.annotations() {
            if matches!(op, EditOp::OverlayImage { .. }) {
                continue;
            }
            if annotation_hit(op, point, tolerance) {
                return Some(AnnotationHit {
                    index,
                    interior: false,
                });
            }
            if interior.is_none() && hollow_shape_contains(op, point) {
                interior = Some(AnnotationHit {
                    index,
                    interior: true,
                });
            }
        }
        interior
    }

    fn selected_annotation(&self) -> Option<&EditOp> {
        self.doc.annotation(self.selected_annotation?)
    }

    fn annotation_tool(&self) -> AnnotateKind {
        if self.text_edit.is_some() {
            return AnnotateKind::Text;
        }
        self.selected_annotation()
            .and_then(AnnotateKind::from_op)
            .unwrap_or(self.annotate_kind)
    }

    fn new_annotation_style(&self) -> AnnotateStyle {
        self.annotate_styles[self.annotate_kind as usize]
    }

    fn begin_annotation_move(&mut self, anchor: (f32, f32)) {
        let Some(bounds) = self.selected_annotation().and_then(annotation_bounds) else {
            return;
        };
        self.annotation_move = Some(AnnotationMove {
            anchor,
            offset: (0.0, 0.0),
            limits: AnnotationMoveLimits::new(bounds, self.dimensions()),
            started: false,
        });
    }

    fn annotation_style(&self) -> AnnotateStyle {
        if let Some(edit) = self.text_edit.as_ref() {
            return edit.style;
        }
        let kind = self.annotation_tool();
        let mut style = self.annotate_styles[kind as usize];
        match self.selected_annotation() {
            Some(EditOp::AnnotateShape {
                rect,
                color,
                thickness,
                fill,
                dashed,
                ..
            }) => {
                style.color = *color;
                style.thickness = *thickness;
                style.fill = *fill;
                style.dashed = *dashed;
                if kind.is_point_tool() {
                    style.marker_size = Some(rect.width.min(rect.height));
                }
            }
            Some(EditOp::AnnotateLine {
                color,
                thickness,
                dashed,
                ends,
                ..
            }) => {
                style.color = *color;
                style.thickness = *thickness;
                style.dashed = *dashed;
                style.arrow_ends = *ends;
            }
            Some(EditOp::AnnotateStroke { color, thickness, .. }) => {
                style.color = *color;
                style.thickness = *thickness;
            }
            Some(EditOp::AnnotationNumber { rect, color, thickness, .. }) => {
                style.color = *color;
                style.thickness = *thickness;
                style.marker_size = Some(rect.width.min(rect.height));
            }
            Some(EditOp::Text {
                color,
                size,
                style: text_style,
                font,
                ..
            }) => {
                style.color = *color;
                style.text_size = *size;
                style.text_style = *text_style;
                style.text_font = self
                    .fonts
                    .iter()
                    .position(|(_, data)| Arc::ptr_eq(font, data));
            }
            _ => {}
        }
        style
    }

    fn dimensions(&self) -> (f32, f32) {
        (self.doc.width() as f32, self.doc.height() as f32)
    }

    fn sync_tone_fields(&mut self) {
        let params = match self.doc.ops().last() {
            Some(EditOp::Tone(params)) if self.doc.is_dirty() => *params,
            _ => ToneParams::default(),
        };
        self.tone_filter = params.filter as usize;
        self.tone_strength = params.strength as u32;
        self.tone_brightness = params.brightness;
        self.tone_contrast = params.contrast;
        self.tone_saturation = params.saturation;
        self.tone_temperature = params.temperature;
        self.tone_tint = params.tint;
        self.tone_opacity = params.opacity as u32;
    }

    fn prepare_filter_thumbnails(&mut self) {
        if !self.filter_thumbnails.is_empty() {
            return;
        }
        let sample = image::DynamicImage::ImageRgba8(image::imageops::thumbnail(
            self.doc.working(),
            156,
            124,
        ))
        .resize_to_fill(78, 62, image::imageops::FilterType::Triangle)
        .into_rgba8();
        self.filter_thumbnails = (0..BASIC_FILTERS.len() - 1)
            .filter_map(|index| {
                let params = ToneParams {
                    filter: index as u8,
                    ..ToneParams::default()
                };
                let filtered = mira_core::edit::tone_preview(&sample, &params).ok()?;
                Some(Arc::new(crate::render_image_from_rgba(filtered)))
            })
            .collect();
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
    fn contains_canvas(self, point: (f32, f32)) -> bool {
        point.0 >= self.canvas_x
            && point.0 < self.canvas_x + self.canvas_w
            && point.1 >= self.canvas_y
            && point.1 < self.canvas_y + self.canvas_h
    }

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

fn pixel_point(point: (f32, f32), dimensions: (u32, u32)) -> (u32, u32) {
    (
        (point.0.floor() as u32).min(dimensions.0.saturating_sub(1)),
        (point.1.floor() as u32).min(dimensions.1.saturating_sub(1)),
    )
}

fn pixel_points(points: &[(f32, f32)], dimensions: (u32, u32)) -> Vec<(u32, u32)> {
    let mut pixels: Vec<_> = points.iter().map(|&p| pixel_point(p, dimensions)).collect();
    pixels.dedup();
    pixels
}

fn annotation_marker_rect(center: (f32, f32), side: f32, bounds: (f32, f32)) -> CropRectF {
    let side = side.clamp(1.0, bounds.0.min(bounds.1).max(1.0));
    let left = (center.0 - side * 0.5).clamp(0.0, (bounds.0 - side).max(0.0));
    let top = (center.1 - side * 0.5).clamp(0.0, (bounds.1 - side).max(0.0));
    CropRectF::from_edges(left, top, left + side, top + side, bounds)
}

fn resize_annotation_marker(rect: CropRect, size: Option<u32>, bounds: (u32, u32)) -> CropRect {
    let Some(size) = size.filter(|size| *size != rect.width.min(rect.height)) else {
        return rect;
    };
    let center = (
        rect.x as f32 + rect.width as f32 * 0.5,
        rect.y as f32 + rect.height as f32 * 0.5,
    );
    let new = annotation_marker_rect(center, size as f32, (bounds.0 as f32, bounds.1 as f32));
    CropRect::from_f32(new.x, new.y, new.width, new.height, bounds).unwrap_or(rect)
}

/// 标注对象在图片坐标系里的包围盒 (x, y, w, h)。
fn annotation_bounds(op: &EditOp) -> Option<(f32, f32, f32, f32)> {
    match op {
        EditOp::AnnotateLine {
            start,
            end,
            thickness,
            ends,
            ..
        } => {
            let a = (start.0 as f32 + 0.5, start.1 as f32 + 0.5);
            let b = (end.0 as f32 + 0.5, end.1 as f32 + 0.5);
            let (mut left, mut top, mut right, mut bottom) = (a.0, a.1, a.0, a.1);
            for (x, y) in std::iter::once(b).chain(
                ends.segments(a, b, *thickness as f32).flat_map(|(wings, _)| wings),
            ) {
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
            }
            let pad = *thickness as f32 * 0.5;
            Some((
                left - pad,
                top - pad,
                right - left + pad * 2.0,
                bottom - top + pad * 2.0,
            ))
        }
        EditOp::AnnotateShape { rect, .. } | EditOp::AnnotationNumber { rect, .. } => Some((
            rect.x as f32,
            rect.y as f32,
            rect.width as f32,
            rect.height as f32,
        )),
        EditOp::AnnotateStroke { points, thickness, .. } => {
            let (first_x, first_y) = *points.first()?;
            let mut left = first_x as f32;
            let mut top = first_y as f32;
            let mut right = left;
            let mut bottom = top;
            for (x, y) in points {
                left = left.min(*x as f32);
                top = top.min(*y as f32);
                right = right.max(*x as f32);
                bottom = bottom.max(*y as f32);
            }
            let pad = *thickness as f32 * 0.5;
            Some((
                left - pad,
                top - pad,
                right - left + pad * 2.0,
                bottom - top + pad * 2.0,
            ))
        }
        EditOp::OverlayImage { x, y, pixels } => Some((
            *x as f32,
            *y as f32,
            pixels.width() as f32,
            pixels.height() as f32,
        )),
        EditOp::Text {
            text,
            font,
            font_index,
            x,
            y,
            size,
            angle_tenths,
            style,
            ..
        } => {
            let (width, height) =
                mira_core::edit::measure_text(font, *font_index, text, *size, *style)?;
            let (width, height) = (width as f32, height as f32);
            let angle = (*angle_tenths as f32 / 10.0).to_radians();
            let (sin, cos) = angle.sin_cos();
            let rotated_width = width * cos.abs() + height * sin.abs();
            let rotated_height = width * sin.abs() + height * cos.abs();
            Some((
                *x as f32 + (width - rotated_width) * 0.5,
                *y as f32 + (height - rotated_height) * 0.5,
                rotated_width,
                rotated_height,
            ))
        }
        _ => None,
    }
}

/// 点到线段的距离，手绘标注按笔画命中。
fn point_segment_distance(p: (f32, f32), a: (u32, u32), b: (u32, u32)) -> f32 {
    let (px, py) = p;
    let (ax, ay) = (a.0 as f32, a.1 as f32);
    let (bx, by) = (b.0 as f32, b.1 as f32);
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= f32::EPSILON {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0);
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// 命中已有标注。容差按屏幕像素换算，缩放后手感一致。
fn annotation_hit(op: &EditOp, point: (f32, f32), tolerance: f32) -> bool {
    match op {
        EditOp::AnnotateLine {
            start,
            end,
            thickness,
            ends,
            ..
        } => {
            let reach = *thickness as f32 * 0.5 + tolerance;
            point_segment_distance(point, *start, *end) <= reach
                || ends.segments(
                        (start.0 as f32, start.1 as f32),
                        (end.0 as f32, end.1 as f32),
                        *thickness as f32,
                    )
                    .any(|(wings, (tip_x, tip_y))| {
                        let tip = (tip_x.round() as u32, tip_y.round() as u32);
                        wings.into_iter().any(|(x, y)| {
                            point_segment_distance(point, (x.round() as u32, y.round() as u32), tip)
                                <= reach
                        })
                    })
        }
        EditOp::AnnotateStroke {
            points, thickness, ..
        } => {
            let reach = *thickness as f32 * 0.5 + tolerance;
            points.windows(2).any(|pair| {
                point_segment_distance(point, pair[0], pair[1]) <= reach
            }) || (points.len() == 1 && {
                let p = points[0];
                ((point.0 - p.0 as f32).powi(2) + (point.1 - p.1 as f32).powi(2)).sqrt() <= reach
            })
        }
        _ => {
            let Some((x, y, w, h)) = annotation_bounds(op) else {
                return false;
            };
            let px = point.0;
            let py = point.1;
            let inside = px >= x - tolerance
                && py >= y - tolerance
                && px <= x + w + tolerance
                && py <= y + h + tolerance;
            if !inside {
                return false;
            }
            // 小对象（点类图标、文字）整块可点；大形状只认边框，避免挡住内部继续作画。
            match op {
                EditOp::AnnotateShape {
                    shape: AnnotationShape::Ellipse,
                    thickness,
                    fill,
                    ..
                } => {
                    let radius = (w * 0.5, h * 0.5);
                    let distance =
                        ((px - x - radius.0) / radius.0).hypot((py - y - radius.1) / radius.1);
                    let reach = (*thickness as f32 + tolerance) / radius.0.min(radius.1);
                    distance <= 1.0 + reach && (fill.is_some() || distance >= 1.0 - reach)
                }
                EditOp::AnnotateShape {
                    shape: AnnotationShape::Rectangle,
                    thickness,
                    fill,
                    ..
                } => {
                    let inner = *thickness as f32 + tolerance;
                    fill.is_some()
                        || !(px > x + inner
                            && py > y + inner
                            && px < x + w - inner
                            && py < y + h - inner)
                }
                _ => true,
            }
        }
    }
}

fn hollow_shape_contains(op: &EditOp, (x, y): (f32, f32)) -> bool {
    let EditOp::AnnotateShape {
        rect,
        shape,
        fill: None,
        ..
    } = op
    else {
        return false;
    };
    let (left, top) = (rect.x as f32, rect.y as f32);
    let (width, height) = (rect.width as f32, rect.height as f32);
    match shape {
        AnnotationShape::Rectangle => {
            x >= left && x <= left + width && y >= top && y <= top + height
        }
        AnnotationShape::Ellipse => {
            ((x - left) / width * 2.0 - 1.0).hypot((y - top) / height * 2.0 - 1.0) <= 1.0
        }
        _ => false,
    }
}

impl Viewer {
    pub(crate) fn enter_edit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditMode::Edit {
            return;
        }
        let path = self.path.clone();
        self.rotate_section_open = false;
        self.straighten_section_open = false;
        self.resize_section_open = false;
        self.ai_expand_open = false;
        self.edit_texture_generation = self.edit_texture_generation.wrapping_add(1);
        let generation = self.edit_texture_generation;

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
                if viewer.mode != EditMode::Edit || viewer.edit_texture_generation != generation {
                    return;
                }
                viewer.edit_loading = false;
                match decoded {
                    Ok(rgba) => {
                        viewer.editor = Some(EditSession::new(rgba));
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
        self.edit_texture_generation = self.edit_texture_generation.wrapping_add(1);
        let generation = self.edit_texture_generation;
        editor.preview_pixels = None;
        editor.mosaic_preview_rendered = 0;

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
                if viewer.edit_texture_generation != generation {
                    return;
                }
                match prepared {
                    Ok(rgba) => {
                        let texture = Arc::new(crate::render_image_from_rgba(rgba.clone()));
                        if let Some(previous) = editor.texture.replace(texture) {
                            cx.drop_image(previous, None);
                        }
                        editor.preview_pixels = Some(rgba);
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

    fn prepare_annotation_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (width, height) = self.edit_canvas_size();
        let viewport = (width.max(1.0) as u32, height.max(1.0) as u32);
        let generation = self.edit_texture_generation;
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let target = editor.selected_annotation;
        if editor.annotation_preview.as_ref().is_some_and(|preview| {
            target == Some(preview.index) && preview.generation == generation
        }) {
            return;
        }
        if let Some(textures) = editor.annotation_preview.take().and_then(|preview| preview.textures) {
            let _ = window.drop_image(textures.background);
            let _ = window.drop_image(textures.object);
        }
        let Some(index) = target else {
            return;
        };
        let Some(op) = editor.doc.annotation(index).cloned() else {
            return;
        };
        let Some(background) = editor.doc.annotation_background(index) else {
            return;
        };
        editor.annotation_preview = Some(AnnotationPreview {
            index,
            generation,
            textures: None,
            show_until_refresh: false,
        });
        cx.spawn(async move |this, cx| {
            let textures = cx
                .background_executor()
                .spawn(async move {
                    let (x, y, w, h) = annotation_bounds(&op)?;
                    // Include antialiasing and strokes that meet the edge of the object.
                    let origin = (x.floor() as i32 - 2, y.floor() as i32 - 2);
                    let dimensions = (
                        ((x + w).ceil() as i32 + 2 - origin.0) as u32,
                        ((y + h).ceil() as i32 + 2 - origin.1) as u32,
                    );
                    let mut op = op;
                    op.translate_annotation((-origin.0, -origin.1));
                    let object = op.render_annotation(dimensions.0, dimensions.1).ok()?;
                    let object = resize::fit_to_viewport(object, viewport).ok()?;
                    let background = resize::fit_to_viewport(background().ok()?, viewport).ok()?;
                    Some(AnnotationTextures {
                        background: Arc::new(crate::render_image_from_rgba(background)),
                        object: Arc::new(crate::render_image_from_rgba(object)),
                        origin,
                        dimensions,
                    })
                })
                .await;
            this.update(cx, |viewer, cx| {
                let Some(editor) = viewer.editor.as_mut() else {
                    return;
                };
                let Some(preview) = editor.annotation_preview.as_mut() else {
                    return;
                };
                if viewer.edit_texture_generation == generation
                    && editor.selected_annotation == Some(index)
                    && preview.index == index
                    && preview.generation == generation
                {
                    preview.textures = textures;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn edit_inspector_width(&self) -> Option<f32> {
        self.editor
            .as_ref()
            .filter(|editor| editor.inspector_open)?;
        Some(INSPECTOR_W.min((self.viewport.0 * 0.53).max(150.0)))
    }

    fn crop_controls_active(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.tool == EditTool::Adjust)
            && !self.rotate_section_open
            && !self.straighten_section_open
            && !self.resize_section_open
            && !self.ai_expand_open
    }

    fn edit_canvas_size(&self) -> (f32, f32) {
        let inspector = RAIL_W
            + self
                .edit_inspector_width()
                .map_or(0.0, |width| width + CARD_MARGIN * 2.0);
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
        if std::env::var_os("MIRA_DEBUG").is_some() {
            eprintln!("EDIT-SELECT-TOOL {tool:?}");
        }
        self.commit_editor_inputs(cx);
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.tool != tool {
            editor.tool = tool;
            editor.crop = None;
            editor.crop_drag = None;
            editor.crop_input = None;
            editor.mosaic_input = None;
            editor.text_edit = None;
            editor.clear_gestures();
            editor.selected_annotation = None;
        }
        editor.inspector_open = true;
        editor.pan_canvas = false;
        self.slider_drag = None;
        if tool == EditTool::Tone {
            editor.sync_tone_fields();
            editor.prepare_filter_thumbnails();
        }
        if tool == EditTool::Adjust && editor.crop.is_none() {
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
        if !self.crop_controls_active() {
            return;
        }
        self.commit_crop_input(None, cx);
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
                self.rotate_free_op_index = None;
                self.rotate_angle = 0;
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
        let dimensions = editor.doc.dimensions();
        let count = editor.doc.op_count();
        match editor.doc.apply(op) {
            Ok(()) if count != editor.doc.op_count() => {
                self.rotate_free_op_index = None;
                self.rotate_angle = 0;
                for image in editor.filter_thumbnails.drain(..) {
                    cx.drop_image(image, None);
                }
                editor.clear_gestures();
                if dimensions != editor.doc.dimensions() {
                    editor.crop = None;
                    editor.crop_input = None;
                    editor.resize_input = None;
                    editor.selected_annotation = None;
                    editor.fit = true;
                    editor.sync_resize_fields();
                }
                self.toast = None;
                self.refresh_edit_texture(cx);
            }
            Ok(()) => {}
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    fn apply_tone_params(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let params = ToneParams {
            filter: editor.tone_filter as u8,
            strength: editor.tone_strength.min(100) as u8,
            brightness: editor.tone_brightness,
            contrast: editor.tone_contrast,
            saturation: editor.tone_saturation,
            temperature: editor.tone_temperature,
            tint: editor.tone_tint,
            opacity: editor.tone_opacity.min(100) as u8,
        };
        match editor.doc.apply_tone(params) {
            Ok(()) => self.refresh_edit_texture(cx),
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    fn set_tone_filter(&mut self, filter: usize, cx: &mut Context<Self>) {
        if filter >= BASIC_FILTERS.len() {
            return;
        }
        if filter == BASIC_FILTERS.len() - 1 {
            self.toast = Some("更多滤镜由服务端下发，当前不可用".to_owned());
            cx.notify();
            return;
        }
        if let Some(editor) = self.editor.as_mut() {
            if editor.tone_filter == filter {
                return;
            }
            editor.tone_filter = filter;
        }
        self.apply_tone_params(cx);
    }

    fn set_tone_field(&mut self, field: ToneField, value: i16, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let value = value.clamp(field.min(), field.max());
        let current = match field {
            ToneField::Strength => editor.tone_strength as i16,
            ToneField::Brightness => editor.tone_brightness,
            ToneField::Contrast => editor.tone_contrast,
            ToneField::Saturation => editor.tone_saturation,
            ToneField::Temperature => editor.tone_temperature,
            ToneField::Tint => editor.tone_tint,
            ToneField::Opacity => editor.tone_opacity as i16,
        };
        if current == value {
            return;
        }
        match field {
            ToneField::Strength => editor.tone_strength = value as u32,
            ToneField::Brightness => editor.tone_brightness = value,
            ToneField::Contrast => editor.tone_contrast = value,
            ToneField::Saturation => editor.tone_saturation = value,
            ToneField::Temperature => editor.tone_temperature = value,
            ToneField::Tint => editor.tone_tint = value,
            ToneField::Opacity => editor.tone_opacity = value as u32,
        }
        self.apply_tone_params(cx);
    }

    fn rotate_edit(&mut self, clockwise: bool, cx: &mut Context<Self>) {
        self.rotate_free_op_index = None;
        self.apply_edit_op(EditOp::Rotate90 { clockwise }, cx);
    }

    fn flip_edit(&mut self, horizontal: bool, cx: &mut Context<Self>) {
        self.rotate_free_op_index = None;
        self.apply_edit_op(
            if horizontal {
                EditOp::FlipHorizontal
            } else {
                EditOp::FlipVertical
            },
            cx,
        );
    }

    fn apply_rotate_angle(&mut self, angle: i16, cx: &mut Context<Self>) {
        if std::env::var_os("MIRA_DEBUG").is_some() {
            eprintln!("EDIT-ROTATE-ANGLE {angle}");
        }
        let angle = angle.clamp(-180, 180);
        if self.rotate_angle == angle {
            return;
        }
        self.rotate_angle = angle;
        let op = EditOp::RotateFree {
            angle_tenths: angle as i32 * 10,
        };
        let existing = self.rotate_free_op_index;
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let outcome = match existing {
            Some(index) => editor.doc.replace_op(index, op),
            None => editor.doc.apply(op),
        };
        match outcome {
            Ok(()) => {
                if existing.is_none() {
                    self.rotate_free_op_index = Some(editor.doc.op_count().saturating_sub(1));
                }
                editor.crop = None;
                editor.crop_drag = None;
                editor.crop_input = None;
                editor.mosaic_input = None;
                editor.text_edit = None;
                editor.annotate_rect = None;
                editor.annotate_drag = None;
                editor.annotate_points.clear();
                editor.selected_annotation = None;
                editor.mosaic_points.clear();
                self.refresh_edit_texture(cx);
            }
            Err(error) => {
                self.rotate_free_op_index = None;
                self.toast = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn set_crop_aspect(&mut self, aspect: CropAspect, cx: &mut Context<Self>) {
        self.activate_crop_controls(cx);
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
        self.activate_crop_controls(cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.crop_shape = shape;
        }
        cx.notify();
    }

    fn set_crop_tab(&mut self, tab: CropTab, cx: &mut Context<Self>) {
        self.commit_crop_input(None, cx);
        self.activate_crop_controls(cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.crop_tab = tab;
        }
        cx.notify();
    }

    fn select_crop_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        self.activate_crop_controls(cx);
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some((_, preset_size)) = CROP_PRESETS.get(index) else {
            return;
        };
        editor.crop_preset = index;
        let bounds = editor.dimensions();
        let size = if index == 1 {
            Some((bounds.0 as u32, bounds.1 as u32))
        } else {
            *preset_size
        };
        match size {
            None => {
                editor.crop_aspect = CropAspect::Free;
            }
            Some((width, height)) => {
                let ratio = width as f32 / height.max(1) as f32;
                editor.crop_aspect = CropAspect::Free;
                let width = (width as f32).min(bounds.0).min(bounds.1 * ratio);
                let height = width / ratio;
                editor.crop = Some(CropRectF {
                    x: (bounds.0 - width) * 0.5,
                    y: (bounds.1 - height) * 0.5,
                    width,
                    height,
                });
            }
        }
        editor.crop_drag = None;
        cx.notify();
    }

    fn cancel_crop(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.crop = None;
            editor.crop_drag = None;
            editor.crop_input = None;
        }
        cx.notify();
    }

    fn activate_crop_controls(&mut self, cx: &mut Context<Self>) {
        self.rotate_section_open = false;
        self.straighten_section_open = false;
        self.resize_section_open = false;
        self.ai_expand_open = false;
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.crop.is_none())
        {
            self.reset_crop(cx);
        }
    }

    fn reset_crop(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            let bounds = editor.dimensions();
            editor.crop = Some(CropRectF {
                x: 0.0,
                y: 0.0,
                width: bounds.0.max(1.0),
                height: bounds.1.max(1.0),
            });
            editor.crop_shape = CropShape::Rectangle;
            editor.crop_aspect = CropAspect::Free;
            editor.crop_preset = 0;
            editor.crop_drag = None;
        }
        cx.notify();
    }

    fn upload_asset(&mut self, watermark: bool, cx: &mut Context<Self>) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp", "gif", "ico"])
            .pick_file()
        else {
            return;
        };
        let source = match decode::decode(&path) {
            Ok(image) => image,
            Err(error) => {
                self.toast = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let op = {
            let Some(editor) = self.editor.as_ref() else {
                return;
            };
            let (doc_width, doc_height) = editor.doc.dimensions();
            let max_width = (doc_width / 3).max(1);
            let max_height = (doc_height / 3).max(1);
            let scale = (max_width as f32 / source.width() as f32)
                .min(max_height as f32 / source.height() as f32)
                .min(1.0);
            let width = ((source.width() as f32 * scale).round() as u32).max(1);
            let height = ((source.height() as f32 * scale).round() as u32).max(1);
            let scaled = image::imageops::resize(
                &source,
                width,
                height,
                image::imageops::FilterType::Lanczos3,
            );
            let x = (doc_width.saturating_sub(width)) / 2;
            let y = if watermark {
                doc_height.saturating_sub(height) * 2 / 3
            } else {
                doc_height.saturating_sub(height) / 2
            };
            EditOp::OverlayImage {
                x,
                y,
                pixels: Arc::new(scaled),
            }
        };
        self.apply_edit_op(op, cx);
    }

    fn select_watermark_template(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= WATERMARK_TEMPLATES.len() {
            return;
        }
        self.commit_watermark_input(None, cx);
        self.commit_watermark_number(None, cx);
        if index == 0 {
            self.upload_asset(true, cx);
            return;
        }
        if self.watermark_selected != Some(index) {
            self.watermark_selected = Some(index);
            self.watermark_font = 0;
            self.watermark_bold = index != 1;
            self.watermark_text = if index >= 5 {
                "严禁复制"
            } else {
                WATERMARK_TEMPLATES[index]
            }
            .to_owned();
            self.watermark_tile = index == 1;
            self.watermark_size = if index == 1 {
                32
            } else {
                self.editor.as_ref().map_or(32, |editor| {
                    (editor.doc.width().min(editor.doc.height()) / 9).clamp(4, 64)
                })
            };
            self.watermark_opacity = if index == 1 { 100 } else { 65 };
            self.watermark_angle = if index == 1 { -15 } else { 0 };
            self.watermark_spacing = 133;
            self.watermark_color = match index {
                0 | 1 => [128, 128, 128, 255],
                2..=5 => [186, 45, 49, 255],
                6 => [212, 109, 44, 255],
                7 => [28, 128, 90, 255],
                _ => [42, 89, 147, 255],
            };
        }
        self.apply_watermark(cx);
    }

    fn apply_watermark(&mut self, cx: &mut Context<Self>) {
        let op = {
            let Some(editor) = self.editor.as_ref() else {
                return;
            };
            let Some((_, font)) = editor.fonts.get(self.watermark_font).cloned() else {
                self.toast = Some("未找到可用的中文字体".to_owned());
                return;
            };
            EditOp::Watermark(mira_core::edit::WatermarkParams {
                text: self.watermark_text.clone(),
                font,
                font_index: 0,
                size: self.watermark_size,
                color: self.watermark_color,
                opacity: self.watermark_opacity as u8,
                angle_tenths: self.watermark_angle as i32 * 10,
                spacing: self.watermark_spacing,
                tile: self.watermark_tile,
                bold: self.watermark_bold,
                border: self
                    .watermark_selected
                    .and_then(|index| index.checked_sub(2))
                    .and_then(|index| STAMP_BORDERS.get(index))
                    .copied(),
            })
        };
        let existing = self.watermark_op_index;
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let outcome = match existing {
            Some(index) => editor.doc.replace_op(index, op),
            None => editor.doc.apply(op),
        };
        match outcome {
            Ok(()) => {
                if existing.is_none() {
                    self.watermark_op_index = Some(editor.doc.op_count().saturating_sub(1));
                }
                self.refresh_edit_texture(cx);
            }
            Err(error) => {
                self.watermark_op_index = None;
                self.toast = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn set_watermark_field(&mut self, field: WatermarkField, value: i16, cx: &mut Context<Self>) {
        match field {
            WatermarkField::Opacity => {
                let value = value.clamp(0, 100) as u32;
                if self.watermark_opacity == value {
                    return;
                }
                self.watermark_opacity = value;
            }
            WatermarkField::Angle => {
                let value = value.clamp(-180, 180);
                if self.watermark_angle == value {
                    return;
                }
                self.watermark_angle = value;
            }
            WatermarkField::Spacing => {
                let value = value.clamp(1, 300) as u32;
                if self.watermark_spacing == value {
                    return;
                }
                self.watermark_spacing = value;
            }
        }
        self.apply_watermark(cx);
    }

    fn begin_watermark_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_watermark_input(None, cx);
        let color = Hsla::from(rgb(Palette::for_window(window.appearance()).text));
        let input = cx.new(|cx| TextInput::new(self.watermark_text.clone(), color, cx));
        window.focus(&input.read(cx).focus_handle());
        self.watermark_input = Some(input);
        cx.notify();
    }

    fn commit_watermark_input(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(input) = self.watermark_input.take() else {
            return;
        };
        let text = input.read(cx).text().trim().to_owned();
        if text.is_empty() {
            self.toast = Some("水印文字不能为空".to_owned());
        } else {
            self.watermark_text = text;
            self.apply_watermark(cx);
        }
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    fn cancel_watermark_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watermark_input = None;
        window.focus(&self.focus);
        cx.notify();
    }

    fn begin_watermark_number(
        &mut self,
        field: WatermarkField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_watermark_input(None, cx);
        self.commit_watermark_number(None, cx);
        let value = match field {
            WatermarkField::Opacity => self.watermark_opacity as i32,
            WatermarkField::Angle => self.watermark_angle as i32,
            WatermarkField::Spacing => self.watermark_spacing as i32,
        };
        let color = Hsla::from(rgb(Palette::for_window(window.appearance()).text));
        let input = cx.new(|cx| TextInput::new(value.to_string(), color, cx));
        window.focus(&input.read(cx).focus_handle());
        self.watermark_number_input = Some((field, input));
        cx.notify();
    }

    fn commit_watermark_number(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some((field, input)) = self.watermark_number_input.take() else {
            return;
        };
        let raw = input.read(cx).text().trim().to_owned();
        match raw.parse::<i32>() {
            Ok(value) => self.set_watermark_field(
                field,
                value.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                cx,
            ),
            Err(_) => self.toast = Some("请输入有效的数字".to_owned()),
        }
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    fn cancel_watermark_number(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watermark_number_input = None;
        window.focus(&self.focus);
        cx.notify();
    }

    fn set_add_section(&mut self, section: AddSection, cx: &mut Context<Self>) {
        if self.watermark_input.is_some() {
            self.commit_watermark_input(None, cx);
        }
        if self.watermark_number_input.is_some() {
            self.commit_watermark_number(None, cx);
        }
        self.commit_annotation_text(None, cx);
        self.commit_mosaic_input(None, cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.add_open = editor.add_section != section || !editor.add_open;
            editor.add_section = section;
            editor.clear_gestures();
            editor.selected_annotation = None;
        }
        cx.notify();
    }

    fn open_add_section(&mut self, section: AddSection, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.add_section = section;
            editor.add_open = true;
            editor.clear_gestures();
            editor.selected_annotation = None;
        }
        cx.notify();
    }

    fn set_annotate_kind(&mut self, kind: AnnotateKind, cx: &mut Context<Self>) {
        self.commit_annotation_text(None, cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_kind = kind;
            editor.selected_annotation = None;
            editor.clear_gestures();
        }
        cx.notify();
    }

    fn set_mosaic_size(&mut self, size: u32, cx: &mut Context<Self>) {
        self.commit_mosaic_input(None, cx);
        if let Some(editor) = self.editor.as_mut() {
            let size = size.clamp(1, MAX_MOSAIC_RADIUS);
            if editor.mosaic_size != size {
                editor.mosaic_size = size;
                cx.notify();
            }
        }
    }

    fn begin_mosaic_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_mosaic_input(None, cx);
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let color = Hsla::from(rgb(Palette::for_window(window.appearance()).text));
        let input = cx.new(|cx| TextInput::new(editor.mosaic_size.to_string(), color, cx));
        window.focus(&input.read(cx).focus_handle());
        if let Some(editor) = self.editor.as_mut() {
            editor.mosaic_input = Some(input);
        }
        cx.notify();
    }

    fn commit_mosaic_input(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(input) = editor.mosaic_input.take() else {
            return;
        };
        let text = input.read(cx).text().trim().to_owned();
        match text.parse::<u32>() {
            Ok(value) if (1..=MAX_MOSAIC_RADIUS).contains(&value) => {
                editor.mosaic_size = value;
            }
            Ok(_) => {
                self.toast = Some(format!("画笔大小需要在 1–{MAX_MOSAIC_RADIUS} 之间"));
            }
            Err(_) => {
                self.toast = Some("请输入有效的画笔大小".to_owned());
            }
        }
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    fn cancel_mosaic_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.mosaic_input = None;
        }
        window.focus(&self.focus);
        cx.notify();
    }

    fn set_mosaic_mode(&mut self, mode: BrushMode, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.mosaic_mode = mode;
        }
        cx.notify();
    }

    fn set_mosaic_style(&mut self, style: usize, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.mosaic_style = style.min(MOSAIC_STYLES.len() - 1);
            editor.mosaic_block = MOSAIC_STYLES[editor.mosaic_style];
        }
        cx.notify();
    }

    fn set_annotate_color(&mut self, color: [u8; 4], cx: &mut Context<Self>) {
        self.update_annotation_style(|style| style.color = color, cx);
    }

    fn set_annotate_thickness(&mut self, thickness: u32, cx: &mut Context<Self>) {
        self.update_annotation_style(
            |style| style.thickness = thickness.clamp(1, MAX_ANNOTATION_THICKNESS),
            cx,
        );
    }

    fn set_annotate_fill(&mut self, fill: Option<[u8; 4]>, cx: &mut Context<Self>) {
        self.update_annotation_style(|style| style.fill = fill, cx);
    }

    fn set_annotate_dashed(&mut self, dashed: bool, cx: &mut Context<Self>) {
        self.update_annotation_style(|style| style.dashed = dashed, cx);
    }

    fn set_text_size(&mut self, size: u32, cx: &mut Context<Self>) {
        self.update_annotation_style(|style| style.text_size = size.clamp(12, 256), cx);
    }

    fn toggle_text_style(&mut self, index: usize, cx: &mut Context<Self>) {
        self.update_annotation_style(
            |style| {
                let value = match index {
                    0 => &mut style.text_style.bold,
                    1 => &mut style.text_style.italic,
                    2 => &mut style.text_style.underline,
                    _ => &mut style.text_style.strikethrough,
                };
                *value = !*value;
            },
            cx,
        );
    }

    fn update_annotation_style(
        &mut self,
        update: impl FnOnce(&mut AnnotateStyle),
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if let Some(edit) = editor.text_edit.as_mut() {
            update(&mut edit.style);
            cx.notify();
            return;
        }
        let mut style = editor.annotation_style();
        update(&mut style);
        let Some((index, op)) = editor
            .selected_annotation
            .zip(editor.selected_annotation().cloned())
        else {
            editor.annotate_styles[editor.annotate_kind as usize] = style;
            cx.notify();
            return;
        };
        let AnnotateStyle {
            color,
            thickness,
            fill,
            dashed,
            arrow_ends,
            marker_size,
            text_size,
            text_style,
            text_font,
        } = style;
        let next = match op {
            EditOp::AnnotateShape { rect, shape, .. } => EditOp::AnnotateShape {
                rect: resize_annotation_marker(rect, marker_size, editor.doc.dimensions()),
                shape,
                color,
                thickness,
                fill,
                dashed,
            },
            EditOp::AnnotateLine {
                start, end, ..
            } => EditOp::AnnotateLine {
                start,
                end,
                ends: arrow_ends,
                color,
                thickness,
                dashed,
            },
            EditOp::AnnotationNumber { rect, number, .. } => EditOp::AnnotationNumber {
                rect: resize_annotation_marker(rect, marker_size, editor.doc.dimensions()),
                number,
                color,
                thickness,
            },
            EditOp::AnnotateStroke { points, .. } => EditOp::AnnotateStroke {
                points,
                color,
                thickness,
            },
            EditOp::Text {
                text,
                font,
                font_index,
                x,
                y,
                angle_tenths,
                opacity,
                ..
            } => {
                let new_font = text_font.and_then(|index| editor.fonts.get(index));
                let (font, font_index) = match new_font {
                    Some((_, data)) if !Arc::ptr_eq(&font, data) => (data.clone(), 0),
                    _ => (font, font_index),
                };
                EditOp::Text {
                    text,
                    font,
                    font_index,
                    x,
                    y,
                    size: text_size,
                    color,
                    angle_tenths,
                    opacity,
                    style: text_style,
                }
            }
            _ => return,
        };
        match editor.doc.update_annotation(index, next) {
            Ok(()) => {
                self.refresh_edit_texture(cx);
                cx.notify();
            }
            Err(error) => {
                self.toast = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn move_selected_annotation(&mut self, (dx, dy): (i32, i32), cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(index) = editor.selected_annotation else {
            return;
        };
        let Some(mut op) = editor.doc.annotation(index).cloned() else {
            return;
        };
        let Some(bounds) = annotation_bounds(&op) else {
            return;
        };
        let limits = AnnotationMoveLimits::new(bounds, editor.dimensions());
        let (dx, dy) = limits.clamp((dx as f32, dy as f32));
        let (dx, dy) = (dx as i32, dy as i32);
        if (dx, dy) == (0, 0) || !op.translate_annotation((dx, dy)) {
            return;
        }
        match editor.doc.update_annotation(index, op) {
            Ok(()) => {
                // Omitting the same object still produces the same background.
                if let Some(preview) = editor.annotation_preview.as_mut()
                    && preview.index == index
                    && preview.generation == self.edit_texture_generation
                    && let Some(textures) = preview.textures.as_mut()
                {
                    textures.origin.0 += dx;
                    textures.origin.1 += dy;
                    preview.generation = self.edit_texture_generation.wrapping_add(1);
                    preview.show_until_refresh = true;
                }
                self.refresh_edit_texture(cx);
            }
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    fn delete_selected_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(index) = editor.selected_annotation else {
            return;
        };
        match editor.doc.remove_op(index) {
            Ok(()) => {
                editor.selected_annotation = None;
                editor.clear_gestures();
                self.refresh_edit_texture(cx);
                self.toast = Some("已删除标注，可按 Ctrl+Z 撤销".to_owned());
            }
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    fn annotation_context_menu(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_exit_prompt.is_some()
            || !self.editor.as_ref().is_some_and(EditSession::annotations_active)
        {
            return;
        }
        let Some(geom) = self.edit_geom() else {
            return;
        };
        let point = (f32::from(event.position.x), f32::from(event.position.y));
        if !geom.contains_canvas(point) {
            return;
        }
        self.commit_annotation_text(Some(window), cx);
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let hit = geom.screen_to_image(point).and_then(|image_point| {
            let tolerance = 5.0 / geom.scale.max(0.05);
            editor.annotation_at(image_point, tolerance)
        });
        if let Some(hit) = hit {
            self.select_annotation(hit.index, cx);
            if let Some(editor) = self.editor.as_mut() {
                editor.annotation_menu = Some(point);
            }
            window.focus(&self.focus);
            cx.notify();
        }
    }

    fn apply_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let dimensions = editor.doc.dimensions();
        let AnnotateStyle { color, thickness, dashed, fill, arrow_ends, .. } = editor.new_annotation_style();
        let kind = editor.annotate_kind;
        let op = match kind {
            AnnotateKind::Brush => {
                let points = pixel_points(&std::mem::take(&mut editor.annotate_points), dimensions);
                if points.is_empty() {
                    return;
                }
                EditOp::AnnotateStroke {
                    points,
                    color,
                    thickness,
                }
            }
            AnnotateKind::Line | AnnotateKind::Arrow => {
                let start = editor.annotate_drag.take();
                let end = editor.annotate_end.take();
                editor.annotate_rect = None;
                let (Some(start), Some(end)) = (start, end) else {
                    return;
                };
                if (end.0 - start.0).hypot(end.1 - start.1) * editor.view.scale
                    < ANNOTATION_DRAG_THRESHOLD
                {
                    return;
                }
                let (start, end) = (pixel_point(start, dimensions), pixel_point(end, dimensions));
                if start == end {
                    return;
                }
                EditOp::AnnotateLine {
                    start,
                    end,
                    ends: if kind == AnnotateKind::Arrow { arrow_ends } else { ArrowEnds::None },
                    color,
                    thickness,
                    dashed,
                }
            }
            _ => {
                editor.annotate_drag = None;
                editor.annotate_end = None;
                let Some(selection) = editor.annotate_rect.take() else {
                    return;
                };
                if !kind.is_point_tool()
                    && (selection.is_tiny()
                        || selection.width.hypot(selection.height) * editor.view.scale
                            < ANNOTATION_DRAG_THRESHOLD)
                {
                    return;
                }
                let Some(shape) = kind.shape() else { return };
                let Some(rect) = CropRect::from_f32(
                    selection.x,
                    selection.y,
                    selection.width,
                    selection.height,
                    dimensions,
                ) else {
                    return;
                };
                if kind == AnnotateKind::Number {
                    let number = editor
                        .doc
                        .ops()
                        .iter()
                        .filter(|op| matches!(op, EditOp::AnnotationNumber { .. }))
                        .count() as u32
                        + 1;
                    EditOp::AnnotationNumber {
                        rect,
                        number,
                        color,
                        thickness,
                    }
                } else {
                    EditOp::AnnotateShape {
                        rect,
                        shape,
                        color,
                        thickness,
                        fill,
                        dashed,
                    }
                }
            }
        };
        self.add_annotation(op, cx);
    }

    fn add_annotation(&mut self, op: EditOp, cx: &mut Context<Self>) {
        let Some(index) = self.editor.as_ref().map(|editor| editor.doc.op_count()) else {
            return;
        };
        self.apply_edit_op(op, cx);
        if self.editor.as_ref().is_some_and(|editor| editor.doc.annotation(index).is_some()) {
            self.select_annotation(index, cx);
        }
    }

    fn apply_mosaic(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let points = std::mem::take(&mut editor.mosaic_points);
        editor.mosaic_clear_preview = None;
        let points = pixel_points(&points, editor.doc.dimensions());
        if points.is_empty() {
            return;
        }
        let radius = editor.mosaic_radius();
        let op = if editor.mosaic_mode == BrushMode::Erase {
            EditOp::MosaicErase { points, radius }
        } else {
            EditOp::MosaicBrush {
                points,
                radius,
                block: editor.mosaic_block,
            }
        };
        self.apply_edit_op(op, cx);
    }

    fn apply_local_repair(&mut self, cx: &mut Context<Self>) {
        use mira_core::edit::RepairRegion;
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let path = std::mem::take(&mut editor.mosaic_points);
        let rect = editor.annotate_rect.take();
        editor.annotate_drag = None;
        editor.annotate_end = None;
        let mut points = pixel_points(&path, editor.doc.dimensions());
        if points.is_empty() {
            return;
        }
        let radius = editor.repair_size.div_ceil(2);
        if editor.repair_eraser {
            self.apply_edit_op(EditOp::RestoreRepair { points, radius }, cx);
            return;
        }
        let region = match editor.repair_mode {
            1 | 2 => {
                let Some(rect) = rect.filter(|rect| !rect.is_tiny()) else {
                    return;
                };
                let Some(rect) = CropRect::from_f32(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    editor.doc.dimensions(),
                ) else {
                    return;
                };
                if editor.repair_mode == 1 {
                    RepairRegion::Rectangle(rect)
                } else {
                    RepairRegion::Ellipse(rect)
                }
            }
            3 => {
                points.truncate(1);
                RepairRegion::Brush { points, radius }
            }
            _ => RepairRegion::Brush { points, radius },
        };
        self.apply_edit_op(EditOp::LocalRepair(region), cx);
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
            editor.straighten_angle = (editor.straighten_angle + delta).clamp(
                -(MAX_STRAIGHTEN_TENTHS as f32 / 10.0),
                MAX_STRAIGHTEN_TENTHS as f32 / 10.0,
            );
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

    fn begin_crop_input(
        &mut self,
        field: CropField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_resize_input(None, cx);
        self.commit_crop_input(None, cx);
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        if editor.crop_input.as_ref().map(|state| state.field) == Some(field) {
            return;
        }
        let (width, height) = editor
            .crop
            .map(|rect| (rect.width.round() as u32, rect.height.round() as u32))
            .unwrap_or((editor.doc.width(), editor.doc.height()));
        let value = match field {
            CropField::Width => width,
            CropField::Height => height,
        };
        let color = Hsla::from(rgb(Palette::for_window(window.appearance()).text));
        let initial = editor.crop_unit.format(value);
        let input = cx.new(|cx| TextInput::new(initial, color, cx));
        window.focus(&input.read(cx).focus_handle());
        if let Some(editor) = self.editor.as_mut() {
            editor.crop_input = Some(CropInput { field, input });
        }
        cx.notify();
    }

    fn commit_crop_input(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(state) = editor.crop_input.take() else {
            return;
        };
        let text = state.input.read(cx).text().trim().to_owned();
        let Some(value) = editor.crop_unit.parse(&text) else {
            self.toast = Some("请输入有效的裁剪尺寸".to_owned());
            if let Some(window) = window {
                window.focus(&self.focus);
            }
            cx.notify();
            return;
        };
        let (doc_width, doc_height) = editor.doc.dimensions();
        let mut crop = editor.crop.unwrap_or(CropRectF {
            x: 0.0,
            y: 0.0,
            width: doc_width as f32,
            height: doc_height as f32,
        });
        let ratio = crop.width.max(1.0) / crop.height.max(1.0);
        match state.field {
            CropField::Width => {
                crop.width = value.min(doc_width as u32) as f32;
                if editor.crop_lock {
                    crop.width = crop.width.min(doc_height as f32 * ratio);
                    crop.height = (crop.width / ratio).max(1.0);
                }
            }
            CropField::Height => {
                crop.height = value.min(doc_height as u32) as f32;
                if editor.crop_lock {
                    crop.height = crop.height.min(doc_width as f32 / ratio);
                    crop.width = (crop.height * ratio).max(1.0);
                }
            }
        }
        crop.x = crop.x.clamp(0.0, (doc_width as f32 - crop.width).max(0.0));
        crop.y = crop.y.clamp(0.0, (doc_height as f32 - crop.height).max(0.0));
        editor.crop = Some(crop);
        editor.crop_preset = 0;
        editor.crop_drag = None;
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    fn cancel_crop_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.crop_input.take().is_some() {
            window.focus(&self.focus);
            cx.notify();
        }
    }

    fn set_crop_lock(&mut self, locked: bool, cx: &mut Context<Self>) {
        self.commit_crop_input(None, cx);
        if let Some(editor) = self.editor.as_mut() {
            editor.crop_lock = locked;
        }
        cx.notify();
    }

    fn begin_annotation_text(
        &mut self,
        anchor: (f32, f32),
        initial_width: f32,
        existing: Option<(usize, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (target, text) =
            existing.map_or((None, String::new()), |(index, text)| (Some(index), text));
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let style = if target.is_some() {
            editor.annotation_style()
        } else {
            editor.new_annotation_style()
        };
        let input = cx.new(|cx| TextInput::inline(text, cx));
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        window.focus(&input.read(cx).focus_handle());
        window.prevent_default();
        editor.clear_gestures();
        editor.selected_annotation = target;
        editor.text_edit = Some(TextEdit { input, anchor, initial_width, target, style });
        cx.notify();
    }

    fn edit_selected_annotation_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let Some(index) = editor.selected_annotation else {
            return;
        };
        let Some(EditOp::Text { text, x, y, .. }) = editor.doc.annotation(index) else {
            return;
        };
        self.begin_annotation_text(
            (*x as f32, *y as f32),
            0.0,
            Some((index, text.clone())),
            window,
            cx,
        );
    }

    fn commit_annotation_text(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(state) = editor.text_edit.take() else {
            return;
        };
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        let text = state.input.read(cx).text().to_owned();
        if text.trim().is_empty() {
            if state.target.is_some() && state.target == editor.selected_annotation {
                self.delete_selected_annotation(cx);
            }
            cx.notify();
            return;
        }
        let draft = state.style;
        let draft_font = draft.text_font.and_then(|index| editor.fonts.get(index));
        if let Some(index) = state.target {
            if let Some(mut op) = editor.doc.annotation(index).cloned()
                && let EditOp::Text { text: content, font, font_index, size, color, style, .. } = &mut op
            {
                *content = text;
                *size = draft.text_size;
                *color = draft.color;
                *style = draft.text_style;
                if let Some((_, data)) = draft_font
                    && !Arc::ptr_eq(font, data)
                {
                    *font = data.clone();
                    *font_index = 0;
                }
                match editor.doc.update_annotation(index, op) {
                    Ok(()) => self.refresh_edit_texture(cx),
                    Err(error) => self.toast = Some(error.to_string()),
                }
            }
            cx.notify();
            return;
        }
        let Some((_, font)) = draft_font.cloned() else {
            self.toast = Some("未找到可用的中文字体".to_owned());
            cx.notify();
            return;
        };
        let (x, y) = pixel_point(state.anchor, editor.doc.dimensions());
        editor.annotate_styles[AnnotateKind::Text as usize] = draft;
        self.add_annotation(
            EditOp::Text {
                text,
                font,
                font_index: 0,
                x: x as i32,
                y: y as i32,
                size: draft.text_size,
                color: draft.color,
                angle_tenths: 0,
                opacity: 100,
                style: draft.text_style,
            },
            cx,
        );
    }

    fn cancel_annotation_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.text_edit.take().is_some() {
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

    fn set_resize_lock(&mut self, locked: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.resize_lock = locked;
        }
        cx.notify();
    }

    fn apply_resize(&mut self, cx: &mut Context<Self>) {
        self.commit_resize_input(None, cx);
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
        self.watermark_op_index = None;
        self.rotate_free_op_index = None;
        self.rotate_angle = 0;
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match editor.doc.undo() {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.crop_input = None;
                editor.mosaic_input = None;
                editor.text_edit = None;
                editor.clear_gestures();
                editor.selected_annotation = None;
                editor.resize_input = None;
                editor.fit = true;
                editor.sync_resize_fields();
                editor.sync_tone_fields();
                self.refresh_edit_texture(cx);
            }
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    fn redo_edit(&mut self, cx: &mut Context<Self>) {
        self.watermark_op_index = None;
        self.rotate_free_op_index = None;
        self.rotate_angle = 0;
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match editor.doc.redo() {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.crop_input = None;
                editor.mosaic_input = None;
                editor.text_edit = None;
                editor.clear_gestures();
                editor.selected_annotation = None;
                editor.resize_input = None;
                editor.fit = true;
                editor.sync_resize_fields();
                editor.sync_tone_fields();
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
        self.commit_editor_inputs(cx);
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
        let reload = reload || self.editor.as_ref().is_some_and(|editor| editor.saved);
        self.mode = EditMode::View;
        if let Some(mut editor) = self.editor.take() {
            if let Some(textures) = editor.annotation_preview.take().and_then(|preview| preview.textures) {
                cx.drop_image(textures.background, Some(window));
                cx.drop_image(textures.object, Some(window));
            }
            for image in editor
                .texture
                .take()
                .into_iter()
                .chain(editor.mosaic_preview_texture.take())
                .chain(editor.filter_thumbnails)
            {
                cx.drop_image(image, Some(window));
            }
        }
        self.watermark_op_index = None;
        self.watermark_selected = None;
        self.slider_drag = None;
        self.watermark_input = None;
        self.watermark_number_input = None;
        self.rotate_free_op_index = None;
        self.rotate_angle = 0;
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

    fn commit_editor_inputs(&mut self, cx: &mut Context<Self>) {
        self.commit_annotation_text(None, cx);
        self.commit_watermark_input(None, cx);
        self.commit_watermark_number(None, cx);
        self.commit_crop_input(None, cx);
        self.commit_mosaic_input(None, cx);
        self.commit_resize_input(None, cx);
        self.commit_straighten_input(None, cx);
    }

    fn save_editor(&mut self, save_as: bool, cx: &mut Context<Self>) -> bool {
        self.commit_editor_inputs(cx);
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
                    editor.sync_tone_fields();
                    self.rotate_free_op_index = None;
                    self.rotate_angle = 0;
                }
                if path_changed {
                    self.path = target.clone();
                    self.list = mira_core::scan::siblings(&target).unwrap_or_default();
                    self.index = self
                        .list
                        .iter()
                        .position(|candidate| candidate == &target)
                        .unwrap_or_else(|| {
                            self.list.push(target.clone());
                            self.list.len() - 1
                        });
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_exit_prompt.is_some() {
            return;
        }
        let point = (f32::from(event.position.x), f32::from(event.position.y));
        let Some(geom) = self.edit_geom() else {
            return;
        };
        if !geom.contains_canvas(point) {
            return;
        }
        if self.editor.as_ref().is_some_and(|editor| editor.pan_canvas) || event.modifiers.alt {
            self.drag_last = Some(point);
            cx.notify();
            return;
        }
        let text_was_editing = self.editor.as_ref().is_some_and(|editor| editor.text_edit.is_some());
        if text_was_editing {
            self.commit_annotation_text(Some(window), cx);
        }
        let Some(image_point) = geom.screen_to_image(point) else {
            if let Some(editor) = self.editor.as_mut() {
                if editor.annotations_active() && !text_was_editing {
                    editor.selected_annotation = None;
                    cx.notify();
                }
            }
            self.drag_last = Some(point);
            return;
        };
        if let Some(editor) = self.editor.as_mut() {
            if editor.annotations_active() {
                let tolerance = 5.0 / geom.scale.max(0.05);
                let hit = editor.annotation_at(image_point, tolerance);
                if let Some(hit) = hit.as_ref().filter(|hit| {
                    !hit.interior
                        || editor.selected_annotation == Some(hit.index)
                        || editor.annotate_kind == AnnotateKind::Text
                        || text_was_editing
                }) {
                    let index = hit.index;
                    let edit_text = event.click_count >= 2
                        && matches!(editor.doc.annotation(index), Some(EditOp::Text { .. }));
                    self.select_annotation(index, cx);
                    if edit_text {
                        self.edit_selected_annotation_text(window, cx);
                        return;
                    }
                    if let Some(editor) = self.editor.as_mut() {
                        editor.begin_annotation_move(image_point);
                    }
                    return;
                }
                if text_was_editing {
                    return;
                }
                editor.annotation_pick = hit.map(|hit| (hit.index, point));
                editor.selected_annotation = None;
            }
        }
        let annotation_text = self.editor.as_ref().is_some_and(|editor| {
            editor.annotations_active() && editor.annotate_kind == AnnotateKind::Text
        });
        if annotation_text {
            if let Some(editor) = self.editor.as_mut() {
                editor.annotate_drag = Some(image_point);
                editor.annotate_rect = None;
                cx.notify();
            }
            return;
        }
        let crop_active = self.crop_controls_active();
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.tool == EditTool::Erase {
            editor.mosaic_points.clear();
            editor.mosaic_points.push(image_point);
            editor.mosaic_hover = Some(image_point);
            if !editor.repair_eraser && matches!(editor.repair_mode, 1 | 2) {
                editor.annotate_drag = Some(image_point);
            }
            self.toast = None;
            cx.notify();
            return;
        }
        if editor.tool == EditTool::Add && editor.add_open {
            match editor.add_section {
                AddSection::Annotate => {
                    let kind = editor.annotate_kind;
                    if kind == AnnotateKind::Brush {
                        editor.annotate_points.clear();
                        editor.annotate_points.push(image_point);
                        editor.annotate_drag = None;
                        editor.annotate_rect = None;
                    } else if kind.is_point_tool() {
                        let size = editor.new_annotation_style().marker_size
                            .map_or(32.0 / geom.scale, |size| size as f32);
                        editor.annotate_rect = Some(annotation_marker_rect(
                            image_point, size, editor.dimensions(),
                        ));
                        editor.annotate_drag = None;
                    } else {
                        editor.annotate_drag = Some(image_point);
                        editor.annotate_end = Some(image_point);
                        editor.annotate_rect = None;
                    }
                    self.toast = None;
                    cx.notify();
                    return;
                }
                AddSection::Mosaic => {
                    editor.mosaic_points.clear();
                    editor.mosaic_points.push(image_point);
                    editor.mosaic_hover = Some(image_point);
                    editor.mosaic_clear_preview =
                        if editor.mosaic_mode == BrushMode::Erase && editor.doc.has_mosaic() {
                            editor.preview_pixels.as_ref().and_then(|preview| {
                                let original = editor.doc.without_mosaic().ok()?;
                                Some(if original.dimensions() == preview.dimensions() {
                                    original
                                } else {
                                    image::imageops::resize(
                                        &original,
                                        preview.width(),
                                        preview.height(),
                                        image::imageops::FilterType::Triangle,
                                    )
                                })
                            })
                        } else {
                            None
                        };
                    self.toast = None;
                    cx.notify();
                    return;
                }
                AddSection::Material | AddSection::Watermark => {
                    let hit = editor
                        .doc
                        .annotations()
                        .filter(|(_, op)| matches!(op, EditOp::OverlayImage { .. }))
                        .find(|(_, op)| annotation_hit(op, image_point, 0.0))
                        .map(|(index, _)| index);
                    editor.selected_annotation = hit;
                    if hit.is_some() {
                        editor.begin_annotation_move(image_point);
                        cx.notify();
                        return;
                    }
                }
            }
        }
        if !crop_active {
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
            } else if crop.contains(image_point) && !crop.is_full(editor.dimensions()) {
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

        if !self.edit_exit_prompt.is_some() {
            changed |= self.update_edit_pointer(
                now,
                geom,
                event.pressed_button == Some(MouseButton::Left),
            );
        }

        if changed {
            cx.notify();
        }
    }

    fn select_annotation(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        if editor.doc.annotation(index).is_none() {
            return;
        }
        editor.clear_gestures();
        editor.selected_annotation = Some(index);
        self.toast = None;
        cx.notify();
    }

    fn update_edit_pointer(&mut self, now: (f32, f32), geom: EditGeom, pressed: bool) -> bool {
        let mut changed = false;
        if let Some(editor) = self.editor.as_mut() {
            let current = geom.screen_to_image_clamped(now);
            if editor.tool == EditTool::Erase
                || editor.tool == EditTool::Add
                    && editor.add_open
                    && editor.add_section == AddSection::Mosaic
            {
                let hover = if geom.contains_canvas(now) {
                    geom.screen_to_image(now)
                } else {
                    None
                };
                changed |= editor.mosaic_hover != hover;
                editor.mosaic_hover = hover;
            }
            if !pressed {
                if editor.annotate_drag.is_some()
                    || editor.annotate_rect.is_some()
                    || editor.annotation_pick.is_some()
                    || !editor.annotate_points.is_empty()
                    || !editor.mosaic_points.is_empty()
                    || editor.crop_drag.is_some()
                    || editor.annotation_move.is_some()
                    || self.drag_last.is_some()
                {
                    editor.clear_gestures();
                    self.drag_last = None;
                    changed = true;
                }
                return changed;
            }
            if let Some((_, anchor)) = editor.annotation_pick {
                if (now.0 - anchor.0).hypot(now.1 - anchor.1) >= ANNOTATION_DRAG_THRESHOLD {
                    editor.annotation_pick = None;
                }
            }
            let bounds = editor.dimensions();
            if let Some(movement) = editor.annotation_move.as_mut() {
                let delta = (current.0 - movement.anchor.0, current.1 - movement.anchor.1);
                movement.started |= delta.0.hypot(delta.1) * geom.scale >= ANNOTATION_DRAG_THRESHOLD;
                if !movement.started {
                    return changed;
                }
                let next = movement.limits.clamp(delta);
                changed |= movement.offset != next;
                movement.offset = next;
                return changed;
            }
            if let Some(start) = editor.annotate_drag {
                editor.annotate_end = Some(current);
                editor.annotate_rect = Some(CropRectF::from_points(start, current, bounds));
                changed = true;
            }
            for points in [&mut editor.annotate_points, &mut editor.mosaic_points] {
                if let Some(last) = points.last() {
                    if pixel_point(*last, editor.doc.dimensions())
                        != pixel_point(current, editor.doc.dimensions())
                    {
                        points.push(current);
                        changed = true;
                    }
                }
            }
            if let Some(drag) = editor.crop_drag {
                let current = geom.screen_to_image_clamped(now);
                let bounds = (editor.doc.width() as f32, editor.doc.height() as f32);
                let ratio = editor.crop_aspect.ratio(bounds).or_else(|| {
                    editor.crop_lock.then(|| {
                        drag.base
                            .map_or(bounds.0 / bounds.1, |rect| rect.width / rect.height)
                    })
                });
                let next = match drag.kind {
                    DragKind::New => {
                        if let Some(ratio) = ratio {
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
                        if let Some(ratio) = ratio {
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

        changed
    }

    pub(crate) fn on_edit_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_exit_prompt.is_some() {
            return;
        }
        if let Some(geom) = self.edit_geom() {
            let position = (f32::from(event.position.x), f32::from(event.position.y));
            self.update_edit_pointer(position, geom, true);
        }
        self.drag_last = None;
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        editor.crop_drag = None;
        if editor.crop.is_some_and(CropRectF::is_tiny) {
            editor.crop = None;
        }
        if let Some(movement) = editor.annotation_move.take() {
            let (dx, dy) = movement.offset;
            self.move_selected_annotation((dx.round() as i32, dy.round() as i32), cx);
            cx.notify();
            return;
        }
        if let Some((index, _)) = editor.annotation_pick.take() {
            self.select_annotation(index, cx);
            return;
        }
        if editor.annotations_active() && editor.annotate_kind == AnnotateKind::Text {
            if let Some(start) = editor.annotate_drag.take() {
                let rect = editor.annotate_rect.take().filter(|rect| {
                    rect.width * editor.view.scale >= ANNOTATION_DRAG_THRESHOLD
                });
                let (anchor, width) = rect.map_or((start, 0.0), |rect| ((rect.x, rect.y), rect.width));
                self.begin_annotation_text(anchor, width, None, window, cx);
            }
            return;
        }
        if editor.tool == EditTool::Erase {
            self.apply_local_repair(cx);
        } else if editor.tool == EditTool::Add && editor.add_open {
            match editor.add_section {
                AddSection::Annotate => self.apply_annotation(cx),
                AddSection::Mosaic => self.apply_mosaic(cx),
                _ => {}
            }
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
        if self.on_annotation_picker_key(event.keystroke.key.as_str(), cx) {
            return;
        }
        if event.keystroke.key == "escape"
            && self.editor.as_mut().is_some_and(|editor| editor.annotation_menu.take().is_some())
        {
            cx.notify();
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
        if self.watermark_input.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_watermark_input(window, cx),
                "enter" => self.commit_watermark_input(Some(window), cx),
                _ => {}
            }
            return;
        }
        if self.watermark_number_input.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_watermark_number(window, cx),
                "enter" => self.commit_watermark_number(Some(window), cx),
                _ => {}
            }
            return;
        }
        if self
            .editor
            .as_ref()
            .and_then(|editor| editor.mosaic_input.as_ref())
            .is_some()
        {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_mosaic_input(window, cx),
                "enter" => self.commit_mosaic_input(Some(window), cx),
                _ => {}
            }
            return;
        }
        if let Some(edit) = self
            .editor
            .as_ref()
            .and_then(|editor| editor.text_edit.as_ref())
        {
            match event.keystroke.key.as_str() {
                "escape" if !edit.input.read(cx).is_composing() => {
                    self.cancel_annotation_text(window, cx);
                }
                "enter" if !edit.input.read(cx).is_composing() => {
                    self.commit_annotation_text(Some(window), cx);
                }
                "s" if event.keystroke.modifiers.control => {
                    self.save_editor(event.keystroke.modifiers.shift, cx);
                }
                _ => {}
            }
            return;
        }
        if self
            .editor
            .as_ref()
            .and_then(|editor| editor.crop_input.as_ref())
            .is_some()
        {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_crop_input(window, cx),
                "enter" => self.commit_crop_input(Some(window), cx),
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
            "delete" | "backspace" => self.delete_selected_annotation(cx),
            "f2" => self.edit_selected_annotation_text(window, cx),
            "left" => self.move_selected_annotation((if shift { -10 } else { -1 }, 0), cx),
            "right" => self.move_selected_annotation((if shift { 10 } else { 1 }, 0), cx),
            "up" => self.move_selected_annotation((0, if shift { -10 } else { -1 }), cx),
            "down" => self.move_selected_annotation((0, if shift { 10 } else { 1 }), cx),
            "escape" => {
                let deselected = self
                    .editor
                    .as_mut()
                    .map(|editor| {
                        let had_selection = editor.selected_annotation.take().is_some();
                        if had_selection {
                            editor.clear_gestures();
                        }
                        had_selection
                    })
                    .unwrap_or(false);
                if deselected {
                    cx.notify();
                    return;
                }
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
            "space" => self.toggle_pan_canvas(cx),
            _ => {}
        }
    }

    fn toggle_pan_canvas(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.pan_canvas = !editor.pan_canvas;
            editor.clear_gestures();
            cx.notify();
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
        let input = self.watermark_input.as_ref()
            .or_else(|| self.watermark_number_input.as_ref().map(|(_, input)| input))
            .or_else(|| {
                let editor = self.editor.as_ref()?;
                editor.text_edit.as_ref().map(|state| &state.input)
                    .or(editor.mosaic_input.as_ref())
                    .or_else(|| editor.crop_input.as_ref().map(|state| &state.input))
                    .or_else(|| editor.resize_input.as_ref().map(|state| &state.input))
                    .or(editor.straighten_input.as_ref())
            });
        if let Some(input) = input {
            window.focus(&input.read(cx).focus_handle());
        } else {
            window.focus(&self.focus);
        }
        self.sync_edit_view();
        self.update_mosaic_preview(window);
        self.prepare_annotation_preview(window, cx);

        let editor_ready = self.editor.is_some();
        let canvas_layer = self.render_edit_canvas(palette, cx);
        let crop_layer = self.render_crop_overlay(palette);
        let annotate_layer = self.render_annotate_overlay(palette);
        let annotation_selection = self.render_annotation_selection(palette);
        let mosaic_layer = self.render_mosaic_overlay(palette);
        let annotation_bar = self.render_annotation_property_bar(palette, cx);
        let annotation_picker = self.render_annotation_picker(palette, cx);
        let annotation_menu = self.render_annotation_context_menu(palette, cx);
        let text_editor = self.render_annotation_text_editor(palette, cx);
        let crop_confirm = self.render_crop_confirm_bar(palette, cx);

        let root = div()
            .id("edit-root")
            .relative()
            .size_full()
            .bg(rgb(palette.bg))
            .track_focus(&self.focus)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    let hide_brush = this
                        .editor
                        .as_mut()
                        .is_some_and(|editor| editor.mosaic_hover.take().is_some());
                    if this.edge_hint.take().is_some() || hide_brush {
                        cx.notify();
                    }
                }
            }))
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(|this, event, window, cx| {
                if !this.editor.as_ref().is_some_and(|editor| editor.annotation_move.is_some()) {
                    this.on_mouse_move(event, window, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(canvas_layer)
            .children(crop_layer)
            .children(annotate_layer)
            .children(annotation_selection)
            .children(mosaic_layer)
            .children(annotation_bar)
            .children(text_editor)
            .children(crop_confirm)
            .children(self.render_edit_loading(palette))
            .child(self.render_edit_rail(palette, cx))
            .child(self.render_edit_global_bar(palette, window, cx))
            .child(self.render_edit_status_bar(palette, cx))
            .child(self.render_edit_tools_card(palette, cx))
            .children(annotation_picker)
            .children(annotation_menu)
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

    fn update_mosaic_preview(&mut self, window: &mut Window) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let active = editor.tool == EditTool::Add
            && editor.add_section == AddSection::Mosaic
            && editor.add_open
            && !editor.mosaic_points.is_empty()
            && editor.preview_pixels.is_some();
        let count = if active {
            editor.mosaic_points.len()
        } else {
            0
        };
        if count == editor.mosaic_preview_rendered
            && (count != 0 || editor.mosaic_preview_texture.is_none())
        {
            return;
        }
        editor.mosaic_preview_rendered = count;
        if let Some(previous) = editor.mosaic_preview_texture.take() {
            let _ = window.drop_image(previous);
        }
        if !active {
            return;
        }
        let Some(base) = editor.preview_pixels.as_ref() else {
            return;
        };
        let clear = editor.mosaic_clear_preview.as_ref();
        if editor.mosaic_mode == BrushMode::Erase && clear.is_none() {
            return;
        }
        let image = editor.dimensions();
        let ratio = base.width() as f32 / image.0;
        let points: Vec<_> = editor
            .mosaic_points
            .iter()
            .map(|&(x, y)| (x * ratio, y * base.height() as f32 / image.1))
            .collect();
        let points = pixel_points(&points, base.dimensions());
        let radius = ((editor.mosaic_radius() as f32 * ratio).round() as u32).max(1);
        let block = ((editor.mosaic_block as f32 * ratio).round() as u32).max(2);
        editor.mosaic_preview_texture =
            mira_core::edit::mosaic_preview(base, clear, &points, radius, block)
                .ok()
                .map(|rgba| Arc::new(crate::render_image_from_rgba(rgba)));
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
        let mut base = editor
            .mosaic_preview_texture
            .clone()
            .or_else(|| editor.texture.clone())
            .map(|texture| (texture, bounds));
        let mut overlay = None;
        if let Some(preview) = editor.annotation_preview.as_ref()
            && let Some(textures) = preview.textures.as_ref()
        {
            let editing_text = editor.text_edit.as_ref().and_then(|edit| edit.target)
                == Some(preview.index);
            let movement = editor.annotation_move.filter(|movement| movement.started);
            let moving = movement.is_some() || preview.show_until_refresh && editor.preview_pixels.is_none();
            if editing_text || moving {
                base = Some((textures.background.clone(), bounds));
            }
            if moving {
                let (dx, dy) = movement.map_or((0.0, 0.0), |movement| movement.offset);
                let (x, y) = textures.origin;
                let (w, h) = textures.dimensions;
                overlay = Some((
                    textures.object.clone(),
                    gpui::Bounds {
                        origin: bounds.origin
                            + point(px((x as f32 + dx) * view.scale), px((y as f32 + dy) * view.scale)),
                        size: size(px(w as f32 * view.scale), px(h as f32 * view.scale)),
                    },
                ));
            }
        }
        let paint = [base, overlay];
        let drag_view = cx.entity().downgrade();

        let mut layer = div()
            .absolute()
            .left(px(0.))
            .top(px(BAR_H))
            .w(px(canvas_w))
            .h(px(canvas_h))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Right, cx.listener(Self::annotation_context_menu))
            .cursor(
                if editor.annotation_move.is_some_and(|movement| movement.started) {
                    CursorStyle::ClosedHand
                } else if !editor.pan_canvas
                    && (editor.tool == EditTool::Erase
                        || self.crop_controls_active()
                        || editor.tool == EditTool::Add
                            && editor.add_open
                            && matches!(
                                editor.add_section,
                                AddSection::Annotate | AddSection::Mosaic
                            ))
                {
                    CursorStyle::Crosshair
                } else {
                    CursorStyle::OpenHand
                },
            )
            .child(
                canvas(
                    move |_bounds, _window, _cx| paint,
                    move |_bounds, state: [Option<PositionedTexture>; 2], window, _cx| {
                        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                            for (image, bounds) in state.into_iter().flatten() {
                                let _ = window.paint_image(bounds, gpui::Corners::default(), image, 0, false);
                            }
                        });
                        let drag_view = drag_view.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase == gpui::DispatchPhase::Capture {
                                drag_view.update(cx, |this, cx| {
                                    if this.editor.as_ref().is_some_and(|editor| editor.annotation_move.is_some()) {
                                        this.on_edit_mouse_move(event, window, cx);
                                    }
                                }).ok();
                            }
                        });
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
                .right(px(RAIL_W
                    + self
                        .edit_inspector_width()
                        .map_or(0.0, |width| width + CARD_MARGIN * 2.0)))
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
        let active = self
            .editor
            .as_ref()
            .map(|editor| editor.tool)
            .unwrap_or(EditTool::Add);
        let ready_editor = self.editor.is_some();

        let mut rail = div()
            .id("edit-rail-scroll")
            .overflow_y_scroll()
            .occlude()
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
            let is_active = tool == active;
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
                .flex_shrink_0()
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
                item = item
                    .tooltip(move |_, cx| cx.new(|_| EditTooltip(tool.label(), palette)).into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(editor) = this.editor.as_mut() {
                            if editor.tool == tool && editor.inspector_open {
                                editor.inspector_open = false;
                                cx.notify();
                                return;
                            }
                        }
                        this.select_tool(tool, cx);
                    }));
            }
            rail = rail.child(item);
        }
        rail.into_any_element()
    }

    /// 二级参数浮动卡：浮在画布上、紧贴一级竖轨左侧。
    fn render_edit_tools_card(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(width) = self.edit_inspector_width() else {
            return div().into_any_element();
        };
        let tool = self
            .editor
            .as_ref()
            .map(|editor| editor.tool)
            .unwrap_or(EditTool::Add);
        let max_h = (self.viewport.1 - BAR_H - CARD_MARGIN - STATUS_H).max(1.0);

        div()
            .absolute()
            .right(px(RAIL_W + CARD_MARGIN))
            .top(px(BAR_H + CARD_MARGIN))
            .w(px(width))
            .h(px(max_h))
            .occlude()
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
                            .child(tool.panel_title()),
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
            .unwrap_or(EditTool::Add);
        let body = match tool {
            EditTool::Add => self.render_add_inspector(palette, cx),
            EditTool::Adjust => self.render_adjust_inspector(palette, cx),
            EditTool::Ai => self.render_ai_inspector(palette, cx),
            EditTool::Text => self.render_text_inspector(palette, cx),
            EditTool::Cutout => self.render_cutout_inspector(palette, cx),
            EditTool::Erase => self.render_erase_inspector(palette, cx),
            EditTool::Clarity => self.render_clarity_inspector(palette, cx),
            EditTool::Tone => self.render_tone_inspector(palette, cx),
        };
        div()
            .id("edit-inspector-scroll")
            .flex_1()
            .overflow_y_scroll()
            .child(body)
            .into_any_element()
    }

    fn render_add_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let active = editor.add_section;
        let open = editor.add_open;
        let mut body = div().flex().flex_col().pt(px(2.)).pb(px(8.));
        for section in ADD_SECTIONS {
            let expanded = section == active && open;
            body = body.child(
                div()
                    .id(section.id())
                    .h(px(44.))
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.bg(tint(palette.text, 0.04)))
                    .child(
                        svg()
                            .path(icons::icon_path(section.icon()))
                            .size(px(16.))
                            .text_color(rgb(palette.text)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(palette.text))
                            .child(section.label()),
                    )
                    .child(disclosure_icon(expanded, 12., palette.muted))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_add_section(section, cx);
                    })),
            );
            if expanded {
                body = body.child(match section {
                    AddSection::Annotate => self.render_annotate_tools(palette, cx),
                    AddSection::Material => self.render_material_inspector(palette, cx),
                    AddSection::Watermark => self.render_watermark_inspector(palette, cx),
                    AddSection::Mosaic => self.render_mosaic_inspector(palette, cx),
                });
            }
        }
        body.into_any_element()
    }

    fn render_annotate_tools(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let active = editor.annotate_kind;
        let mut grid = div().flex().flex_wrap().gap(px(8.)).px(px(16.)).pb(px(16.));
        for kind in ANNOTATE_KINDS {
            let selected = kind == active;
            let mut cell = div()
                .id(kind.id())
                .w(px(56.))
                .h(px(48.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_1()
                .border_color(if selected {
                    rgb(palette.accent)
                } else {
                    rgb(palette.panel_border)
                })
                .bg(if selected {
                    tint(palette.accent, 0.10)
                } else {
                    tint(palette.text, 0.035)
                })
                .text_color(rgb(if selected {
                    palette.accent
                } else {
                    palette.text
                }))
                .cursor(CursorStyle::PointingHand)
                .tooltip(move |_, cx| cx.new(|_| EditTooltip(kind.label(), palette)).into())
                .flex_col()
                .gap(px(2.))
                .child(
                    svg()
                        .path(icons::icon_path(kind.icon()))
                        .size(px(20.))
                        .text_color(rgb(if selected {
                            palette.accent
                        } else {
                            palette.text
                        })),
                )
                .child(div().text_size(px(10.)).child(kind.label()));
            if !selected {
                cell = cell.hover(|style| style.border_color(rgb(palette.accent)));
            }
            grid = grid.child(cell.on_click(cx.listener(move |this, _, _, cx| {
                this.set_annotate_kind(kind, cx);
            })));
        }
        grid.into_any_element()
    }

    fn render_material_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap(px(12.)).px(px(16.)).pb(px(16.));
        body = body.child(
            div()
                .id("material-upload")
                .h(px(38.))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(palette.panel_border))
                .text_size(px(12.))
                .text_color(rgb(palette.text))
                .cursor(CursorStyle::PointingHand)
                .hover(|style| style.border_color(rgb(palette.accent)))
                .child(
                    svg()
                        .path(icons::icon_path("plus"))
                        .size(px(14.))
                        .text_color(rgb(palette.text)),
                )
                .child("上传图片")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.upload_asset(false, cx);
                })),
        );
        for title in ["图片", "图标", "边框"] {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(palette.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(palette.muted))
                            .child("暂无在线素材"),
                    ),
            );
        }
        body.into_any_element()
    }

    fn favorite_watermark(&mut self, cx: &mut Context<Self>) {
        self.commit_watermark_input(None, cx);
        self.commit_watermark_number(None, cx);
        let Some((font, _)) = self
            .editor
            .as_ref()
            .and_then(|editor| editor.fonts.get(self.watermark_font))
        else {
            return;
        };
        let favorite = crate::state::FavoriteWatermark {
            text: self.watermark_text.clone(),
            font: (*font).to_owned(),
            size: self.watermark_size,
            opacity: self.watermark_opacity,
            angle: self.watermark_angle,
            spacing: self.watermark_spacing,
            color: self.watermark_color,
            tile: self.watermark_tile,
            bold: self.watermark_bold,
        };
        match favorite.save() {
            Ok(()) => {
                self.watermark_favorite = Some(favorite);
                self.toast = Some("已收藏文本水印".to_owned());
            }
            Err(error) => self.toast = Some(format!("收藏失败：{error}")),
        }
        cx.notify();
    }

    fn insert_favorite_watermark(&mut self, cx: &mut Context<Self>) {
        self.commit_watermark_input(None, cx);
        self.commit_watermark_number(None, cx);
        let Some(favorite) = self.watermark_favorite.clone() else {
            return;
        };
        self.watermark_selected = Some(1);
        self.watermark_text = favorite.text;
        self.watermark_font = self
            .editor
            .as_ref()
            .and_then(|editor| {
                editor
                    .fonts
                    .iter()
                    .position(|(name, _)| *name == favorite.font)
            })
            .unwrap_or(0);
        self.watermark_size = favorite.size;
        self.watermark_opacity = favorite.opacity;
        self.watermark_angle = favorite.angle;
        self.watermark_spacing = favorite.spacing;
        self.watermark_color = favorite.color;
        self.watermark_tile = favorite.tile;
        self.watermark_bold = favorite.bold;
        self.apply_watermark(cx);
    }

    fn render_watermark_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.watermark_selected;
        let mut body = div().flex().flex_col().gap(px(10.)).px(px(16.)).pb(px(16.));
        let mut grid = div().flex().flex_wrap().gap(px(8.));
        for (index, label) in WATERMARK_TEMPLATES.iter().enumerate() {
            let active = selected == Some(index);
            let mut cell = div()
                .id(("watermark-template", index))
                .w(px(80.))
                .h(px(72.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(3.))
                .rounded(px(6.))
                .border_1()
                .border_color(if active {
                    rgb(palette.accent)
                } else {
                    rgb(palette.panel_border)
                })
                .bg(if active {
                    tint(palette.accent, 0.10)
                } else {
                    tint(palette.text, 0.03)
                })
                .text_size(px(11.))
                .text_color(rgb(if active {
                    palette.accent
                } else {
                    palette.text
                }))
                .cursor(CursorStyle::PointingHand);
            if index == 0 {
                cell = cell.child(
                    svg()
                        .path(icons::icon_path("plus"))
                        .size(px(20.))
                        .text_color(rgb(palette.faint)),
                );
            }
            cell = cell.child(*label);
            grid = grid.child(cell.on_click(cx.listener(move |this, _, _, cx| {
                this.select_watermark_template(index, cx);
            })));
        }
        body = body.child(grid);
        if self.watermark_favorite.is_some() {
            body = body.child(self.tool_choice(
                ("watermark-favorite", 0),
                "使用收藏水印",
                false,
                palette,
                cx.listener(|this, _, _, cx| this.insert_favorite_watermark(cx)),
            ));
        }
        if selected == Some(1) {
            body = body.child(self.render_watermark_text_params(palette, cx));
        }
        body.into_any_element()
    }

    fn render_watermark_text_params(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let text = self.watermark_text.clone();
        let size = self.watermark_size;
        let bold = self.watermark_bold;
        let tile = self.watermark_tile;
        let color = self.watermark_color;
        let input = self.watermark_input.clone();
        let font_label = self
            .editor
            .as_ref()
            .and_then(|editor| editor.fonts.get(self.watermark_font))
            .map_or("字体不可用", |(label, _)| *label);
        let sizes = [24u32, 32, 40, 48, 64, 80];
        let next_size = sizes
            .iter()
            .position(|value| *value == size)
            .map(|index| sizes[(index + 1) % sizes.len()])
            .unwrap_or(32);
        let colors = [
            [128u8, 128, 128, 255],
            [220, 60, 60, 255],
            [60, 100, 220, 255],
            [30, 30, 30, 255],
        ];
        let next_color = colors
            .iter()
            .position(|value| *value == color)
            .map(|index| colors[(index + 1) % colors.len()])
            .unwrap_or(colors[0]);
        let text_box = match input {
            Some(input) => div()
                .flex_1()
                .h(px(28.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(palette.accent))
                .text_size(px(11.))
                .child(input)
                .into_any_element(),
            None => div()
                .id("watermark-text-box")
                .flex_1()
                .h(px(28.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(palette.panel_border))
                .text_size(px(11.))
                .text_color(rgb(palette.text))
                .cursor(CursorStyle::PointingHand)
                .child(text)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.begin_watermark_input(window, cx);
                }))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(2.))
            .child(
                div()
                    .id("watermark-font")
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.))
                    .text_color(rgb(palette.text))
                    .cursor(CursorStyle::PointingHand)
                    .child(font_label)
                    .child(disclosure_icon(false, 8., palette.muted))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(editor) = this.editor.as_ref() {
                            if editor.fonts.len() > 1 {
                                this.watermark_font =
                                    (this.watermark_font + 1) % editor.fonts.len();
                                this.apply_watermark(cx);
                            }
                        }
                    })),
            )
            .child(
                div().flex().gap(px(8.)).child(text_box).child(
                    div()
                        .id("watermark-size")
                        .w(px(64.))
                        .h(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(rgb(palette.panel_border))
                        .text_size(px(11.))
                        .text_color(rgb(palette.text))
                        .cursor(CursorStyle::PointingHand)
                        .child(format!("{size}px"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.watermark_size = next_size;
                            this.apply_watermark(cx);
                        })),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .w(px(80.))
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(rgb(palette.panel_border))
                            .text_size(px(11.))
                            .text_color(rgb(palette.text))
                            .child("微软雅黑")
                            .child(disclosure_icon(false, 9., palette.faint)),
                    )
                    .child(
                        div()
                            .id("watermark-bold")
                            .w(px(28.))
                            .h(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(if bold {
                                rgb(palette.accent)
                            } else {
                                rgb(palette.panel_border)
                            })
                            .bg(if bold { tint(palette.accent, 0.12) } else { Hsla::from(rgb(palette.panel)) })
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(if bold { palette.accent } else { palette.text }))
                            .cursor(CursorStyle::PointingHand)
                            .child("B")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.watermark_bold = !this.watermark_bold;
                                this.apply_watermark(cx);
                            })),
                    )
                    .child(
                        div()
                            .id("watermark-color")
                            .w(px(28.))
                            .h(px(28.))
                            .rounded(px(5.))
                            .bg(annotation_color(color))
                            .border_1()
                            .border_color(rgb(palette.panel_border))
                            .cursor(CursorStyle::PointingHand)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.watermark_color = next_color;
                                this.apply_watermark(cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("watermark-tile")
                            .h(px(28.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(5.))
                            .bg(if tile { tint(palette.accent, 0.12) } else { tint(palette.text, 0.04) })
                            .text_size(px(11.))
                            .text_color(rgb(if tile { palette.accent } else { palette.muted }))
                            .cursor(CursorStyle::PointingHand)
                            .child("平铺")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.watermark_tile = true;
                                this.apply_watermark(cx);
                            })),
                    )
                    .child(
                        div()
                            .id("watermark-single")
                            .h(px(28.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(5.))
                            .bg(if tile { tint(palette.text, 0.04) } else { tint(palette.accent, 0.12) })
                            .text_size(px(11.))
                            .text_color(rgb(if tile { palette.muted } else { palette.accent }))
                            .cursor(CursorStyle::PointingHand)
                            .child("单个")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.watermark_tile = false;
                                this.apply_watermark(cx);
                            })),
                    ),
            )
            .child(self.watermark_slider(
                "不透明",
                WatermarkField::Opacity,
                self.watermark_opacity as i16,
                0,
                100,
                palette,
                cx,
            ))
            .child(self.watermark_slider(
                "角度",
                WatermarkField::Angle,
                self.watermark_angle,
                -180,
                180,
                palette,
                cx,
            ))
            .child(self.watermark_slider(
                "间距",
                WatermarkField::Spacing,
                self.watermark_spacing as i16,
                1,
                300,
                palette,
                cx,
            ))
            .child(
                div()
                    .id("watermark-favorite")
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(palette.panel_border))
                    .text_size(px(11.))
                    .text_color(rgb(palette.muted))
                    .cursor(CursorStyle::PointingHand)
                    .child(
                        svg()
                            .path(icons::icon_path("star"))
                            .size(px(13.))
                            .text_color(rgb(palette.muted)),
                    )
                    .child("收藏当前水印")
                    .on_click(cx.listener(|this, _, _, cx| this.favorite_watermark(cx))),
            )
            .into_any_element()
    }

    fn watermark_slider(
        &self,
        label: &'static str,
        field: WatermarkField,
        value: i16,
        min: i16,
        max: i16,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let track = Self::value_slider(SliderId::Watermark(field), value, min, max, palette, cx);
        let number_input = self.watermark_number_input.clone();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .w(px(42.))
                    .text_size(px(11.))
                    .text_color(rgb(palette.text))
                    .child(label),
            )
            .child(track)
            .child(match number_input {
                Some((active_field, input)) if active_field == field => div()
                    .w(px(40.))
                    .h(px(22.))
                    .px(px(5.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(palette.accent))
                    .text_size(px(10.))
                    .child(input)
                    .into_any_element(),
                _ => div()
                    .id(("watermark-num", field as usize))
                    .w(px(40.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(palette.panel_border))
                    .text_size(px(10.))
                    .text_color(rgb(palette.faint))
                    .cursor(CursorStyle::PointingHand)
                    .child(format!("{value}"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.begin_watermark_number(field, window, cx);
                    }))
                    .into_any_element(),
            })
            .into_any_element()
    }

    fn render_mosaic_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let active_style = editor.mosaic_style;
        let mode = editor.mosaic_mode;
        let size = editor.mosaic_size;
        let mut body = div().flex().flex_col().gap(px(10.)).px(px(16.)).pb(px(16.));

        let mut styles = div().flex().flex_wrap().gap(px(8.));
        for index in 0..MOSAIC_STYLES.len() {
            let selected = index == active_style;
            let mut thumb = div()
                .id(("mosaic-style", index))
                .w(px(78.))
                .h(px(78.))
                .rounded(px(6.))
                .overflow_hidden()
                .border_2()
                .border_color(if selected {
                    rgb(palette.accent)
                } else {
                    rgb(palette.panel_border)
                })
                .cursor(CursorStyle::PointingHand);
            let cells = (14 - index).max(3);
            let cell = 74.0 / cells as f32;
            for row in 0..cells {
                let mut line = div().flex();
                for col in 0..cells {
                    let shade = 0xE6u32 - (((row * 7 + col * 3) % 5) as u32 * 0x12);
                    let color = (shade << 16) | (shade << 8) | shade;
                    line = line.child(div().w(px(cell)).h(px(cell)).bg(rgb(color)));
                }
                thumb = thumb.child(line);
            }
            thumb = thumb.tooltip(move |_, cx| {
                let label = MOSAIC_STYLE_LABELS[index];
                cx.new(|_| EditTooltip(label, palette)).into()
            });
            styles = styles.child(thumb.on_click(cx.listener(move |this, _, _, cx| {
                this.set_mosaic_style(index, cx);
            })));
        }
        body = body.child(
            div()
                .id("mosaic-style-scroll")
                .max_h(px(172.))
                .overflow_y_scroll()
                .child(styles),
        );

        body = body.child(
            div()
                .flex()
                .gap(px(6.))
                .child(
                    div()
                        .id("mosaic-brush")
                        .flex_1()
                        .min_w(px(42.))
                        .h(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .bg(if mode == BrushMode::Paint {
                            tint(palette.accent, 0.12)
                        } else {
                            tint(palette.text, 0.04)
                        })
                        .text_size(px(11.))
                        .text_color(rgb(if mode == BrushMode::Paint {
                            palette.accent
                        } else {
                            palette.muted
                        }))
                        .cursor(CursorStyle::PointingHand)
                        .child("画笔")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_mosaic_mode(BrushMode::Paint, cx);
                        })),
                )
                .child(
                    div()
                        .id("mosaic-eraser")
                        .flex_1()
                        .min_w(px(42.))
                        .h(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .bg(if mode == BrushMode::Erase {
                            tint(palette.accent, 0.12)
                        } else {
                            tint(palette.text, 0.04)
                        })
                        .text_size(px(11.))
                        .text_color(rgb(if mode == BrushMode::Erase {
                            palette.accent
                        } else {
                            palette.muted
                        }))
                        .cursor(CursorStyle::PointingHand)
                        .child("橡皮")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_mosaic_mode(BrushMode::Erase, cx);
                        })),
                ),
        );

        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .w(px(46.))
                        .text_size(px(11.))
                        .text_color(rgb(palette.muted))
                        .child("画笔大小"),
                )
                .child(match editor.mosaic_input.clone() {
                    Some(input) => div()
                        .w(px(56.))
                        .h(px(24.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(rgb(palette.accent))
                        .text_size(px(11.))
                        .child(input)
                        .into_any_element(),
                    None => div()
                        .id("mosaic-size-box")
                        .w(px(56.))
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(rgb(palette.panel_border))
                        .text_size(px(11.))
                        .text_color(rgb(palette.text))
                        .cursor(CursorStyle::PointingHand)
                        .child(format!("{size}"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.begin_mosaic_input(window, cx);
                        }))
                        .into_any_element(),
                })
                .child(Self::value_slider(
                    SliderId::Mosaic,
                    size as i16,
                    1,
                    100,
                    palette,
                    cx,
                )),
        );

        body = body.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(palette.muted))
                .child("自动打码（待接入 AI）"),
        );
        body.into_any_element()
    }

    fn render_adjust_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let tab = editor.crop_tab;
        let crop_unit = editor.crop_unit;
        let active_aspect = editor.crop_aspect;
        let active_shape = editor.crop_shape;
        let crop = editor.crop;
        let dimensions = editor.doc.dimensions();
        let preset = editor.crop_preset;

        let mut body = div().flex().flex_col().gap(px(10.)).px(px(12.)).pb(px(16.));
        body = body.child(
            div()
                .id("activate-crop")
                .flex()
                .items_center()
                .justify_between()
                .cursor(CursorStyle::PointingHand)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.activate_crop_controls(cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(palette.text))
                        .child("裁剪"),
                )
                .child(disclosure_icon(true, 10., palette.faint)),
        );

        let mut tabs = div().flex().gap(px(18.)).border_b_1().border_color(rgb(palette.panel_border));
        for item in CropTab::ALL {
            let active = item == tab;
            tabs = tabs.child(
                div()
                    .id(item.id())
                    .h(px(30.))
                    .flex()
                    .items_end()
                    .pb(px(7.))
                    .text_size(px(12.))
                    .text_color(rgb(if active {
                        palette.accent
                    } else {
                        palette.muted
                    }))
                    .border_b_2()
                    .border_color(if active {
                        rgb(palette.accent)
                    } else {
                        rgba(0x00000000)
                    })
                    .cursor(CursorStyle::PointingHand)
                    .child(item.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_crop_tab(item, cx);
                    })),
            );
        }
        body = body.child(tabs);

        match tab {
            CropTab::Size => {
                let mut list = div().flex().flex_col().gap(px(2.));
                for (index, (label, size)) in CROP_PRESETS.iter().enumerate() {
                    let size = if index == 1 {
                        Some((dimensions.0 as u32, dimensions.1 as u32))
                    } else {
                        *size
                    };
                    let selected = index == preset;
                    list = list.child(
                        div()
                            .id(("crop-preset", index))
                            .h(px(30.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .rounded(px(4.))
                            .bg(if selected {
                                tint(palette.accent, 0.10)
                            } else {
                                Hsla::from(rgba(0x00000000))
                            })
                            .text_size(px(11.))
                            .text_color(rgb(if selected {
                                palette.accent
                            } else {
                                palette.text
                            }))
                            .cursor(CursorStyle::PointingHand)
                            .child(*label)
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(rgb(palette.faint))
                                    .child(match size {
                                        Some((w, h)) => format!("{w}*{h}px"),
                                        None => String::new(),
                                    }),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_crop_preset(index, cx);
                            })),
                    );
                }
                body = body.child(list);
                let (width, height) = crop
                    .map(|rect| (rect.width.round() as u32, rect.height.round() as u32))
                    .unwrap_or((dimensions.0 as u32, dimensions.1 as u32));
                let crop_field =
                    |field: CropField, value: u32, palette: Palette, cx: &mut Context<Self>| {
                        if let Some(state) = editor.crop_input.as_ref().filter(|state| state.field == field) {
                            let input = state.input.clone();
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
                                .id(match field {
                                    CropField::Width => ("crop-input", 0usize),
                                    CropField::Height => ("crop-input", 1usize),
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
                                .child(crop_unit.format(value))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.begin_crop_input(field, window, cx);
                                }))
                                .into_any_element()
                        }
                    };
                let crop_locked = editor.crop_lock;
                let link = div()
                    .id("crop-link")
                    .w(px(26.))
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .text_color(rgb(if crop_locked {
                        palette.accent
                    } else {
                        palette.faint
                    }))
                    .cursor(CursorStyle::PointingHand)
                    .child(
                        svg()
                            .path(icons::icon_path(if crop_locked { "link" } else { "unlink" }))
                            .size(px(14.))
                            .text_color(rgb(if crop_locked {
                                palette.accent
                            } else {
                                palette.faint
                            })),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_crop_lock(!crop_locked, cx);
                    }));
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(crop_field(CropField::Width, width, palette, cx))
                        .child(link)
                        .child(crop_field(CropField::Height, height, palette, cx))
                        .child(
                            div()
                                .id("crop-unit")
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .cursor(CursorStyle::PointingHand)
                                .child(crop_unit.label())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.commit_crop_input(None, cx);
                                    if let Some(editor) = this.editor.as_mut() {
                                        editor.crop_unit = match crop_unit {
                                            ResizeUnit::Px => ResizeUnit::Cm,
                                            ResizeUnit::Cm => ResizeUnit::In,
                                            _ => ResizeUnit::Px,
                                        };
                                    }
                                    cx.notify();
                                })),
                        ),
                );
                body = body.child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(edit_icon_action(
                            "crop-rotate-left",
                            "rotate-left",
                            palette,
                            cx.listener(|this, _, _, cx| this.rotate_edit(false, cx)),
                        ))
                        .child(edit_icon_action(
                            "crop-rotate-right",
                            "rotate",
                            palette,
                            cx.listener(|this, _, _, cx| this.rotate_edit(true, cx)),
                        ))
                        .child(edit_icon_action(
                            "crop-flip-h",
                            "flip-h",
                            palette,
                            cx.listener(|this, _, _, cx| this.flip_edit(true, cx)),
                        ))
                        .child(edit_icon_action(
                            "crop-flip-v",
                            "flip-v",
                            palette,
                            cx.listener(|this, _, _, cx| this.flip_edit(false, cx)),
                        )),
                );
            }
            CropTab::Ratio => {
                let mut grid = div().flex().flex_wrap().gap(px(6.));
                for aspect in CropAspect::ALL {
                    let selected = aspect == active_aspect;
                    grid = grid.child(
                        div()
                            .id(aspect.id())
                            .w(px(80.))
                            .h(px(30.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(if selected {
                                rgb(palette.accent)
                            } else {
                                rgb(palette.panel_border)
                            })
                            .bg(if selected {
                                tint(palette.accent, 0.10)
                            } else {
                                Hsla::from(rgb(palette.panel))
                            })
                            .text_size(px(11.))
                            .text_color(rgb(if selected {
                                palette.accent
                            } else {
                                palette.muted
                            }))
                            .cursor(CursorStyle::PointingHand)
                            .child(aspect.label())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_crop_aspect(aspect, cx);
                            })),
                    );
                }
                body = body.child(grid);
            }
            CropTab::Shape => {
                let mut row = div().flex().gap(px(6.));
                for shape in CROP_SHAPES {
                    let selected = shape == active_shape;
                    row = row.child(
                        div()
                            .id(crop_shape_id(shape))
                            .flex_1()
                            .h(px(32.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(if selected {
                                rgb(palette.accent)
                            } else {
                                rgb(palette.panel_border)
                            })
                            .bg(if selected {
                                tint(palette.accent, 0.10)
                            } else {
                                Hsla::from(rgb(palette.panel))
                            })
                            .text_size(px(11.))
                            .text_color(rgb(if selected {
                                palette.accent
                            } else {
                                palette.muted
                            }))
                            .cursor(CursorStyle::PointingHand)
                            .child(crop_shape_label(shape))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_crop_shape(shape, cx);
                            })),
                    );
                }
                body = body.child(row);
            }
        }

        body = body.child(self.render_adjust_group(
            "旋转",
            "adjust-rotate",
            self.rotate_section_open,
            palette,
            cx,
        ));
        if self.rotate_section_open {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(edit_icon_action(
                                "adjust-rotate-left",
                                "rotate-left",
                                palette,
                                cx.listener(|this, _, _, cx| this.rotate_edit(false, cx)),
                            ))
                            .child(edit_icon_action(
                                "adjust-rotate-right",
                                "rotate",
                                palette,
                                cx.listener(|this, _, _, cx| this.rotate_edit(true, cx)),
                            ))
                            .child(edit_icon_action(
                                "adjust-flip-h",
                                "flip-h",
                                palette,
                                cx.listener(|this, _, _, cx| this.flip_edit(true, cx)),
                            ))
                            .child(edit_icon_action(
                                "adjust-flip-v",
                                "flip-v",
                                palette,
                                cx.listener(|this, _, _, cx| this.flip_edit(false, cx)),
                            )),
                    )
                    .child(self.render_rotate_angle_row(palette, cx)),
            );
        }

        body = body.child(self.render_adjust_group(
            "矫正",
            "adjust-straighten",
            self.straighten_section_open,
            palette,
            cx,
        ));
        if self.straighten_section_open {
            body = body.child(self.render_straighten_row(palette, cx)).child(
                div().flex().gap(px(6.)).child(self.simple_action(
                    "自动矫正",
                    "自动矫正待接入",
                    palette,
                    cx,
                )),
            );
        }

        body = body.child(self.render_adjust_group(
            "改尺寸",
            "adjust-resize",
            self.resize_section_open,
            palette,
            cx,
        ));
        if self.resize_section_open {
            body = body
                .child(self.render_resize_units(palette, cx))
                .child(self.render_resize_fields(palette, cx))
                .child(self.render_resize_presets(palette, cx));
        }

        body = body.child(self.render_adjust_group(
            "AI扩图",
            "adjust-expand",
            self.ai_expand_open,
            palette,
            cx,
        ));
        if self.ai_expand_open {
            let ratios = [
                "原图比例",
                "自由比例",
                "矩形",
                "电商主图",
                "媒体主图",
                "视频封面·竖",
                "视频封面·横",
                "单反相机·竖",
                "单反相机·横",
                "手机壁纸",
            ];
            let mode = self.ai_expand_mode;
            let selected_ratio = self.ai_expand_ratio;
            let mut body_row = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("aiexpand-mode-ratio")
                                .flex_1()
                                .h(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .bg(if mode == 0 {
                                    tint(palette.accent, 0.12)
                                } else {
                                    tint(palette.text, 0.04)
                                })
                                .text_size(px(11.))
                                .text_color(rgb(if mode == 0 {
                                    palette.accent
                                } else {
                                    palette.muted
                                }))
                                .cursor(CursorStyle::PointingHand)
                                .child("画布比例")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_expand_mode = 0;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id("aiexpand-mode-pixel")
                                .flex_1()
                                .h(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .bg(if mode == 1 {
                                    tint(palette.accent, 0.12)
                                } else {
                                    tint(palette.text, 0.04)
                                })
                                .text_size(px(11.))
                                .text_color(rgb(if mode == 1 {
                                    palette.accent
                                } else {
                                    palette.muted
                                }))
                                .cursor(CursorStyle::PointingHand)
                                .child("画布像素")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ai_expand_mode = 1;
                                    cx.notify();
                                })),
                        ),
                );
            let mut chips = div().flex().flex_wrap().gap(px(6.));
            for (index, label) in ratios.iter().enumerate() {
                let selected = index == selected_ratio;
                chips = chips.child(
                    div()
                        .id(("aiexpand-ratio", index))
                        .h(px(28.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(if selected {
                            rgb(palette.accent)
                        } else {
                            rgb(palette.panel_border)
                        })
                        .text_size(px(10.))
                        .text_color(rgb(if selected {
                            palette.accent
                        } else {
                            palette.muted
                        }))
                        .cursor(CursorStyle::PointingHand)
                        .child(*label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ai_expand_ratio = index;
                            cx.notify();
                        })),
                );
            }
            body_row = body_row.child(chips).child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("aiexpand-reset")
                            .flex_1()
                            .h(px(30.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(rgb(palette.panel_border))
                            .text_size(px(11.))
                            .text_color(rgb(palette.muted))
                            .cursor(CursorStyle::PointingHand)
                            .child("重置")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ai_expand_ratio = 0;
                                this.ai_expand_mode = 0;
                                cx.notify();
                            })),
                    )
                    .child(self.simple_action(
                        "立即生成",
                        "AI 扩图需要登录并联网，当前版本暂不可用",
                        palette,
                        cx,
                    )),
            );
            body = body.child(body_row);
        }
        body.into_any_element()
    }

    fn render_rotate_angle_row(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let value = self.rotate_angle;
        let track = Self::value_slider(SliderId::Rotate, value, -180, 180, palette, cx);
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .w(px(30.))
                    .text_size(px(11.))
                    .text_color(rgb(palette.text))
                    .child("角度"),
            )
            .child(track)
            .child(
                div()
                    .w(px(36.))
                    .text_size(px(10.))
                    .text_color(rgb(palette.faint))
                    .child(format!("{value}°")),
            )
            .into_any_element()
    }

    fn render_adjust_group(
        &self,
        label: &'static str,
        id: &'static str,
        open: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div()
            .id(id)
            .h(px(38.))
            .flex()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(rgb(palette.panel_border))
            .cursor(CursorStyle::PointingHand)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(palette.text))
                            .child(label),
                    ),
            )
            .child(disclosure_icon(open, 10., palette.faint));
        row = row.on_click(cx.listener(move |this, _, _, cx| {
            this.commit_editor_inputs(cx);
            this.rotate_section_open = id == "adjust-rotate" && !open;
            this.straighten_section_open = id == "adjust-straighten" && !open;
            this.resize_section_open = id == "adjust-resize" && !open;
            this.ai_expand_open = id == "adjust-expand" && !open;
            if let Some(editor) = this.editor.as_mut() {
                editor.clear_gestures();
            }
            cx.notify();
        }));
        row.into_any_element()
    }

    fn simple_action(
        &self,
        label: &'static str,
        toast: &'static str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(label)
            .flex_1()
            .h(px(32.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .text_size(px(11.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.border_color(rgb(palette.accent)))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toast = Some(toast.to_owned());
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_ai_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap(px(12.)).px(px(16.)).pb(px(16.));
        let mut shortcuts = div().flex().flex_wrap().gap(px(8.));
        for (label, icon) in AI_SHORTCUTS {
            shortcuts = shortcuts.child(
                div()
                    .id(label)
                    .w(px(56.))
                    .h(px(52.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .rounded(px(6.))
                    .bg(tint(palette.text, 0.035))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.bg(tint(palette.accent, 0.08)))
                    .child(
                        svg()
                            .path(icons::icon_path(icon))
                            .size(px(17.))
                            .text_color(rgb(palette.text)),
                    )
                    .child(
                        div()
                            .text_size(px(9.))
                            .text_color(rgb(palette.muted))
                            .child(label),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ai_shortcut(icon, cx);
                    })),
            );
        }
        body = body.child(shortcuts);
        body = body.child(
            div()
                .flex()
                .gap(px(14.))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(palette.accent))
                        .child("推荐"),
                )
                .child(div().text_size(px(12.)).text_color(rgb(palette.muted)).child("文档"))
                .child(div().text_size(px(12.)).text_color(rgb(palette.muted)).child("人物"))
                .child(div().text_size(px(12.)).text_color(rgb(palette.muted)).child("电商")),
        );
        body = body.child(
            div()
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(palette.panel_border))
                .p(px(14.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .child(div().text_size(px(12.)).text_color(rgb(palette.text)).child("推荐内容加载中"))
                .child(div().text_size(px(10.)).text_color(rgb(palette.faint)).child("登录后由服务端下发")),
        );
        body.into_any_element()
    }

    fn render_text_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap(px(12.)).px(px(16.)).pb(px(16.));
        for (index, (title, subtitle)) in TEXT_ACTIONS.iter().enumerate() {
            body = body.child(
                div()
                    .id(("text-action", index))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(palette.panel_border))
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.border_color(rgb(palette.accent)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(palette.text))
                                    .child(*title),
                            ),
                    )
                    .child(div().text_size(px(10.)).text_color(rgb(palette.faint)).child(*subtitle))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toast = Some("文字识别能力待接入".to_owned());
                        cx.notify();
                    })),
            );
        }
        body.into_any_element()
    }

    fn render_cutout_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap(px(10.)).px(px(16.)).pb(px(16.));
        for (index, label) in CUTOUT_ACTIONS.iter().enumerate() {
            let group = if index < 4 { "一键抠图" } else { "手动修补" };
            if index == 0 || index == 4 {
                body = body.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(palette.muted))
                        .child(group),
                );
            }
            body = body.child(
                div()
                    .id(("cutout-action", index))
                    .h(px(34.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(palette.panel_border))
                    .text_size(px(12.))
                    .text_color(rgb(palette.text))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|style| style.border_color(rgb(palette.accent)))
                    .child(*label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toast = Some("抠图能力待接入".to_owned());
                        cx.notify();
                    })),
            );
        }
        body.into_any_element()
    }

    fn render_erase_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let mut modes = div().flex().flex_wrap().gap(px(6.));
        for (index, label) in ERASE_MODES.iter().enumerate() {
            modes = modes.child(self.tool_choice(
                ("repair-mode", index),
                label,
                index == editor.repair_mode && !editor.repair_eraser,
                palette,
                cx.listener(move |this, _, _, cx| {
                    if let Some(editor) = this.editor.as_mut() {
                        editor.clear_gestures();
                        editor.repair_mode = index;
                        editor.repair_eraser = false;
                        cx.notify();
                    }
                }),
            ));
        }
        let mut brush = div().flex().flex_wrap().gap(px(6.));
        for (index, (name, erase)) in [("画笔", false), ("橡皮", true)].into_iter().enumerate()
        {
            brush = brush.child(self.tool_choice(
                ("repair-brush", index),
                name,
                erase == editor.repair_eraser,
                palette,
                cx.listener(move |this, _, _, cx| {
                    if let Some(editor) = this.editor.as_mut() {
                        editor.clear_gestures();
                        editor.repair_eraser = erase;
                        cx.notify();
                    }
                }),
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(16.))
            .pb(px(16.))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(palette.text))
                    .child("消除（本地修补）"),
            )
            .child(modes)
            .child(brush)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(palette.muted))
                            .child("大小"),
                    )
                    .child(Self::value_slider(
                        SliderId::Repair,
                        editor.repair_size as i16,
                        1,
                        100,
                        palette,
                        cx,
                    ))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(palette.text))
                            .child(editor.repair_size.to_string()),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(palette.muted))
                    .child("一键消除（待接入 AI）"),
            )
            .into_any_element()
    }

    fn tool_choice(
        &self,
        id: (&'static str, usize),
        label: &'static str,
        active: bool,
        palette: Palette,
        listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .h(px(28.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(if active {
                palette.accent
            } else {
                palette.panel_border
            }))
            .bg(tint(palette.accent, if active { 0.10 } else { 0.0 }))
            .text_size(px(11.))
            .text_color(rgb(if active { palette.accent } else { palette.text }))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.border_color(rgb(palette.accent)))
            .child(label)
            .on_click(listener)
            .into_any_element()
    }

    fn render_clarity_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let active = self
            .editor
            .as_ref()
            .map(|editor| editor.clarity_tab)
            .unwrap_or(0);
        let mut body = div().flex().flex_col().gap(px(12.)).px(px(16.)).pb(px(16.));
        body = body.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(palette.muted))
                .child("一键清晰"),
        );
        let mut types = div().flex().gap(px(6.));
        for (index, label) in CLARITY_TYPES.iter().enumerate() {
            let selected = index == active;
            types = types.child(
                div()
                    .id(("clarity-type", index))
                    .flex_1()
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if selected {
                        rgb(palette.accent)
                    } else {
                        rgb(palette.panel_border)
                    })
                    .text_size(px(11.))
                    .text_color(rgb(if selected {
                        palette.accent
                    } else {
                        palette.muted
                    }))
                    .cursor(CursorStyle::PointingHand)
                    .child(*label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(editor) = this.editor.as_mut() {
                            editor.clarity_tab = index;
                        }
                        cx.notify();
                    })),
            );
        }
        body = body.child(types);
        body = body.child(self.simple_action("开始处理", "清晰化能力待接入", palette, cx));
        if let Some((title, items)) = CLARITY_ACTIONS.get(active.wrapping_sub(1)) {
            body = body.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(palette.muted))
                    .child(*title),
            );
            let mut row = div().flex().flex_wrap().gap(px(6.));
            for item in items {
                row = row.child(
                    div()
                        .id(*item)
                        .w(px(80.))
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(rgb(palette.panel_border))
                        .text_size(px(10.))
                        .text_color(rgb(palette.text))
                        .child(*item),
                );
            }
            body = body.child(row);
        }
        body = body.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(palette.muted))
                .child("尺寸放大"),
        );
        body = body.child(
            div()
                .flex()
                .gap(px(6.))
                .child(self.simple_action("放大2倍", "清晰化能力待接入", palette, cx))
                .child(self.simple_action("放大4倍", "清晰化能力待接入", palette, cx)),
        );
        body.into_any_element()
    }

    fn render_tone_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let active_filter = editor.tone_filter;
        let strength = editor.tone_strength;
        let mut body = div().flex().flex_col().gap(px(10.)).px(px(16.)).pb(px(16.));
        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(palette.muted))
                        .child("基础"),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgb(palette.faint))
                        .child(format!("{} 个", BASIC_FILTERS.len() - 1)),
                ),
        );
        let mut grid = div().flex().flex_wrap().gap(px(8.));
        for (index, label) in BASIC_FILTERS.iter().enumerate() {
            let selected = index == active_filter;
            let is_more = index == BASIC_FILTERS.len() - 1;
            if is_more {
                continue;
            }
            let tile = tint(palette.text, 0.05);
            grid = grid.child(
                div()
                    .id(("filter-basic", index))
                    .w(px(78.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(3.))
                    .cursor(CursorStyle::PointingHand)
                    .child(
                        div()
                            .w(px(78.))
                            .h(px(62.))
                            .rounded(px(6.))
                            .border_2()
                            .border_color(if selected {
                                rgb(palette.accent)
                            } else {
                                rgb(palette.panel_border)
                            })
                            .bg(tile)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.))
                            .text_color(rgb(if selected {
                                palette.accent
                            } else {
                                palette.faint
                            }))
                            .overflow_hidden()
                            .children(
                                editor
                                    .filter_thumbnails
                                    .get(index)
                                    .cloned()
                                    .map(|thumbnail| gpui::img(thumbnail).size_full()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(if selected {
                                palette.accent
                            } else {
                                palette.muted
                            }))
                            .child(*label),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_tone_filter(index, cx);
                    })),
            );
        }
        body = body.child(grid);
        if active_filter != 0 {
            body = body.child(self.tone_slider_row(
                "强度",
                ToneField::Strength,
                strength as i16,
                0,
                100,
                palette,
                cx,
            ));
        }
        body = body.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(palette.muted))
                .child("在线创意滤镜暂不可用"),
        );

        body = body.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(palette.muted))
                .child("色彩"),
        );
        for field in [
            ToneField::Brightness,
            ToneField::Contrast,
            ToneField::Saturation,
            ToneField::Temperature,
            ToneField::Tint,
            ToneField::Opacity,
        ] {
            let value = match field {
                ToneField::Brightness => editor.tone_brightness,
                ToneField::Contrast => editor.tone_contrast,
                ToneField::Saturation => editor.tone_saturation,
                ToneField::Temperature => editor.tone_temperature,
                ToneField::Tint => editor.tone_tint,
                ToneField::Opacity => editor.tone_opacity as i16,
                ToneField::Strength => strength as i16,
            };
            body = body.child(self.tone_slider_row(
                field.label(),
                field,
                value,
                field.min(),
                field.max(),
                palette,
                cx,
            ));
        }
        body.into_any_element()
    }

    fn update_slider(&mut self, slider: SliderId, value: i16, cx: &mut Context<Self>) {
        match slider {
            SliderId::Mosaic => self.set_mosaic_size(value as u32, cx),
            SliderId::Repair => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.repair_size = value as u32;
                    cx.notify();
                }
            }
            SliderId::Rotate => self.apply_rotate_angle(value, cx),
            SliderId::Watermark(field) => self.set_watermark_field(field, value, cx),
            SliderId::Tone(field) => self.set_tone_field(field, value, cx),
        }
    }

    fn value_slider(
        slider: SliderId,
        value: i16,
        min: i16,
        max: i16,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewer = cx.entity().downgrade();
        div()
            .flex_1()
            .min_w(px(24.))
            .h(px(26.))
            .cursor(CursorStyle::PointingHand)
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                    move |bounds, hitbox, window, _| {
                        let travel = bounds.size.width - px(12.);
                        let left = bounds.origin.x + px(6.);
                        let y = bounds.origin.y + px(13.);
                        let fraction = f32::from(value - min) / f32::from(max - min);
                        let split = left + travel * fraction.clamp(0.0, 1.0);
                        let track = gpui::Bounds {
                            origin: point(left, y - px(2.)),
                            size: size(travel, px(4.)),
                        };
                        window.paint_quad(gpui::fill(track, rgb(palette.panel_border)));
                        window.paint_quad(gpui::fill(
                            gpui::Bounds {
                                origin: track.origin,
                                size: size(split - left, px(4.)),
                            },
                            rgb(palette.accent),
                        ));
                        if let Some(knob) = polygon_fill_path(
                            CropShape::Ellipse,
                            (f32::from(split) - 5., f32::from(y) - 5., 10., 10.),
                        ) {
                            window.paint_path(knob, rgb(palette.accent));
                        }
                        let at = move |x: Pixels| {
                            min + (((x - left) / travel).clamp(0.0, 1.0) * f32::from(max - min))
                                .round() as i16
                        };
                        let down = viewer.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase == gpui::DispatchPhase::Bubble
                                && event.button == MouseButton::Left
                                && hitbox.is_hovered(window)
                            {
                                let _ = down.update(cx, |this, cx| {
                                    this.slider_drag = Some(slider);
                                    this.update_slider(slider, at(event.position.x), cx);
                                });
                            }
                        });
                        let dragging = viewer.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase == gpui::DispatchPhase::Bubble
                                && event.pressed_button == Some(MouseButton::Left)
                            {
                                let _ = dragging.update(cx, |this, cx| {
                                    if this.slider_drag == Some(slider) {
                                        this.update_slider(slider, at(event.position.x), cx);
                                    }
                                });
                            }
                        });
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase == gpui::DispatchPhase::Capture
                                && event.button == MouseButton::Left
                            {
                                let _ = viewer.update(cx, |this, cx| {
                                    if this.slider_drag == Some(slider) {
                                        this.slider_drag = None;
                                        this.update_slider(slider, at(event.position.x), cx);
                                    }
                                });
                            }
                        });
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn tone_slider_row(
        &self,
        label: &'static str,
        field: ToneField,
        value: i16,
        min: i16,
        max: i16,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let track = Self::value_slider(SliderId::Tone(field), value, min, max, palette, cx);
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .w(px(46.))
                    .text_size(px(11.))
                    .text_color(rgb(palette.text))
                    .child(label),
            )
            .child(track)
            .child(
                div()
                    .w(px(34.))
                    .text_size(px(10.))
                    .text_color(rgb(palette.faint))
                    .child(format!("{value}")),
            )
            .into_any_element()
    }

    fn ai_shortcut(&mut self, icon: &str, cx: &mut Context<Self>) {
        match icon {
            "crop" => {
                self.select_tool(EditTool::Adjust, cx);
            }
            "annotate" => {
                self.select_tool(EditTool::Add, cx);
                self.open_add_section(AddSection::Annotate, cx);
            }
            "mosaic" => {
                self.select_tool(EditTool::Add, cx);
                self.open_add_section(AddSection::Mosaic, cx);
            }
            "watermark" => {
                self.select_tool(EditTool::Add, cx);
                self.open_add_section(AddSection::Watermark, cx);
            }
            "sticker" => {
                self.select_tool(EditTool::Add, cx);
                self.open_add_section(AddSection::Material, cx);
            }
            "filter" | "adjust" => {
                self.select_tool(EditTool::Tone, cx);
            }
            "rotate" => {
                self.select_tool(EditTool::Adjust, cx);
                self.straighten_section_open = true;
            }
            _ => {}
        }
        cx.notify();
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
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.border_color(rgb(palette.accent)))
            .child(
                svg()
                    .path(icons::icon_path("window-min"))
                    .size(px(12.))
                    .text_color(rgb(palette.muted)),
            )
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
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.border_color(rgb(palette.accent)))
            .child(
                svg()
                    .path(icons::icon_path("plus"))
                    .size(px(12.))
                    .text_color(rgb(palette.muted)),
            )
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

    fn render_resize_fields(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let field = |resize_field: ResizeField, value: u32, palette: Palette, cx: &mut Context<Self>| {
            let active = editor
                .resize_input
                .as_ref()
                .is_some_and(|state| state.field == resize_field);
            if active {
                let input = editor
                    .resize_input
                    .as_ref()
                    .map(|state| state.input.clone())
                    .expect("active input");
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
                    .id(("resize-field", resize_field as usize))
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
                    .child(editor.resize_unit.format(value))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.begin_resize_input(resize_field, window, cx);
                    }))
                    .into_any_element()
            }
        };
        let resize_locked = editor.resize_lock;
        let lock = div()
            .id("resize-lock")
            .w(px(28.))
            .h(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .border_1()
            .border_color(if resize_locked {
                rgb(palette.accent)
            } else {
                rgb(palette.panel_border)
            })
            .text_color(rgb(if resize_locked {
                palette.accent
            } else {
                palette.faint
            }))
            .cursor(CursorStyle::PointingHand)
            .child(
                svg()
                    .path(icons::icon_path(if resize_locked { "lock" } else { "unlock" }))
                    .size(px(14.))
                    .text_color(rgb(if resize_locked {
                        palette.accent
                    } else {
                        palette.faint
                    })),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_resize_lock(!resize_locked, cx);
            }));
        let changed = editor.resize_is_changed();
        let apply = div()
            .id("resize-apply")
            .h(px(30.))
            .px(px(12.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .bg(if changed {
                Hsla::from(rgb(palette.accent))
            } else {
                tint(palette.panel_border, 0.55)
            })
            .text_size(px(11.))
            .text_color(if changed {
                gpui::white()
            } else {
                Hsla::from(rgb(palette.faint))
            })
            .cursor(if changed {
                CursorStyle::PointingHand
            } else {
                CursorStyle::Arrow
            })
            .child("应用尺寸")
            .on_click(cx.listener(|this, _, _, cx| this.apply_resize(cx)));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(field(ResizeField::Width, editor.resize_width, palette, cx))
                    .child(
                        svg()
                            .path(icons::icon_path("cross"))
                            .size(px(10.))
                            .text_color(rgb(palette.faint)),
                    )
                    .child(field(ResizeField::Height, editor.resize_height, palette, cx))
                    .child(lock),
            )
            .child(apply)
            .into_any_element()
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

        let title_width = (self.viewport.0 - 440.0).clamp(1.0, 320.0);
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

        let panning = self.editor.as_ref().is_some_and(|editor| editor.pan_canvas);
        let pan = div()
            .id("edit-pan")
            .h(px(24.))
            .px(px(7.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .text_size(px(11.))
            .text_color(rgb(if panning {
                palette.accent
            } else {
                palette.text
            }))
            .bg(tint(palette.accent, if panning { 0.12 } else { 0.0 }))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.accent, 0.12)))
            .child("平移")
            .on_click(cx.listener(|this, _, _, cx| this.toggle_pan_canvas(cx)));

        let zoom_out = div()
            .id("edit-zoom-out")
            .w(px(24.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .child(
                svg()
                    .path(icons::icon_path("window-min"))
                    .size(px(12.))
                    .text_color(rgb(palette.text)),
            )
            .on_click(cx.listener(|this, _, _, cx| this.zoom_edit(1.0 / 1.25, cx)));
        let zoom_in = div()
            .id("edit-zoom-in")
            .w(px(24.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .child(
                svg()
                    .path(icons::icon_path("plus"))
                    .size(px(12.))
                    .text_color(rgb(palette.text)),
            )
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

        let right_inset = RAIL_W
            + self
                .edit_inspector_width()
                .map_or(0.0, |width| width + CARD_MARGIN);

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
                    .right(px(if self.viewport.0 - right_inset >= 240.0 {
                        right_inset + 12.0
                    } else {
                        RAIL_W + 8.0
                    }))
                    .occlude()
                    .bottom(px((STATUS_H - 30.0) * 0.5))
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
                            .child(one)
                            .child(pan),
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
                .right(px(RAIL_W
                    + self
                        .edit_inspector_width()
                        .map_or(0.0, |width| width + CARD_MARGIN * 2.0)))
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

    fn render_annotation_text_editor(&self, palette: Palette, cx: &App) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let edit = editor.text_edit.as_ref()?;
        let geom = self.edit_geom()?;
        let text = edit.input.read(cx).text();
        let style = edit.style;
        let font = style.text_font.and_then(|index| editor.fonts.get(index));
        let family = annotation_toolbar::font_family(font.map_or("", |entry| entry.0));
        let max_font_size = ((geom.canvas_h - 8.0) / 1.25).max(5.0);
        let font_size = (style.text_size as f32 * geom.scale).clamp(5.0, max_font_size);
        let padding = (4.0 * geom.scale).clamp(1.0, 8.0);
        let line_height = (font_size * 1.15).ceil();
        let text_width = font
            .and_then(|(_, font)| mira_core::edit::measure_text(font, 0, text, style.text_size, style.text_style))
            .map_or(font_size * 4.0, |(width, _)| {
                width as f32 * font_size / style.text_size as f32
            });
        let min_width = (if text.is_empty() { 62.0_f32 } else { 20.0 }).min(geom.canvas_w);
        let height = (line_height + padding * 2.0 + 2.0).max(17.0).min(geom.canvas_h);
        let (x, y) = geom.image_to_screen(edit.anchor);
        let right = geom.canvas_x + geom.canvas_w;
        let left = x.clamp(geom.canvas_x, right - min_width);
        let top = y.clamp(geom.canvas_y, geom.canvas_y + geom.canvas_h - height);
        let width = (text_width + padding * 2.0 + 3.0)
            .max(edit.initial_width * geom.scale)
            .max(min_width)
            .min(right - left);
        let color = annotation_color(style.color);
        let mut frame = div()
            .id("annotation-inline-text")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .h(px(height))
            .px(px(padding))
            .flex()
            .items_center()
            .occlude()
            .overflow_hidden()
            .border_1()
            .border_color(rgb(palette.accent))
            .font_family(family)
            .text_size(px(font_size))
            .line_height(px(line_height))
            .text_color(color);
        if style.text_style.bold {
            frame = frame.font_weight(gpui::FontWeight::BOLD);
        }
        if style.text_style.italic {
            frame = frame.italic();
        }
        if style.text_style.underline {
            frame = frame.underline();
        }
        if style.text_style.strikethrough {
            frame = frame.line_through();
        }
        Some(frame.child(edit.input.clone()).into_any_element())
    }

    fn render_annotation_context_menu(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let (x, y) = editor.annotation_menu?;
        let text = matches!(editor.selected_annotation()?, EditOp::Text { .. });
        let geom = self.edit_geom()?;
        let width = 170.0_f32.min(geom.canvas_w);
        let height = if text { 68.0 } else { 38.0 };
        let left = x.clamp(geom.canvas_x, geom.canvas_x + geom.canvas_w - width);
        let top = y.min(geom.canvas_y + geom.canvas_h - height).max(geom.canvas_y);
        let mut menu = div()
            .id("annotation-context-menu")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .p(px(4.))
            .occlude()
            .rounded(px(6.))
            .bg(rgb(palette.panel))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .shadow_md()
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if let Some(editor) = this.editor.as_mut() {
                    editor.annotation_menu = None;
                    cx.notify();
                }
                if event.button == MouseButton::Left {
                    cx.stop_propagation();
                }
            }));
        if text {
            menu = menu.child(
                annotation_menu_item("annotation-edit-text", "编辑文字", "F2", palette)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.edit_selected_annotation_text(window, cx);
                    })),
            );
        }
        Some(
            menu.child(
                annotation_menu_item("annotation-menu-delete", "删除标注", "Delete", palette)
                    .on_click(cx.listener(|this, _, _, cx| this.delete_selected_annotation(cx))),
            )
            .into_any_element(),
        )
    }

    fn render_crop_confirm_bar(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if !self.crop_controls_active() || editor.crop.is_none() {
            return None;
        }
        let geom = self.edit_geom()?;
        let left = geom.canvas_x + (geom.canvas_w - 150.0) * 0.5;
        let top = (self.viewport.1 - STATUS_H - FLOATING_BOTTOM - 34.0).max(BAR_H + 8.0);
        Some(
            div()
                .absolute()
                .left(px(left.max(8.0)))
                .top(px(top))
                .h(px(34.))
                .occlude()
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(8.))
                .bg(rgb(palette.panel))
                .border_1()
                .border_color(rgb(palette.panel_border))
                .shadow_md()
                .child(
                    div()
                        .id("crop-cancel-overlay")
                        .w(px(62.))
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .text_size(px(11.))
                        .text_color(rgb(palette.muted))
                        .cursor(CursorStyle::PointingHand)
                        .child("取消")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_crop(cx))),
                )
                .child(
                    div()
                        .id("crop-apply-overlay")
                        .w(px(62.))
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .bg(rgb(palette.accent))
                        .text_size(px(11.))
                        .text_color(gpui::white())
                        .cursor(CursorStyle::PointingHand)
                        .child("完成")
                        .on_click(cx.listener(|this, _, _, cx| this.apply_crop(cx))),
                )
                .into_any_element(),
        )
    }

    fn render_annotate_overlay(&self, palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Add
            || !editor.add_open
            || editor.add_section != AddSection::Annotate
        {
            return None;
        }
        let geom = self.edit_geom()?;
        if geom.scale <= 0.0 {
            return None;
        }
        let AnnotateStyle { color, thickness, fill, dashed, arrow_ends, .. } = editor.new_annotation_style();
        if editor.annotate_kind == AnnotateKind::Brush && !editor.annotate_points.is_empty() {
            let points: Vec<(f32, f32)> = editor
                .annotate_points
                .iter()
                .map(|point| geom.image_to_screen(*point))
                .collect();
            let width = (thickness as f32 * geom.scale).max(1.5);
            let color = annotation_color(color);
            return Some(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .size_full()
                    .child(
                        canvas(
                            move |_, _, _| (),
                            move |_, _, window, _| {
                                if let [point] = points.as_slice() {
                                    let rect =
                                        (point.0 - width / 2., point.1 - width / 2., width, width);
                                    if let Some(path) = polygon_fill_path(CropShape::Ellipse, rect)
                                    {
                                        window.paint_path(path, color);
                                    }
                                } else if let Some(path) = polyline_path(&points, width) {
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
            );
        }
        if matches!(
            editor.annotate_kind,
            AnnotateKind::Line | AnnotateKind::Arrow
        ) {
            let (start, end) = (editor.annotate_drag?, editor.annotate_end?);
            let (a, b) = (geom.image_to_screen(start), geom.image_to_screen(end));
            let thickness = thickness as f32;
            let width = (thickness * geom.scale).max(1.0);
            let ends = if editor.annotate_kind == AnnotateKind::Arrow {
                arrow_ends
            } else {
                ArrowEnds::None
            };
            let wings: Vec<_> = ends.segments(start, end, thickness).map(|(wings, tip)| {
                [geom.image_to_screen(wings[0]), geom.image_to_screen(tip), geom.image_to_screen(wings[1])]
            }).collect();
            let color = annotation_color(color);
            return Some(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let length = (b.0 - a.0).hypot(b.1 - a.1);
                        if dashed && length > 0.0 {
                            let step = (width * 2.5).max(4.0);
                            let point_at = |p: f32| {
                                (
                                    a.0 + (b.0 - a.0) * p / length,
                                    a.1 + (b.1 - a.1) * p / length,
                                )
                            };
                            let mut offset = 0.0;
                            while offset < length {
                                if let Some(path) = polyline_path(
                                    &[point_at(offset), point_at((offset + step).min(length))],
                                    width,
                                ) {
                                    window.paint_path(path, color);
                                }
                                offset += step * 2.0;
                            }
                        } else if let Some(path) = polyline_path(&[a, b], width) {
                            window.paint_path(path, color);
                        }
                        for wings in &wings {
                            if let Some(path) = polyline_path(wings, width) {
                                window.paint_path(path, color);
                            }
                        }
                    },
                )
                .absolute()
                .size_full()
                .into_any_element(),
            );
        }
        let rect = editor.annotate_rect?;
        if editor.annotate_kind == AnnotateKind::Text {
            let (x, y) = geom.image_to_screen((rect.x, rect.y));
            let width = rect.width * geom.scale;
            if width < ANNOTATION_DRAG_THRESHOLD {
                return None;
            }
            let height = (editor.new_annotation_style().text_size as f32 * geom.scale).max(5.0) * 1.15 + 6.0;
            return Some(div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(width))
                .h(px(height.min(geom.canvas_y + geom.canvas_h - y).max(0.0)))
                .border_1()
                .border_color(rgb(palette.accent))
                .into_any_element());
        }
        if rect.is_tiny() || editor.annotate_kind.is_point_tool() {
            return None;
        }
        let (sel_x, sel_y) = geom.image_to_screen((rect.x, rect.y));
        let sel_w = rect.width * geom.scale;
        let sel_h = rect.height * geom.scale;
        if sel_w < 1.0 || sel_h < 1.0 {
            return None;
        }
        let shape = match editor.annotate_kind {
            AnnotateKind::Ellipse => CropShape::Ellipse,
            _ => CropShape::Rectangle,
        };
        let fill_color = fill.map(annotation_color);
        let color = annotation_color(color);
        let thickness = (thickness as f32 * geom.scale).max(1.0);
        let fill_rect = (sel_x, sel_y, sel_w, sel_h);
        let inset = (thickness * 0.5).min(sel_w.min(sel_h) * 0.45);
        let stroke_rect = (
            sel_x + inset,
            sel_y + inset,
            sel_w - 2.0 * inset,
            sel_h - 2.0 * inset,
        );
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
                            if let Some(fill) = fill_color {
                                if let Some(path) = polygon_fill_path(shape, fill_rect) {
                                    window.paint_path(path, fill);
                                }
                            }
                            let dash = (thickness * 2.5).max(4.0);
                            if dashed {
                                paint_dashed_polygon(
                                    &shape_points(shape, stroke_rect),
                                    thickness,
                                    color,
                                    dash,
                                    window,
                                );
                            } else if let Some(path) = shape_outline_path(
                                shape,
                                stroke_rect,
                                thickness,
                            ) {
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

    fn render_annotation_selection(&self, palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Add
            || !editor.add_open
            || editor.add_section == AddSection::Mosaic
        {
            return None;
        }
        if editor.text_edit.is_some() {
            return None;
        }
        let index = editor.selected_annotation?;
        let op = editor.doc.annotation(index)?;
        let (x, y, w, h) = annotation_bounds(op)?;
        let geom = self.edit_geom()?;
        if geom.scale <= 0.0 || w <= 0.0 || h <= 0.0 {
            return None;
        }
        let (dx, dy) = editor
            .annotation_preview.as_ref()
            .filter(|preview| preview.textures.is_some())
            .and(editor.annotation_move)
            .map_or((0.0, 0.0), |movement| movement.offset);
        let (sx, sy) = geom.image_to_screen((x + dx, y + dy));
        let sw = w * geom.scale;
        let sh = h * geom.scale;
        let accent = rgb(palette.accent);
        Some(
            div()
                .absolute()
                .left(px(geom.canvas_x))
                .top(px(geom.canvas_y))
                .w(px(geom.canvas_w))
                .h(px(geom.canvas_h))
                .overflow_hidden()
                .child(
                    canvas(
                        move |_, _, _| (),
                        move |_, _, window, _| {
                            let rect = (sx, sy, sw, sh);
                            if let Some(path) =
                                shape_outline_path(CropShape::Rectangle, rect, 1.5)
                            {
                                window.paint_path(path, accent);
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

    fn render_mosaic_overlay(&self, palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let geom = self.edit_geom()?;
        let repair = editor.tool == EditTool::Erase;
        if !repair
            && !(editor.tool == EditTool::Add
                && editor.add_open
                && editor.add_section == AddSection::Mosaic)
        {
            return None;
        }
        if repair && !editor.repair_eraser && matches!(editor.repair_mode, 1 | 2) {
            let rect = editor.annotate_rect?;
            let (x, y) = geom.image_to_screen((rect.x, rect.y));
            let bounds = (x, y, rect.width * geom.scale, rect.height * geom.scale);
            let shape = if editor.repair_mode == 1 {
                CropShape::Rectangle
            } else {
                CropShape::Ellipse
            };
            return Some(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        if let Some(path) = polygon_fill_path(shape, bounds) {
                            window.paint_path(path, tint(palette.accent, 0.24));
                        }
                        if let Some(path) = shape_outline_path(shape, bounds, 1.0) {
                            window.paint_path(path, rgb(palette.accent));
                        }
                    },
                )
                .absolute()
                .size_full()
                .into_any_element(),
            );
        }
        let (x, y) = geom.image_to_screen(editor.mosaic_hover?);
        let radius = if repair {
            editor.repair_size.div_ceil(2)
        } else {
            editor.mosaic_radius()
        };
        let radius = (radius as f32 * geom.scale).max(2.0);
        let stroke: Vec<_> = if repair {
            editor
                .mosaic_points
                .iter()
                .map(|point| geom.image_to_screen(*point))
                .collect()
        } else {
            Vec::new()
        };
        Some(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    if let Some(path) = polyline_path(&stroke, radius * 2.0) {
                        window.paint_path(path, tint(palette.accent, 0.25));
                    }
                    if let Some(path) = shape_outline_path(
                        CropShape::Ellipse,
                        (x - radius, y - radius, radius * 2.0, radius * 2.0),
                        1.0,
                    ) {
                        window.paint_path(path, rgb(palette.accent));
                    }
                },
            )
            .absolute()
            .size_full()
            .into_any_element(),
        )
    }

    fn render_crop_overlay(&self, _palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if !self.crop_controls_active() {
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

fn polygon_fill_path(shape: CropShape, rect: (f32, f32, f32, f32)) -> Option<gpui::Path<Pixels>> {
    let mut builder = gpui::PathBuilder::fill();
    let points = shape_points(shape, rect);
    let &(x, y) = points.first()?;
    builder.move_to(point(px(x), px(y)));
    for &(x, y) in &points[1..] {
        builder.line_to(point(px(x), px(y)));
    }
    builder.close();
    builder.build().ok()
}

fn shape_outline_path(
    shape: CropShape,
    selection_rect: (f32, f32, f32, f32),
    width: f32,
) -> Option<gpui::Path<Pixels>> {
    shape_outline_path_with_dash(shape, selection_rect, width, &[])
}

fn shape_outline_path_with_dash(
    shape: CropShape,
    selection_rect: (f32, f32, f32, f32),
    width: f32,
    dashes: &[Pixels],
) -> Option<gpui::Path<Pixels>> {
    let points = shape_points(shape, selection_rect);
    if points.len() < 3 {
        return None;
    }
    let mut builder = PathBuilder::stroke(px(width));
    if !dashes.is_empty() {
        builder = builder.dash_array(dashes);
    }
    builder.move_to(point(px(points[0].0), px(points[0].1)));
    for (x, y) in points.iter().skip(1) {
        builder.line_to(point(px(*x), px(*y)));
    }
    builder.close();
    builder.build().ok()
}

/// 手绘笔画在屏幕坐标里的实时预览路径。
fn polyline_path(points: &[(f32, f32)], width: f32) -> Option<gpui::Path<Pixels>> {
    if points.len() < 2 {
        return None;
    }
    let mut builder = PathBuilder::stroke(px(width));
    builder.move_to(point(px(points[0].0), px(points[0].1)));
    for (x, y) in points.iter().skip(1) {
        builder.line_to(point(px(*x), px(*y)));
    }
    builder.build().ok()
}

/// 按屏幕像素切分折线，逐段描边。GPUI 的 `dash_array` 只作用于单条 path，
/// 在矩形/椭圆这种闭合路径上不稳定；手动画短线能保证拖动预览和最终纹理一致。
fn paint_dashed_polygon(
    points: &[(f32, f32)],
    width: f32,
    color: gpui::Hsla,
    dash: f32,
    window: &mut Window,
) {
    if points.len() < 2 || dash <= 0.0 {
        return;
    }
    let mut on = true;
    let mut remaining = dash;
    for index in 0..points.len() {
        let a = points[index];
        let b = points[(index + 1) % points.len()];
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let length = dx.hypot(dy);
        if length <= f32::EPSILON {
            continue;
        }
        let mut along = 0.0;
        while along < length {
            let step = remaining.min(length - along);
            if on {
                let start = along / length;
                let end = (along + step) / length;
                if let Some(path) = polyline_path(
                    &[
                        (a.0 + dx * start, a.1 + dy * start),
                        (a.0 + dx * end, a.1 + dy * end),
                    ],
                    width,
                ) {
                    window.paint_path(path, color);
                }
            }
            along += step;
            remaining -= step;
            if remaining <= f32::EPSILON {
                on = !on;
                remaining = dash;
            }
        }
    }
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

fn edit_icon_action(
    id: &'static str,
    icon: &'static str,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = match icon {
        "rotate-left" => "向左旋转 90°",
        "rotate" => "向右旋转 90°",
        "flip-h" => "水平翻转",
        "flip-v" => "垂直翻转",
        _ => icon,
    };
    div()
        .id(id)
        .tooltip(move |_, cx| cx.new(|_| EditTooltip(label, palette)).into())
        .min_w(px(20.))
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

struct EditTooltip(&'static str, Palette);

fn annotation_menu_item(
    id: &'static str,
    label: &'static str,
    shortcut: &'static str,
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(30.))
        .px(px(8.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .rounded(px(4.))
        .text_size(px(12.))
        .text_color(rgb(palette.text))
        .cursor(CursorStyle::PointingHand)
        .hover(|style| style.bg(tint(palette.text, 0.08)))
        .child(label)
        .child(div().text_color(rgb(palette.muted)).child(shortcut))
}

impl gpui::Render for EditTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(4.))
            .bg(rgb(self.1.panel))
            .border_1()
            .border_color(rgb(self.1.panel_border))
            .text_size(px(12.))
            .text_color(rgb(self.1.text))
            .child(self.0)
    }
}

fn disclosure_icon(open: bool, size: f32, color: u32) -> AnyElement {
    svg()
        .path(icons::icon_path(if open {
            "chevron-up"
        } else {
            "chevron-down"
        }))
        .size(px(size))
        .text_color(rgb(color))
        .into_any_element()
}

fn bar_icon(
    id: &'static str,
    icon: &'static str,
    enabled: bool,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = match icon {
        "undo" => "撤销 (Ctrl+Z)",
        "redo" => "重做 (Ctrl+Y)",
        _ => icon,
    };
    let mut button = div()
        .id(id)
        .tooltip(move |_, cx| cx.new(|_| EditTooltip(label, palette)).into())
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
    use super::{
        EditSession, ResizeUnit, annotation_bounds, annotation_hit, load_edit_fonts,
    };
    use mira_core::edit::{AnnotationShape, CropRect, EditOp};

    #[test]
    fn annotation_hit_prefers_border_and_ignores_shape_interior() {
        let op = EditOp::AnnotateShape {
            rect: CropRect::new(100, 100, 200, 120).unwrap(),
            shape: AnnotationShape::Rectangle,
            color: [255, 0, 0, 255],
            thickness: 8,
            fill: None,
            dashed: false,
        };
        assert!(annotation_hit(&op, (100.0, 160.0), 4.0));
        assert!(annotation_hit(&op, (200.0, 100.0), 4.0));
        assert!(!annotation_hit(&op, (200.0, 160.0), 4.0));
        assert!(!annotation_hit(&op, (20.0, 20.0), 4.0));
    }

    #[test]
    fn annotation_hit_covers_small_point_icons_entirely() {
        let op = EditOp::AnnotateShape {
            rect: CropRect::new(300, 300, 64, 64).unwrap(),
            shape: AnnotationShape::Check,
            color: [0, 255, 0, 255],
            thickness: 6,
            fill: None,
            dashed: false,
        };
        assert!(annotation_hit(&op, (332.0, 332.0), 2.0));
    }

    #[test]
    fn annotation_hit_follows_text_bounds() {
        let Some((_, font)) = load_edit_fonts().into_iter().next() else {
            return;
        };
        let op = EditOp::Text {
            text: "测试 Wide annotation".into(),
            font,
            font_index: 0,
            x: 40,
            y: 50,
            size: 32,
            color: [255, 255, 255, 255],
            angle_tenths: 0,
            opacity: 100,
            style: mira_core::edit::TextStyle::default(),
        };
        let (x, y, w, h) = annotation_bounds(&op).unwrap();
        assert_eq!((x, y), (40.0, 50.0));
        assert!(w > 64.0 && h >= 32.0);
        assert!(annotation_hit(&op, (x + w - 1.0, y + h * 0.5), 1.0));
        assert!(!annotation_hit(&op, (x + w + 2.0, y + h * 0.5), 1.0));
    }

    #[test]
    fn hollow_annotations_are_selectable_without_covering_other_marks() {
        let mut editor = EditSession::new(image::RgbaImage::new(200, 180));
        let color = [0, 0, 255, 255];
        editor.doc.apply(EditOp::AnnotateLine {
            start: (45, 80),
            end: (125, 80),
            ends: mira_core::edit::ArrowEnds::None,
            color,
            thickness: 4,
            dashed: false,
        }).unwrap();
        for shape in [AnnotationShape::Rectangle, AnnotationShape::Ellipse] {
            editor.doc.apply(EditOp::AnnotateShape {
                rect: CropRect::new(25, 20, 140, 120).unwrap(),
                shape,
                color,
                thickness: 4,
                fill: None,
                dashed: false,
            }).unwrap();
        }
        let line = editor.annotation_at((80.0, 80.0), 2.0).unwrap();
        assert_eq!(line.index, 0);
        assert!(!line.interior);
        let circle = editor.annotation_at((80.0, 60.0), 2.0).unwrap();
        assert_eq!(circle.index, 2);
        assert!(circle.interior);
        let rect = editor.annotation_at((40.0, 32.0), 2.0).unwrap();
        assert_eq!(rect.index, 1);
        assert!(rect.interior);
        editor.doc.remove_op(circle.index).unwrap();
        assert_eq!(editor.annotation_at((80.0, 60.0), 2.0).unwrap().index, 1);
        editor.doc.undo().unwrap();
        assert_eq!(editor.annotation_at((80.0, 60.0), 2.0).unwrap().index, 2);
    }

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
