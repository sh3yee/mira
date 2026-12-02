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
    MAX_MOSAIC_RADIUS, MAX_STRAIGHTEN_TENTHS, ROUNDED_RADIUS_RATIO, ToneParams, export,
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

    fn from_shape(shape: AnnotationShape) -> Self {
        match shape {
            AnnotationShape::Rectangle => AnnotateKind::Rectangle,
            AnnotationShape::Ellipse => AnnotateKind::Ellipse,
            AnnotationShape::Line => AnnotateKind::Line,
            AnnotationShape::Arrow => AnnotateKind::Arrow,
            AnnotationShape::Cross => AnnotateKind::Cross,
            AnnotationShape::Check => AnnotateKind::Check,
            AnnotationShape::Question => AnnotateKind::Question,
            AnnotationShape::Number => AnnotateKind::Number,
            AnnotationShape::Flag => AnnotateKind::Flag,
            AnnotationShape::Text => AnnotateKind::Text,
        }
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
    "严禁复制",
    "严禁复制",
    "严禁复制",
    "严禁复制",
];

const BASIC_FILTERS: [&str; 25] = [
    "原图", "自然", "暖光", "冷调", "黑白", "褪色", "质感", "ins白", "明亮", "甜美", "日系",
    "港风", "大海", "阳光", "秋日", "乐园", "强对比", "黑白色", "柔和", "灰度", "鲜艳", "奶油",
    "美味", "野餐", "更多滤镜",
];

const CREATIVE_FILTERS: [&str; 15] = [
    "粘土动画", "水彩手绘", "卡通动漫", "平面插画", "绘本插画", "立体折纸", "铅笔素描",
    "炫彩油画", "国风水墨", "赛博朋克", "彩色速写", "毕加索", "粉彩绘画", "星辰幻想", "童话故事",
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

const ERASE_ACTIONS: [&str; 6] = ["去水印", "去手写", "去阴影", "去黑边", "去屏纹", "背景虚化"];

const CLARITY_TYPES: [&str; 4] = ["通用", "文本", "人像", "图纸"];

const CLARITY_ACTIONS: [(&str, [&str; 4]); 3] = [
    ("文本", ["画面柔和", "提升亮度", "黑白强化", "灰度提升"]),
    ("人像", ["人像美颜", "肤色修正", "老照片上色", "亮度增强"]),
    ("图纸", ["线条增强", "色彩增强", "屏纹去除", "去除杂色"]),
];

const ANNOTATION_COLORS: [(&str, [u8; 4]); 6] = [
    ("红", [232, 64, 58, 255]),
    ("橙", [243, 156, 18, 255]),
    ("黄", [247, 203, 55, 255]),
    ("绿", [39, 174, 96, 255]),
    ("蓝", [73, 91, 247, 255]),
    ("黑", [30, 31, 34, 255]),
];

const ANNOTATION_WIDTHS: [u32; 4] = [4, 8, 16, 32];

fn annotation_color(color: [u8; 4]) -> Hsla {
    Hsla::from(gpui::rgba(u32::from_be_bytes(color)))
}

fn with_alpha(color: [u8; 4], alpha: u8) -> [u8; 4] {
    [color[0], color[1], color[2], alpha]
}

/// 载入系统里的中文字体，供标注/水印把文字真正画进图像。
fn load_ui_font() -> Option<Arc<Vec<u8>>> {
    for path in [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            return Some(Arc::new(bytes));
        }
    }
    None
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

impl ResizeField {
    fn label(self) -> &'static str {
        match self {
            ResizeField::Width => "宽",
            ResizeField::Height => "高",
        }
    }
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
    annotate_kind: AnnotateKind,
    annotate_shape: AnnotationShape,
    annotate_color: [u8; 4],
    annotate_thickness: u32,
    annotate_fill: bool,
    annotate_dashed: bool,
    text_size: u32,
    text_bold: bool,
    annotate_rect: Option<CropRectF>,
    annotate_drag: Option<(f32, f32)>,
    annotate_points: Vec<(f32, f32)>,
    /// 当前选中的标注对象（历史操作下标）；属性条改动会回写到它。
    selected_annotation: Option<usize>,
    text_edit: Option<TextEdit>,
    font: Option<Arc<Vec<u8>>>,
    mosaic_size: u32,
    mosaic_input: Option<Entity<TextInput>>,
    mosaic_mode: BrushMode,
    mosaic_style: usize,
    mosaic_auto: bool,
    mosaic_block: u32,
    mosaic_rect: Option<CropRectF>,
    mosaic_drag: Option<(f32, f32)>,
    mosaic_points: Vec<(f32, f32)>,
    /// 进入马赛克工具时的画布快照，橡皮擦从这里取回原像素。
    mosaic_baseline: Option<RgbaImage>,
    straighten_angle: f32,
    straighten_input: Option<Entity<TextInput>>,
    clarity_tab: usize,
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
    texture_generation: u64,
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
enum ToneField {
    Strength,
    Brightness,
    Contrast,
    Saturation,
    Temperature,
    Tint,
    Opacity,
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
            annotate_kind: AnnotateKind::Rectangle,
            annotate_shape: AnnotationShape::Rectangle,
            annotate_color: ANNOTATION_COLORS[0].1,
            text_size: 32,
            text_bold: false,
            annotate_thickness: 16,
            annotate_fill: false,
            annotate_dashed: false,
            annotate_rect: None,
            annotate_drag: None,
            annotate_points: Vec::new(),
            selected_annotation: None,
            text_edit: None,
            font: load_ui_font(),
            mosaic_size: 20,
            mosaic_input: None,
            mosaic_mode: BrushMode::Paint,
            mosaic_style: 0,
            mosaic_auto: false,
            mosaic_block: MOSAIC_STYLES[0],
            mosaic_rect: None,
            mosaic_drag: None,
            mosaic_points: Vec::new(),
            mosaic_baseline: None,
            straighten_angle: 0.0,
            straighten_input: None,
            clarity_tab: 0,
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

/// 标注对象在图片坐标系里的包围盒 (x, y, w, h)。
fn annotation_bounds(op: &EditOp) -> Option<(f32, f32, f32, f32)> {
    match op {
        EditOp::AnnotateShape { rect, .. } => Some((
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
            Some((left - pad, top - pad, right - left + pad * 2.0, bottom - top + pad * 2.0))
        }
        EditOp::Text {
            text, x, y, size, ..
        } => {
            let width = text
                .chars()
                .map(|c| if c.is_ascii() { 0.58 } else { 1.0 })
                .sum::<f32>()
                * *size as f32;
            Some((*x as f32, *y as f32, width.max(4.0), *size as f32 * 1.25))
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
        EditOp::AnnotateStroke { points, thickness, .. } => {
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
            if w <= 80.0 && h <= 80.0 || matches!(op, EditOp::Text { .. }) {
                return true;
            }
            let inner = 8.0 + tolerance;
            !(px > x + inner && py > y + inner && px < x + w - inner && py < y + h - inner)
        }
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
        if std::env::var_os("MIRA_DEBUG").is_some() {
            eprintln!("EDIT-SELECT-TOOL {tool:?}");
        }
        if self.watermark_input.is_some() {
            self.commit_watermark_input(None, cx);
        }
        if self.watermark_number_input.is_some() {
            self.commit_watermark_number(None, cx);
        }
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
            editor.annotate_rect = None;
            editor.annotate_drag = None;
            editor.annotate_points.clear();
            editor.selected_annotation = None;
            editor.mosaic_rect = None;
            editor.mosaic_drag = None;
            editor.mosaic_points.clear();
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
        self.rotate_free_op_index = None;
        let keeps_selection = matches!(
            &op,
            EditOp::AnnotateShape { .. } | EditOp::AnnotateStroke { .. } | EditOp::Text { .. }
        );
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match editor.doc.apply(op) {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.crop_input = None;
            editor.mosaic_input = None;
            editor.text_edit = None;
                editor.annotate_rect = None;
                editor.annotate_drag = None;
                if !keeps_selection {
                    editor.selected_annotation = None;
                }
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
                editor.mosaic_rect = None;
                editor.mosaic_drag = None;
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

    fn set_crop_tab(&mut self, tab: CropTab, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.crop_tab = tab;
        }
        cx.notify();
    }

    fn select_crop_preset(&mut self, index: usize, cx: &mut Context<Self>) {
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
                editor.crop = Some(centered_aspect_crop(bounds, ratio));
            }
        }
        editor.crop_drag = None;
        cx.notify();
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

    fn adjust_mosaic_size(&mut self, delta: i32, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            let next = editor.mosaic_size as i32 + delta;
            editor.mosaic_size = next.clamp(1, MAX_MOSAIC_RADIUS as i32) as u32;
        }
        cx.notify();
    }

    fn upload_asset(&mut self, watermark: bool, cx: &mut Context<Self>) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp", "gif"])
            .pick_file()
        else {
            return;
        };
        let Ok(image) = image::open(&path) else {
            self.toast = Some("无法读取所选图片".to_owned());
            cx.notify();
            return;
        };
        let source = image.to_rgba8();
        let op = {
            let Some(editor) = self.editor.as_ref() else {
                return;
            };
            let (doc_width, doc_height) = editor.doc.dimensions();
            let max_width = (doc_width / 3).max(32);
            let max_height = (doc_height / 3).max(32);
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
            let Some(rect) = CropRect::new(x, y, width, height) else {
                return;
            };
            EditOp::PastePatch {
                rect,
                pixels: scaled.as_raw().clone(),
            }
        };
        self.apply_edit_op(op, cx);
        self.toast = Some(if watermark {
            "图片水印已插入".to_owned()
        } else {
            "素材已插入".to_owned()
        });
        cx.notify();
    }

    fn select_watermark_template(&mut self, index: usize, cx: &mut Context<Self>) {
        self.watermark_selected = Some(index);
        if index == 0 {
            self.upload_asset(true, cx);
            return;
        }
        if index == 1 {
            if self.watermark_text.trim().is_empty() {
                self.watermark_text = "文本水印".to_owned();
            }
            self.watermark_tile = true;
            self.watermark_size = 32;
            self.watermark_opacity = 100;
            self.watermark_angle = -15;
            self.watermark_spacing = 133;
        } else {
            self.watermark_text = WATERMARK_TEMPLATES[index].to_owned();
            self.watermark_tile = false;
            self.watermark_angle = -15;
            self.watermark_size = 64;
            self.watermark_opacity = 35;
        }
        self.apply_watermark(cx);
    }

    fn apply_watermark(&mut self, cx: &mut Context<Self>) {
        let op = {
            let Some(editor) = self.editor.as_ref() else {
                return;
            };
            let Some(font) = editor.font.clone() else {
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
            Ok(value) => self.set_watermark_field(field, value as i16, cx),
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
        if let Some(editor) = self.editor.as_mut() {
            if editor.add_section == section && editor.add_open {
                editor.add_open = false;
                editor.mosaic_baseline = None;
                editor.annotate_points.clear();
                editor.mosaic_points.clear();
            } else {
                editor.add_section = section;
                editor.add_open = true;
                editor.annotate_rect = None;
                editor.annotate_drag = None;
                editor.annotate_points.clear();
                editor.mosaic_rect = None;
                editor.mosaic_drag = None;
                editor.mosaic_points.clear();
                editor.mosaic_baseline = if section == AddSection::Mosaic {
                    Some(editor.doc.working().clone())
                } else {
                    None
                };
            }
        }
        cx.notify();
    }

    fn open_add_section(&mut self, section: AddSection, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.add_section = section;
            editor.add_open = true;
            editor.annotate_rect = None;
            editor.annotate_drag = None;
            editor.annotate_points.clear();
            editor.mosaic_rect = None;
            editor.mosaic_drag = None;
            editor.mosaic_points.clear();
            editor.mosaic_baseline = if section == AddSection::Mosaic {
                Some(editor.doc.working().clone())
            } else {
                None
            };
        }
        cx.notify();
    }

    fn set_annotate_kind(&mut self, kind: AnnotateKind, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_kind = kind;
            editor.annotate_shape = kind.shape().unwrap_or(AnnotationShape::Rectangle);
            editor.annotate_rect = None;
            editor.annotate_drag = None;
            editor.annotate_points.clear();
        }
        cx.notify();
    }

    fn set_annotate_shape(&mut self, shape: AnnotationShape, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_shape = shape;
            editor.annotate_kind = AnnotateKind::from_shape(shape);
        }
        cx.notify();
    }

    fn set_mosaic_size(&mut self, size: u32, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.mosaic_size = size.clamp(1, MAX_MOSAIC_RADIUS);
        }
        cx.notify();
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

    fn set_mosaic_auto(&mut self, auto: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.mosaic_auto = auto;
        }
        if auto {
            self.toast = Some("自动打码需要登录并联网，当前版本暂不可用".to_owned());
        }
        cx.notify();
    }

    fn set_annotate_color(&mut self, color: [u8; 4], cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_color = color;
        }
        self.refresh_selected_annotation(cx);
        cx.notify();
    }

    fn set_annotate_thickness(&mut self, thickness: u32, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_thickness = thickness.clamp(1, MAX_ANNOTATION_THICKNESS);
        }
        self.refresh_selected_annotation(cx);
        cx.notify();
    }

    fn set_annotate_fill(&mut self, fill: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_fill = fill;
        }
        self.refresh_selected_annotation(cx);
        cx.notify();
    }

    fn set_annotate_dashed(&mut self, dashed: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_dashed = dashed;
        }
        self.refresh_selected_annotation(cx);
        cx.notify();
    }

    fn set_text_size(&mut self, size: u32, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.text_size = size.clamp(12, 256);
        }
        self.refresh_selected_annotation(cx);
        cx.notify();
    }

    fn toggle_text_bold(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.as_mut() {
            editor.text_bold = !editor.text_bold;
        }
        self.refresh_selected_annotation(cx);
        cx.notify();
    }

    fn select_last_annotation(&mut self) {
        if let Some(editor) = self.editor.as_mut() {
            let Some(index) = editor.doc.op_count().checked_sub(1) else {
                return;
            };
            if matches!(
                editor.doc.ops().get(index),
                Some(EditOp::AnnotateShape { .. })
                    | Some(EditOp::AnnotateStroke { .. })
                    | Some(EditOp::Text { .. })
            ) {
                editor.selected_annotation = Some(index);
            }
        }
    }

    /// 把属性条当前的颜色/线宽/字号/字重回写到选中的标注对象。
    fn refresh_selected_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(index) = editor.selected_annotation else {
            return;
        };
        let Some(op) = editor.doc.ops().get(index).cloned() else {
            editor.selected_annotation = None;
            return;
        };
        let color = editor.annotate_color;
        let thickness = editor.annotate_thickness;
        let text_size = editor.text_size;
        let text_bold = editor.text_bold;
        let text_fill = editor.annotate_fill;
        let text_dashed = editor.annotate_dashed;
        let next = match op {
            EditOp::AnnotateShape { rect, shape, .. } => EditOp::AnnotateShape {
                rect,
                shape,
                color,
                thickness,
                fill: if text_fill {
                    Some(with_alpha(color, 90))
                } else {
                    None
                },
                dashed: text_dashed,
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
            } => EditOp::Text {
                text,
                font,
                font_index,
                x,
                y,
                size: text_size,
                color,
                angle_tenths,
                opacity,
                bold: text_bold,
            },
            _ => return,
        };
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match editor.doc.replace_op(index, next) {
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

    fn delete_selected_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(index) = editor.selected_annotation.take() else {
            return;
        };
        let removable = matches!(
            editor.doc.ops().get(index),
            Some(EditOp::AnnotateShape { .. })
                | Some(EditOp::AnnotateStroke { .. })
                | Some(EditOp::Text { .. })
        );
        if !removable {
            cx.notify();
            return;
        }
        match editor.doc.remove_op(index) {
            Ok(()) => {
                self.refresh_edit_texture(cx);
                self.toast = Some("已删除标注，可按 Ctrl+Z 撤销".to_owned());
            }
            Err(error) => self.toast = Some(error.to_string()),
        }
        cx.notify();
    }

    fn apply_annotation(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let dimensions = editor.doc.dimensions();
        let color = editor.annotate_color;
        let thickness = editor.annotate_thickness;
        if editor.annotate_kind == AnnotateKind::Brush {
            if editor.annotate_points.len() < 2 {
                self.toast = Some("请先在图上涂抹".to_owned());
                cx.notify();
                return;
            }
            let points = editor
                .annotate_points
                .iter()
                .map(|(x, y)| {
                    (
                        x.round().clamp(0.0, dimensions.0 as f32) as u32,
                        y.round().clamp(0.0, dimensions.1 as f32) as u32,
                    )
                })
                .collect();
            self.apply_edit_op(
                EditOp::AnnotateStroke {
                    points,
                    color,
                    thickness,
                },
                cx,
            );
            self.select_last_annotation();
            if let Some(editor) = self.editor.as_mut() {
                editor.annotate_points.clear();
                editor.annotate_rect = None;
                editor.annotate_drag = None;
            }
            return;
        }
        let Some(selection) = editor.annotate_rect else {
            self.toast = Some("请先在图上框选标注区域".to_owned());
            cx.notify();
            return;
        };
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
        let Some(shape) = editor.annotate_kind.shape() else {
            return;
        };
        self.apply_edit_op(
            EditOp::AnnotateShape {
                rect,
                shape,
                color,
                thickness,
                fill: if editor.annotate_fill {
                    Some(with_alpha(color, 90))
                } else {
                    None
                },
                dashed: editor.annotate_dashed,
            },
            cx,
        );
        self.select_last_annotation();
        if let Some(editor) = self.editor.as_mut() {
            editor.annotate_points.clear();
            editor.annotate_rect = None;
            editor.annotate_drag = None;
        }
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
        if editor.mosaic_points.is_empty() {
            self.toast = Some("请先在图上涂抹".to_owned());
            cx.notify();
            return;
        }
        let dimensions = editor.doc.dimensions();
        let points: Vec<(u32, u32)> = editor
            .mosaic_points
            .iter()
            .map(|(x, y)| {
                (
                    x.round().clamp(0.0, dimensions.0 as f32) as u32,
                    y.round().clamp(0.0, dimensions.1 as f32) as u32,
                )
            })
            .collect();
        if editor.mosaic_mode == BrushMode::Erase {
            let Some(baseline) = editor.mosaic_baseline.as_ref() else {
                self.toast = Some("没有可恢复的原始像素".to_owned());
                cx.notify();
                return;
            };
            let radius = editor.mosaic_size as i64;
            let mut left = dimensions.0 as i64;
            let mut top = dimensions.1 as i64;
            let mut right = 0i64;
            let mut bottom = 0i64;
            for (x, y) in &points {
                left = left.min(*x as i64 - radius);
                top = top.min(*y as i64 - radius);
                right = right.max(*x as i64 + radius);
                bottom = bottom.max(*y as i64 + radius);
            }
            let rect = CropRect::from_f32(
                left.max(0) as f32,
                top.max(0) as f32,
                (right - left).max(1) as f32,
                (bottom - top).max(1) as f32,
                dimensions,
            );
            let Some(rect) = rect else {
                cx.notify();
                return;
            };
            let mut pixels = Vec::with_capacity(rect.width as usize * rect.height as usize * 4);
            for y in rect.y..rect.y + rect.height {
                for x in rect.x..rect.x + rect.width {
                    let pixel = baseline.get_pixel(x, y);
                    pixels.extend_from_slice(&pixel.0);
                }
            }
            self.apply_edit_op(EditOp::PastePatch { rect, pixels }, cx);
            if let Some(editor) = self.editor.as_mut() {
                editor.mosaic_points.clear();
                editor.mosaic_drag = None;
                editor.mosaic_rect = None;
            }
            return;
        }
        let radius = editor.mosaic_size.clamp(1, MAX_MOSAIC_RADIUS);
        let block = editor.mosaic_block.max(2);
        self.apply_edit_op(
            EditOp::MosaicBrush {
                points,
                radius,
                block,
            },
            cx,
        );
        if let Some(editor) = self.editor.as_mut() {
            editor.mosaic_points.clear();
            editor.mosaic_drag = None;
            editor.mosaic_rect = None;
        }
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
        let input = cx.new(|cx| TextInput::new(value.to_string(), color, cx));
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
        let Ok(value) = text.parse::<u32>() else {
            self.toast = Some("请输入有效的裁剪尺寸".to_owned());
            if let Some(window) = window {
                window.focus(&self.focus);
            }
            cx.notify();
            return;
        };
        if value == 0 {
            self.toast = Some("裁剪尺寸需要大于 0".to_owned());
            if let Some(window) = window {
                window.focus(&self.focus);
            }
            cx.notify();
            return;
        }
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
                    crop.height = (crop.width / ratio).clamp(1.0, doc_height as f32);
                }
            }
            CropField::Height => {
                crop.height = value.min(doc_height as u32) as f32;
                if editor.crop_lock {
                    crop.width = (crop.height * ratio).clamp(1.0, doc_width as f32);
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_annotation_text(None, cx);
        let color = Hsla::from(rgb(Palette::for_window(window.appearance()).text));
        let input = cx.new(|cx| TextInput::new("文字".to_owned(), color, cx));
        window.focus(&input.read(cx).focus_handle());
        if let Some(editor) = self.editor.as_mut() {
            editor.text_edit = Some(TextEdit { input, anchor });
            editor.annotate_rect = None;
            editor.annotate_drag = None;
        }
        cx.notify();
    }

    fn commit_annotation_text(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(state) = editor.text_edit.take() else {
            return;
        };
        let text = state.input.read(cx).text().trim().to_owned();
        if text.is_empty() {
            if let Some(window) = window {
                window.focus(&self.focus);
            }
            cx.notify();
            return;
        }
        let Some(font) = editor.font.clone() else {
            self.toast = Some("未找到可用的中文字体".to_owned());
            if let Some(window) = window {
                window.focus(&self.focus);
            }
            cx.notify();
            return;
        };
        let (text_size, text_bold) = self
            .editor
            .as_ref()
            .map(|editor| (editor.text_size, editor.text_bold))
            .unwrap_or((32, false));
        let op = {
            let Some(editor) = self.editor.as_ref() else {
                return;
            };
            let (width, height) = editor.doc.dimensions();
            let x = (state.anchor.0.round() as i32).clamp(0, width.saturating_sub(1) as i32);
            let y = (state.anchor.1.round() as i32).clamp(0, height.saturating_sub(1) as i32);
            EditOp::Text {
                text,
                font,
                font_index: 0,
                x,
                y,
                size: text_size,
                color: editor.annotate_color,
                angle_tenths: 0,
                opacity: 100,
                bold: text_bold,
            }
        };
        self.apply_edit_op(op, cx);
        self.select_last_annotation();
        if let Some(window) = window {
            window.focus(&self.focus);
        }
        cx.notify();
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
                editor.annotate_rect = None;
                editor.annotate_drag = None;
                editor.selected_annotation = None;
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
                editor.annotate_rect = None;
                editor.annotate_drag = None;
                editor.selected_annotation = None;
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
        let annotation_mode = self.editor.as_ref().is_some_and(|editor| {
            editor.tool == EditTool::Add
                && editor.add_open
                && editor.add_section == AddSection::Annotate
        });
        if annotation_mode {
            let tolerance = 6.0 / geom.scale.max(0.05);
            let hit = self.editor.as_ref().and_then(|editor| {
                editor
                    .doc
                    .ops()
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, op)| annotation_hit(op, image_point, tolerance))
                    .map(|(index, _)| index)
            });
            if let Some(index) = hit {
                let op = self
                    .editor
                    .as_ref()
                    .and_then(|editor| editor.doc.ops().get(index))
                    .cloned();
                if let Some(editor) = self.editor.as_mut() {
                    editor.selected_annotation = Some(index);
                    let fill_active = matches!(
                        &op,
                        Some(EditOp::AnnotateShape { fill: Some(_), .. })
                    );
                    let dashed_active = matches!(
                        &op,
                        Some(EditOp::AnnotateShape { dashed: true, .. })
                    );
                    match op {
                        Some(EditOp::AnnotateShape {
                            color, thickness, ..
                        })
                        | Some(EditOp::AnnotateStroke {
                            color, thickness, ..
                        }) => {
                            editor.annotate_color = color;
                            editor.annotate_thickness = thickness;
                            editor.annotate_fill = fill_active;
                            editor.annotate_dashed = dashed_active;
                        }
                        Some(EditOp::Text {
                            color,
                            size,
                            bold,
                            ..
                        }) => {
                            editor.annotate_color = color;
                            editor.text_size = size;
                            editor.text_bold = bold;
                        }
                        _ => {}
                    }
                    editor.annotate_rect = None;
                    editor.annotate_drag = None;
                    editor.annotate_points.clear();
                }
                self.toast = None;
                cx.notify();
                return;
            }
            if let Some(editor) = self.editor.as_mut() {
                editor.selected_annotation = None;
            }
        }
        let annotation_text = self.editor.as_ref().is_some_and(|editor| {
            editor.tool == EditTool::Add
                && editor.add_open
                && editor.add_section == AddSection::Annotate
                && editor.annotate_kind == AnnotateKind::Text
        });
        if annotation_text {
            self.begin_annotation_text(image_point, window, cx);
            return;
        }
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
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
                        let size = 64.0;
                        let bounds = editor.dimensions();
                        editor.annotate_rect = Some(CropRectF::from_edges(
                            image_point.0 - size * 0.5,
                            image_point.1 - size * 0.5,
                            image_point.0 + size * 0.5,
                            image_point.1 + size * 0.5,
                            bounds,
                        ));
                        editor.annotate_drag = None;
                    } else {
                        editor.annotate_drag = Some(image_point);
                        editor.annotate_rect = Some(CropRectF {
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
                AddSection::Mosaic => {
                    editor.mosaic_drag = Some(image_point);
                    editor.mosaic_points.clear();
                    editor.mosaic_points.push(image_point);
                    editor.mosaic_rect = Some(CropRectF {
                        x: image_point.0,
                        y: image_point.1,
                        width: 0.0,
                        height: 0.0,
                    });
                    self.toast = None;
                    cx.notify();
                    return;
                }
                AddSection::Material | AddSection::Watermark => {}
            }
        }
        if editor.tool != EditTool::Adjust {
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
            let current = geom.screen_to_image_clamped(now);
            let bounds = (
                editor.doc.width() as f32,
                editor.doc.height() as f32,
            );
            if let Some(start) = editor.annotate_drag {
                editor.annotate_rect = Some(CropRectF::from_points(start, current, bounds));
                changed = true;
            } else if editor.annotate_kind == AnnotateKind::Brush
                && !editor.annotate_points.is_empty()
            {
                if editor
                    .annotate_points
                    .last()
                    .is_none_or(|last| (last.0 - current.0).hypot(last.1 - current.1) >= 1.0)
                {
                    editor.annotate_points.push(current);
                    changed = true;
                }
            }
            if let Some(_start) = editor.mosaic_drag {
                if editor
                    .mosaic_points
                    .last()
                    .is_none_or(|last| (last.0 - current.0).hypot(last.1 - current.1) >= 1.0)
                {
                    editor.mosaic_points.push(current);
                    let (mut left, mut top, mut right, mut bottom) =
                        (current.0, current.1, current.0, current.1);
                    for point in &editor.mosaic_points {
                        left = left.min(point.0);
                        top = top.min(point.1);
                        right = right.max(point.0);
                        bottom = bottom.max(point.1);
                    }
                    editor.mosaic_rect =
                        Some(CropRectF::from_edges(left, top, right, bottom, bounds));
                    changed = true;
                }
            }
            if let Some(drag) = editor.crop_drag {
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
        let mut commit_annotation = false;
        let mut commit_mosaic = false;
        if editor.tool == EditTool::Add && editor.add_open {
            match editor.add_section {
                AddSection::Annotate => {
                    if editor.annotate_kind == AnnotateKind::Brush {
                        commit_annotation = editor.annotate_points.len() >= 2;
                    } else if editor.annotate_drag.take().is_some()
                        || editor.annotate_rect.is_some()
                    {
                        if editor
                            .annotate_rect
                            .map(CropRectF::is_tiny)
                            .unwrap_or(true)
                        {
                            editor.annotate_rect = None;
                        } else {
                            commit_annotation = true;
                        }
                    }
                }
                AddSection::Mosaic => {
                    commit_mosaic = editor.mosaic_drag.take().is_some()
                        && !editor.mosaic_points.is_empty();
                    editor.mosaic_rect = None;
                }
                AddSection::Material | AddSection::Watermark => {}
            }
        }
        editor.crop_drag = None;
        if editor.crop.map(CropRectF::is_tiny).unwrap_or(false) {
            editor.crop = None;
        }
        if commit_annotation {
            self.apply_annotation(cx);
        } else if commit_mosaic {
            self.apply_mosaic(cx);
        } else {
            cx.notify();
        }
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
        if self
            .editor
            .as_ref()
            .and_then(|editor| editor.text_edit.as_ref())
            .is_some()
        {
            match event.keystroke.key.as_str() {
                "escape" => self.cancel_annotation_text(window, cx),
                "enter" => self.commit_annotation_text(Some(window), cx),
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
            "escape" => {
                let deselected = self
                    .editor
                    .as_mut()
                    .map(|editor| editor.selected_annotation.take().is_some())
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
            .map(|editor| {
                editor.resize_input.is_some()
                    || editor.straighten_input.is_some()
                    || editor.crop_input.is_some()
                    || editor.mosaic_input.is_some()
                    || editor.text_edit.is_some()
            })
            .unwrap_or(false)
            || self.watermark_input.is_some()
            || self.watermark_number_input.is_some();
        if !editing_text {
            window.focus(&self.focus);
        }
        self.sync_edit_view();

        let editor_ready = self.editor.is_some();
        let canvas_layer = self.render_edit_canvas(palette, cx);
        let crop_layer = self.render_crop_overlay(palette);
        let annotate_layer = self.render_annotate_overlay();
        let annotation_selection = self.render_annotation_selection(palette);
        let mosaic_layer = self.render_mosaic_overlay();
        let annotation_bar = self.render_annotation_property_bar(palette, cx);
        let text_editor = self.render_annotation_text_editor(palette);
        let crop_confirm = self.render_crop_confirm_bar(palette, cx);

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
            .cursor(if matches!(editor.tool, EditTool::Add | EditTool::Adjust) {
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
            .unwrap_or(EditTool::Add);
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
            .unwrap_or(EditTool::Add);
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
                .child(
                    svg()
                        .path(icons::icon_path(kind.icon()))
                        .size(px(20.))
                        .text_color(rgb(if selected {
                            palette.accent
                        } else {
                            palette.text
                        })),
                );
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
        for (section_index, title) in ["图片", "图标", "边框"].iter().enumerate() {
            let row = div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(palette.text))
                        .child(*title),
                )
                .child(
                    div()
                        .id(("material-more", section_index))
                        .text_size(px(11.))
                        .text_color(rgb(palette.faint))
                        .cursor(CursorStyle::PointingHand)
                        .child("查看更多")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toast = Some("更多素材需要登录并联网，当前版本暂不可用".to_owned());
                            cx.notify();
                        })),
                );
            body = body.child(row);
            let mut grid = div().flex().flex_wrap().gap(px(8.));
            for index in 0..6 {
                grid = grid.child(
                    div()
                        .id(("material-empty", section_index * 6 + index))
                        .w(px(78.))
                        .h(px(58.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .bg(tint(palette.text, 0.035))
                        .text_size(px(10.))
                        .text_color(rgb(palette.faint))
                        .child("暂无"),
                );
            }
            body = body.child(grid);
        }
        body.into_any_element()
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
                    .flex()
                    .gap(px(8.))
                    .child(text_box)
                    .child(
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
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toast = Some("已收藏当前水印（本次会话）".to_owned());
                        cx.notify();
                    })),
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
        let steps = (max - min).max(1);
        let position = (value - min).clamp(0, steps);
        let track = div()
            .h(px(4.))
            .flex_1()
            .flex()
            .rounded_full()
            .overflow_hidden()
            .children((0..=steps).map(|step| {
                let filled = step <= position;
                let target = min + step;
                div()
                    .id(("watermark-step", field as usize * 400 + step as usize))
                    .flex_1()
                    .h_full()
                    .bg(rgb(if filled { palette.accent } else { palette.panel_border }))
                    .cursor(CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_watermark_field(field, target, cx);
                    }))
                    .on_mouse_move(cx.listener(
                        move |this, event: &MouseMoveEvent, _, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                this.set_watermark_field(field, target, cx);
                            }
                        },
                    ))
            }));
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
        let auto = editor.mosaic_auto;
        let mut body = div().flex().flex_col().gap(px(10.)).px(px(16.)).pb(px(16.));

        let mut styles = div().flex().flex_wrap().gap(px(8.));
        for (index, block) in MOSAIC_STYLES.iter().enumerate() {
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
            let cell = (78.0f32 / 6.0).max(1.0);
            for row in 0..6 {
                let mut line = div().flex();
                for col in 0..6 {
                    let shade = 0xE6u32 - (((row + col + *block as usize / 6) % 4) as u32 * 0x12);
                    let color = (shade << 16) | (shade << 8) | shade;
                    line = line.child(div().w(px(cell)).h(px(cell)).bg(rgb(color)));
                }
                thumb = thumb.child(line);
            }
            styles = styles.child(thumb.on_click(cx.listener(move |this, _, _, cx| {
                this.set_mosaic_style(index, cx);
            })));
        }
        body = body.child(styles);

        body = body.child(
            div()
                .flex()
                .gap(px(6.))
                .child(
                    div()
                        .id("mosaic-brush")
                        .w(px(122.))
                        .h(px(26.))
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
                        .w(px(122.))
                        .h(px(26.))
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
                .child(
                    div()
                        .h(px(4.))
                        .flex_1()
                        .flex()
                        .rounded_full()
                        .overflow_hidden()
                        .children((0..MAX_MOSAIC_RADIUS).map(|step| {
                            let target = step + 1;
                            div()
                                .id(("mosaic-size-step", step as usize))
                                .flex_1()
                                .h_full()
                                .bg(rgb(if target <= size {
                                    palette.accent
                                } else {
                                    palette.panel_border
                                }))
                                .cursor(CursorStyle::PointingHand)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_mosaic_size(target, cx);
                                }))
                                .on_mouse_move(cx.listener(
                                    move |this, event: &MouseMoveEvent, _, cx| {
                                        if event.pressed_button == Some(MouseButton::Left) {
                                            this.set_mosaic_size(target, cx);
                                        }
                                    },
                                ))
                        })),
                ),
        );

        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(palette.text))
                        .child("自动打码"),
                )
                .child(
                    div()
                        .id("mosaic-auto")
                        .w(px(34.))
                        .h(px(18.))
                        .rounded(px(9.))
                        .bg(if auto { Hsla::from(rgb(palette.accent)) } else { tint(palette.text, 0.18) })
                        .p(px(2.))
                        .flex()
                        .justify_end()
                        .cursor(CursorStyle::PointingHand)
                        .child(
                            div()
                                .w(px(14.))
                                .h(px(14.))
                                .rounded(px(7.))
                                .bg(gpui::white()),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_mosaic_auto(!auto, cx);
                        })),
                ),
        );
        body.into_any_element()
    }

    fn render_adjust_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let tab = editor.crop_tab;
        let active_aspect = editor.crop_aspect;
        let active_shape = editor.crop_shape;
        let crop = editor.crop;
        let dimensions = editor.doc.dimensions();
        let preset = editor.crop_preset;

        let mut body = div().flex().flex_col().gap(px(10.)).px(px(16.)).pb(px(16.));
        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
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
                let crop_field = |field: CropField, value: u32, palette: Palette, cx: &mut Context<Self>| {
                    let active = editor
                        .crop_input
                        .as_ref()
                        .is_some_and(|state| state.field == field);
                    if active {
                        let input = editor
                            .crop_input
                            .as_ref()
                            .map(|state| state.input.clone())
                            .expect("active crop input");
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
                            .child(format!("{value}"))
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
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .child("像素"),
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
            body = body
                .child(self.render_straighten_row(palette, cx))
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(self.simple_action("自动矫正", "自动矫正待接入", palette, cx))
                        .child(self.simple_action("手动矫正", "手动矫正待接入", palette, cx)),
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
        let track = div()
            .h(px(4.))
            .flex_1()
            .flex()
            .rounded_full()
            .overflow_hidden()
            .children((-180i16..=180).map(|angle| {
                let filled = angle <= value;
                div()
                    .id(("rotate-angle-step", (angle + 180) as usize))
                    .flex_1()
                    .h_full()
                    .bg(rgb(if filled {
                        palette.accent
                    } else {
                        palette.panel_border
                    }))
                    .cursor(CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.apply_rotate_angle(angle, cx);
                    }))
                    .on_mouse_move(cx.listener(
                        move |this, event: &MouseMoveEvent, _, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                this.apply_rotate_angle(angle, cx);
                            }
                        },
                    ))
            }));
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
            match id {
                "adjust-rotate" => this.rotate_section_open = !this.rotate_section_open,
                "adjust-straighten" => {
                    this.straighten_section_open = !this.straighten_section_open
                }
                "adjust-resize" => this.resize_section_open = !this.resize_section_open,
                "adjust-expand" => this.ai_expand_open = !this.ai_expand_open,
                _ => {}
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
        let mut body = div().flex().flex_col().gap(px(10.)).px(px(16.)).pb(px(16.));
        body = body.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(palette.muted))
                .child("消除（手动）"),
        );
        let mut modes = div().flex().flex_wrap().gap(px(6.));
        for (index, label) in ERASE_MODES.iter().enumerate() {
            let active = index == 0;
            modes = modes.child(
                div()
                    .id(("erase-mode", index))
                    .w(px(62.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if active {
                        rgb(palette.accent)
                    } else {
                        rgb(palette.panel_border)
                    })
                    .bg(if active {
                        tint(palette.accent, 0.10)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(11.))
                    .text_color(rgb(if active {
                        palette.accent
                    } else {
                        palette.muted
                    }))
                    .child(*label),
            );
        }
        body = body.child(modes);
        body = body.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(palette.muted))
                .child("一键消除"),
        );
        let mut actions = div().flex().flex_wrap().gap(px(6.));
        for (index, label) in ERASE_ACTIONS.iter().enumerate() {
            actions = actions.child(
                div()
                    .id(("erase-action", index))
                    .w(px(80.))
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(palette.panel_border))
                    .text_size(px(11.))
                    .text_color(rgb(palette.text))
                    .cursor(CursorStyle::PointingHand)
                    .child(*label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toast = Some("消除能力待接入".to_owned());
                        cx.notify();
                    })),
            );
        }
        body = body.child(actions);
        body.into_any_element()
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
            let tile = if is_more {
                tint(palette.text, 0.05)
            } else {
                tint(palette.accent, 0.08 + (index % 5) as f32 * 0.035)
            };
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
                            .text_size(px(if is_more { 10. } else { 9. }))
                            .text_color(rgb(if selected {
                                palette.accent
                            } else {
                                palette.faint
                            }))
                            .child(if is_more {
                                svg()
                                    .path(icons::icon_path("more"))
                                    .size(px(16.))
                                    .text_color(rgb(if selected {
                                        palette.accent
                                    } else {
                                        palette.faint
                                    }))
                                    .into_any_element()
                            } else {
                                div().into_any_element()
                            }),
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
                .child("创意"),
        );
        let mut creative = div().flex().flex_wrap().gap(px(8.));
        for (index, label) in CREATIVE_FILTERS.iter().enumerate() {
            creative = creative.child(
                div()
                    .id(("filter-creative", index))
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
                            .bg(tint(palette.text, 0.05))
                            .border_1()
                            .border_color(rgb(palette.panel_border))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .w(px(28.))
                                    .h(px(28.))
                                    .rounded(px(8.))
                                    .bg(tint(palette.accent, 0.10)),
                            ),
                    )
                    .child(div().text_size(px(10.)).text_color(rgb(palette.muted)).child(*label))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toast = Some("创意滤镜由服务端下发，当前不可用".to_owned());
                        cx.notify();
                    })),
            );
        }
        body = body.child(creative);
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
        let steps = (max - min).max(1);
        let position = (value - min).clamp(0, steps);
        let track = div()
            .h(px(4.))
            .flex_1()
            .flex()
            .rounded_full()
            .overflow_hidden()
            .children((0..=steps).map(|step| {
                let filled = step <= position;
                let target = min + step;
                div()
                    .id(("tone-step", field as usize * 300 + step as usize))
                    .flex_1()
                    .h_full()
                    .bg(rgb(if filled { palette.accent } else { palette.panel_border }))
                    .cursor(CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_tone_field(field, target, cx);
                    }))
                    .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            this.set_tone_field(field, target, cx);
                        }
                    }))
            }));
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
                .child(disclosure_icon(rotate_open, 9., palette.faint)),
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
                .child(disclosure_icon(resize_open, 9., palette.faint)),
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
                    .child(if lock {
                        svg()
                            .path(icons::icon_path("check"))
                            .size(px(10.))
                            .text_color(rgb(palette.accent))
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    }),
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
                .on_click(cx.listener(|this, _, _, cx| {
                    this.apply_resize(cx);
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

    fn render_annotation_text_editor(&self, palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let text_edit = editor.text_edit.as_ref()?;
        let geom = self.edit_geom()?;
        let (left, top) = geom.image_to_screen(text_edit.anchor);
        Some(
            div()
                .absolute()
                .left(px(left.max(4.0)))
                .top(px((top - 6.0).max(BAR_H + 4.0)))
                .w(px(220.))
                .h(px(36.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .bg(rgb(palette.panel))
                .border_1()
                .border_color(rgb(palette.accent))
                .shadow_md()
                .text_size(px(13.))
                .text_color(rgb(palette.text))
                .child(text_edit.input.clone())
                .into_any_element(),
        )
    }

    fn render_annotation_property_bar(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Add
            || !editor.add_open
            || editor.add_section != AddSection::Annotate
        {
            return None;
        }
        let geom = self.edit_geom()?;
        let selected = editor
            .selected_annotation
            .and_then(|index| editor.doc.ops().get(index));
        let active_width = match selected {
            Some(EditOp::AnnotateShape { thickness, .. })
            | Some(EditOp::AnnotateStroke { thickness, .. }) => *thickness,
            _ => editor.annotate_thickness,
        };
        let active_color = match selected {
            Some(EditOp::AnnotateShape { color, .. })
            | Some(EditOp::AnnotateStroke { color, .. })
            | Some(EditOp::Text { color, .. }) => *color,
            _ => editor.annotate_color,
        };
        let active_fill = match selected {
            Some(EditOp::AnnotateShape { fill, .. }) => fill.is_some(),
            _ => editor.annotate_fill,
        };
        let active_dashed = match selected {
            Some(EditOp::AnnotateShape { dashed, .. }) => *dashed,
            _ => editor.annotate_dashed,
        };
        let is_text = editor.annotate_kind == AnnotateKind::Text
            || matches!(selected, Some(EditOp::Text { .. }));
        let text_size = match selected {
            Some(EditOp::Text { size, .. }) => *size,
            _ => editor.text_size,
        };
        let text_bold = match selected {
            Some(EditOp::Text { bold, .. }) => *bold,
            _ => editor.text_bold,
        };
        let bar_width = if is_text { 520.0 } else { 500.0 };
        let left = (geom.canvas_x + (geom.canvas_w - bar_width) * 0.5).max(8.0);
        let mut bar = div()
            .absolute()
            .left(px(left))
            .top(px(BAR_H + 8.0))
            .h(px(38.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(8.))
            .bg(rgb(palette.panel))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .shadow_md();
        if is_text {
            bar = bar
                .child(
                    div()
                        .h(px(26.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .rounded(px(5.))
                        .text_size(px(11.))
                        .text_color(rgb(palette.text))
                        .child("微软雅黑")
                        .child(disclosure_icon(false, 8., palette.faint)),
                )
                .child(div().w(px(1.)).h(px(20.)).bg(rgb(palette.panel_border)));
            for size in [24u32, 32, 48, 64] {
                let active = size == text_size;
                bar = bar.child(
                    div()
                        .id(("text-size", size as usize))
                        .w(px(28.))
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .bg(if active {
                            tint(palette.accent, 0.12)
                        } else {
                            Hsla::from(rgb(palette.panel))
                        })
                        .text_size(px(10.))
                        .text_color(rgb(if active {
                            palette.accent
                        } else {
                            palette.muted
                        }))
                        .cursor(CursorStyle::PointingHand)
                        .child(format!("{size}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_text_size(size, cx);
                        })),
                );
            }
            bar = bar.child(
                div()
                    .id("text-bold")
                    .w(px(26.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .bg(if text_bold {
                        tint(palette.accent, 0.12)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(if text_bold {
                        palette.accent
                    } else {
                        palette.text
                    }))
                    .cursor(CursorStyle::PointingHand)
                    .child("B")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_text_bold(cx);
                    })),
            );
            bar = bar.child(div().w(px(1.)).h(px(20.)).bg(rgb(palette.panel_border)));
            for (label, color) in ANNOTATION_COLORS {
                let active = color == active_color;
                bar = bar.child(
                    div()
                        .id(label)
                        .w(px(if active { 18.0 } else { 16.0 }))
                        .h(px(if active { 18.0 } else { 16.0 }))
                        .rounded_full()
                        .bg(annotation_color(color))
                        .border_2()
                        .border_color(if active {
                            rgb(palette.accent)
                        } else {
                            rgba(0x00000000)
                        })
                        .cursor(CursorStyle::PointingHand)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_annotate_color(color, cx);
                        })),
                );
            }
            return Some(bar.into_any_element());
        }
        bar = bar.child(
            div()
                .id("bar-line-style")
                .h(px(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded(px(5.))
                .text_size(px(11.))
                .text_color(rgb(palette.text))
                .cursor(CursorStyle::PointingHand)
                .child(if active_dashed { "虚线" } else { "实线" })
                .child(disclosure_icon(false, 8., palette.faint))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_annotate_dashed(!active_dashed, cx);
                })),
        );
        for width in ANNOTATION_WIDTHS {
            let active = width == active_width;
            bar = bar.child(
                div()
                    .id(("bar-width", width as usize))
                    .w(px(26.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .bg(if active {
                        tint(palette.accent, 0.12)
                    } else {
                        Hsla::from(rgb(palette.panel))
                    })
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(if active {
                        palette.accent
                    } else {
                        palette.muted
                    }))
                    .cursor(CursorStyle::PointingHand)
                    .child(format!("{width}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_annotate_thickness(width, cx);
                    })),
            );
        }
        bar = bar.child(
            div()
                .id("bar-fill")
                .w(px(26.))
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .bg(if active_fill {
                    tint(palette.accent, 0.12)
                } else {
                    Hsla::from(rgb(palette.panel))
                })
                .text_color(rgb(if active_fill {
                    palette.accent
                } else {
                    palette.muted
                }))
                .cursor(CursorStyle::PointingHand)
                .child(
                    svg()
                        .path(icons::icon_path("grid"))
                        .size(px(14.))
                        .text_color(rgb(if active_fill {
                            palette.accent
                        } else {
                            palette.muted
                        })),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_annotate_fill(!active_fill, cx);
                })),
        );
        bar = bar.child(div().w(px(1.)).h(px(20.)).bg(rgb(palette.panel_border)));
        for (label, color) in ANNOTATION_COLORS {
            let active = color == active_color;
            bar = bar.child(
                div()
                    .id(label)
                    .w(px(if active { 18.0 } else { 16.0 }))
                    .h(px(if active { 18.0 } else { 16.0 }))
                    .rounded_full()
                    .bg(annotation_color(color))
                    .border_2()
                    .border_color(if active {
                        rgb(palette.accent)
                    } else {
                        rgba(0x00000000)
                    })
                    .cursor(CursorStyle::PointingHand)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_annotate_color(color, cx);
                    })),
            );
        }
        Some(bar.into_any_element())
    }

    fn render_crop_confirm_bar(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Adjust || editor.crop.is_none() {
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
                        .on_click(cx.listener(|this, _, _, cx| this.reset_crop(cx))),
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

    fn render_annotate_overlay(&self) -> Option<AnyElement> {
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
        if editor.annotate_kind == AnnotateKind::Brush && editor.annotate_points.len() >= 2 {
            let points: Vec<(f32, f32)> = editor
                .annotate_points
                .iter()
                .map(|point| geom.image_to_screen(*point))
                .collect();
            let width = (editor.annotate_thickness as f32 * geom.scale).max(1.5);
            let color = annotation_color(editor.annotate_color);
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
                                if let Some(path) = polyline_path(&points, width) {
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
        let rect = editor.annotate_rect?;
        if rect.is_tiny() {
            return None;
        }
        let (sel_x, sel_y) = geom.image_to_screen((rect.x, rect.y));
        let sel_w = rect.width * geom.scale;
        let sel_h = rect.height * geom.scale;
        if sel_w < 1.0 || sel_h < 1.0 {
            return None;
        }
        let shape = match editor.annotate_shape {
            AnnotationShape::Ellipse => CropShape::Ellipse,
            _ => CropShape::Rectangle,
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

    fn render_annotation_selection(&self, palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Add
            || !editor.add_open
            || editor.add_section != AddSection::Annotate
        {
            return None;
        }
        let index = editor.selected_annotation?;
        let op = editor.doc.ops().get(index)?;
        let (x, y, w, h) = annotation_bounds(op)?;
        let geom = self.edit_geom()?;
        if geom.scale <= 0.0 || w <= 0.0 || h <= 0.0 {
            return None;
        }
        let (sx, sy) = geom.image_to_screen((x, y));
        let sw = w * geom.scale;
        let sh = h * geom.scale;
        let accent = rgb(palette.accent);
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
                            let rect = (sx, sy, sw, sh);
                            if let Some(path) =
                                shape_outline_path(CropShape::Rectangle, rect, 1.5)
                            {
                                window.paint_path(path, accent);
                            }
                            for (hx, hy) in [
                                (sx, sy),
                                (sx + sw * 0.5, sy),
                                (sx + sw, sy),
                                (sx, sy + sh * 0.5),
                                (sx + sw, sy + sh * 0.5),
                                (sx, sy + sh),
                                (sx + sw * 0.5, sy + sh),
                                (sx + sw, sy + sh),
                            ] {
                                if let Some(path) = filled_square_path(hx, hy, 4.0) {
                                    window.paint_path(path, accent);
                                }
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
        if editor.tool != EditTool::Add
            || !editor.add_open
            || editor.add_section != AddSection::Mosaic
        {
            return None;
        }
        let point = editor.mosaic_points.last()?;
        let geom = self.edit_geom()?;
        if geom.scale <= 0.0 {
            return None;
        }
        let radius = editor.mosaic_size as f32 * geom.scale;
        let diameter = (radius * 2.0).max(4.0);
        let (cx, cy) = geom.image_to_screen((point.0, point.1));
        Some(
            div()
                .absolute()
                .left(px(cx - radius))
                .top(px(cy - radius))
                .w(px(diameter))
                .h(px(diameter))
                .rounded_full()
                .border_1()
                .border_color(rgba(0x495bf7ff))
                .bg(rgba(0x495bf71c))
                .into_any_element(),
        )
    }

    fn render_crop_overlay(&self, _palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if editor.tool != EditTool::Adjust {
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

fn filled_square_path(cx: f32, cy: f32, half: f32) -> Option<gpui::Path<Pixels>> {
    let mut builder = PathBuilder::fill();
    builder.move_to(point(px(cx - half), px(cy - half)));
    builder.line_to(point(px(cx + half), px(cy - half)));
    builder.line_to(point(px(cx + half), px(cy + half)));
    builder.line_to(point(px(cx - half), px(cy + half)));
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
    use super::{
        ResizeUnit, annotation_bounds, annotation_hit,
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
        let font = std::sync::Arc::new(Vec::new());
        let op = EditOp::Text {
            text: "测试".into(),
            font,
            font_index: 0,
            x: 40,
            y: 50,
            size: 32,
            color: [255, 255, 255, 255],
            angle_tenths: 0,
            opacity: 100,
            bold: false,
        };
        let (x, y, w, h) = annotation_bounds(&op).unwrap();
        assert!(w >= 64.0 && h >= 32.0);
        assert!(annotation_hit(&op, (x + w * 0.5, y + h * 0.5), 1.0));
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
