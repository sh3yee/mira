use std::cell::Cell;
use std::rc::Rc;

use super::*;

/// WPS 图片编辑器的标准字号档位（含文字默认的 32）。
const FONT_SIZES: [u32; 14] = [12, 14, 16, 18, 20, 24, 28, 32, 36, 48, 64, 72, 96, 128];
const PROPERTY_COUNT: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Property {
    Font = 0,
    FontSize = 1,
    LineStyle = 2,
    StrokeWidth = 3,
    ArrowEnds = 4,
    MarkerSize = 5,
    TextColor = 6,
    StrokeColor = 7,
    FillColor = 8,
}

impl Property {
    fn label(self) -> &'static str {
        match self {
            Self::Font => "字体",
            Self::FontSize => "字号",
            Self::LineStyle => "线型",
            Self::StrokeWidth => "线宽",
            Self::ArrowEnds => "箭头端点",
            Self::MarkerSize => "标记大小",
            Self::TextColor => "文字颜色",
            Self::StrokeColor => "描边颜色",
            Self::FillColor => "填充颜色",
        }
    }

    fn columns(self) -> usize {
        match self {
            Self::TextColor | Self::StrokeColor | Self::FillColor => 4,
            _ => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Value {
    Font(usize),
    Size(u32),
    Dashed(bool),
    Ends(ArrowEnds),
    Color(Option<[u8; 4]>),
}

struct Choice {
    label: String,
    value: Value,
}

#[derive(Clone, Copy)]
pub(super) struct AnnotationPicker {
    property: Property,
    cursor: usize,
}

#[derive(Default)]
struct TriggerBoundsInner {
    frame: Cell<u64>,
    slots: Cell<[(u64, Option<gpui::Bounds<Pixels>>); PROPERTY_COUNT]>,
}

/// 记录当前帧各属性触发按钮的真实布局边界，使下拉框始终紧贴触发控件弹出，
/// 不随鼠标在按钮内的点击坐标偏移。
#[derive(Clone, Default)]
pub(super) struct AnnotationTriggerBounds(Rc<TriggerBoundsInner>);

impl AnnotationTriggerBounds {
    fn clear(&self) {
        self.0.slots.set([(0, None); PROPERTY_COUNT]);
    }

    fn begin_frame(&self) -> u64 {
        let next = self.0.frame.get().wrapping_add(1).max(1);
        self.0.frame.set(next);
        next
    }

    fn set(&self, frame: u64, property: Property, bounds: gpui::Bounds<Pixels>) {
        let mut slots = self.0.slots.get();
        slots[property as usize] = (frame, Some(bounds));
        self.0.slots.set(slots);
    }

    fn current(&self, property: Property) -> Option<gpui::Bounds<Pixels>> {
        let current = self.0.frame.get();
        let (frame, bounds) = self.0.slots.get()[property as usize];
        (current != 0 && frame == current).then_some(bounds).flatten()
    }

    fn latest(&self, property: Property) -> Option<gpui::Bounds<Pixels>> {
        let current = self.0.frame.get();
        let (frame, bounds) = self.0.slots.get()[property as usize];
        (frame != 0 && frame + 1 >= current).then_some(bounds).flatten()
    }

    fn contains_current(&self, point: gpui::Point<Pixels>) -> bool {
        let current = self.0.frame.get();
        current != 0
            && self
                .0
                .slots
                .get()
                .into_iter()
                .any(|(frame, bounds)| frame == current && bounds.is_some_and(|b| b.contains(&point)))
    }
}

/// 根据触发控件的实际边界计算下拉弹层左上角坐标。
/// 水平方向与触发控件左边缘对齐（靠近画布右边缘时向内收敛），
/// 垂直方向紧贴浮动属性条下方（下方空间不足时翻转到属性条上方）。
fn place_annotation_picker(
    trigger: (f32, f32, f32, f32),
    picker_size: (f32, f32),
    geom: EditGeom,
) -> (f32, f32) {
    let (tx, ty, _tw, th) = trigger;
    let (pw, ph) = picker_size;
    // 控件高 26px，属性条上下各有 4px 内边距 + 1px 边框（共 5px），再留 3px 间距 = 8px。
    let offset = 8.0;
    let margin = 4.0;
    let min_x = geom.canvas_x + margin;
    let max_x = (geom.canvas_x + geom.canvas_w - pw - margin).max(min_x);
    let left = tx.clamp(min_x, max_x);

    let min_y = geom.canvas_y + margin;
    let max_bottom = geom.canvas_y + geom.canvas_h - margin;
    let below = ty + th + offset;
    let above = ty - offset - ph;
    let top = if below + ph <= max_bottom {
        below
    } else if above >= min_y {
        above
    } else if max_bottom - below >= ty - offset - min_y {
        below
    } else {
        above.max(min_y)
    };
    (left, top)
}

struct PickerAnchor {
    child: Option<AnyElement>,
    triggers: AnnotationTriggerBounds,
    property: Property,
    geom: EditGeom,
}

impl IntoElement for PickerAnchor {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl gpui::Element for PickerAnchor {
    type RequestLayoutState = gpui::LayoutId;
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        let child_layout_id = self.child.as_mut().unwrap().request_layout(window, cx);
        let style = gpui::Style {
            position: gpui::Position::Absolute,
            display: gpui::Display::Flex,
            ..gpui::Style::default()
        };
        let layout_id = window.request_layout(style, [child_layout_id], cx);
        (layout_id, child_layout_id)
    }

    fn prepaint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: gpui::Bounds<Pixels>,
        child_layout_id: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        let child_bounds = window.layout_bounds(*child_layout_id);
        let size = (
            f32::from(child_bounds.size.width),
            f32::from(child_bounds.size.height),
        );
        let desired = if let Some(trigger) = self.triggers.current(self.property) {
            place_annotation_picker(
                (
                    f32::from(trigger.origin.x),
                    f32::from(trigger.origin.y),
                    f32::from(trigger.size.width),
                    f32::from(trigger.size.height),
                ),
                size,
                self.geom,
            )
        } else {
            (self.geom.canvas_x + 4.0, self.geom.canvas_y + 46.0)
        };
        let target = point(px(desired.0.round()), px(desired.1.round()));
        let offset = target - child_bounds.origin;
        window.with_element_offset(offset, |window| {
            child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: gpui::Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = self.child.as_mut() {
            child.paint(window, cx);
        }
    }
}

fn choices(editor: &EditSession, property: Property) -> Vec<Choice> {
    let mut items = Vec::new();
    let mut add = |label: String, value| items.push(Choice { label, value });
    match property {
        Property::Font => {
            for (index, (name, _)) in editor.fonts.iter().enumerate() {
                add((*name).to_owned(), Value::Font(index));
            }
        }
        Property::FontSize | Property::StrokeWidth | Property::MarkerSize => {
            let sizes: &[u32] = match property {
                Property::FontSize => &FONT_SIZES,
                Property::StrokeWidth => &[1, 2, 4, 6, 8, 12, 16, 24, 32],
                _ => &[24, 40, 64, 96, 144, 192],
            };
            for &size in sizes {
                // WPS 尺寸列表和触发控件都用 `12px`（无空格）。
                let label = format!("{size}px");
                add(label, Value::Size(size));
            }
        }
        Property::LineStyle => {
            add("实线".into(), Value::Dashed(false));
            add("虚线".into(), Value::Dashed(true));
        }
        Property::ArrowEnds => {
            for (name, variant) in [
                ("末端箭头", ArrowEnds::End),
                ("起点箭头", ArrowEnds::Start),
                ("双向箭头", ArrowEnds::Both),
            ] {
                add(name.into(), Value::Ends(variant));
            }
        }
        Property::TextColor | Property::StrokeColor | Property::FillColor => {
            if property == Property::FillColor {
                add("无填充".into(), Value::Color(None));
            }
            for (name, color) in ANNOTATION_COLORS {
                add(name.into(), Value::Color(Some(color)));
            }
        }
    }
    items
}

fn current_value(style: AnnotateStyle, property: Property) -> Option<Value> {
    Some(match property {
        Property::Font => Value::Font(style.text_font?),
        Property::FontSize => Value::Size(style.text_size),
        Property::StrokeWidth => Value::Size(style.thickness),
        Property::MarkerSize => Value::Size(style.marker_size?),
        Property::LineStyle => Value::Dashed(style.dashed),
        Property::ArrowEnds => Value::Ends(style.arrow_ends),
        Property::FillColor => Value::Color(style.fill),
        Property::StrokeColor | Property::TextColor => Value::Color(Some(style.color)),
    })
}

pub(super) fn font_family(name: &str) -> &'static str {
    match name {
        "微软雅黑" => "Microsoft YaHei",
        "宋体" => "SimSun",
        "黑体" => "SimHei",
        "Segoe UI" => "Segoe UI",
        _ => ".SystemUIFont",
    }
}

impl Viewer {
    fn annotation_bar_top(&self, editor: &EditSession, geom: EditGeom) -> f32 {
        if editor.text_edit.as_ref().is_some_and(|edit| {
            geom.canvas_h >= 180.0 && geom.image_to_screen(edit.anchor).1 < BAR_H + 56.0
        }) {
            BAR_H + geom.canvas_h - 55.0
        } else {
            BAR_H + 10.0
        }
    }

    pub(super) fn render_annotation_property_bar(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if !editor.annotations_active() {
            editor.annotation_triggers.clear();
            return None;
        }
        let Some(geom) = self.edit_geom() else {
            editor.annotation_triggers.clear();
            return None;
        };
        let frame = editor.annotation_triggers.begin_frame();
        let style = editor.annotation_style();
        let kind = editor.annotation_tool();
        let editing = editor.text_edit.is_some();
        let top = self.annotation_bar_top(editor, geom);
        let mut row = div()
            .id("annotation-properties")
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(3.))
            .max_w(px((geom.canvas_w - 12.0).max(1.0)))
            .p(px(4.))
            .rounded(px(10.))
            .bg(rgb(palette.panel))
            .border_1()
            .border_color(rgb(palette.panel_border))
            .shadow_sm()
            .occlude();
        match kind {
            AnnotateKind::Text => {
                let name = style
                    .text_font
                    .and_then(|i| editor.fonts.get(i))
                    .map_or("字体", |entry| entry.0);
                row = row
                    .child(self.annotation_field(frame, Property::Font, name, editor, palette, cx))
                    .child(self.annotation_field(
                        frame,
                        Property::FontSize,
                        format!("{}px", style.text_size),
                        editor,
                        palette,
                        cx,
                    ))
                    .child(annotation_divider(palette));
                for (index, (label, help, active)) in [
                    ("B", "加粗", style.text_style.bold),
                    ("I", "斜体", style.text_style.italic),
                    ("U", "下划线", style.text_style.underline),
                    ("S", "删除线", style.text_style.strikethrough),
                ]
                .into_iter()
                .enumerate()
                {
                    let sample = div().child(label);
                    let sample = match index {
                        0 => sample.font_weight(gpui::FontWeight::BOLD),
                        1 => sample.italic(),
                        2 => sample.underline(),
                        _ => sample.line_through(),
                    };
                    row = row.child(
                        annotation_control(("text-decoration", index), help, active, palette)
                            .min_w(px(25.))
                            .justify_center()
                            .child(sample)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(editor) = this.editor.as_mut() {
                                    editor.annotation_picker = None;
                                }
                                this.toggle_text_style(index, cx);
                            })),
                    );
                }
                row = row.child(annotation_divider(palette)).child(self.annotation_field(
                    frame,
                    Property::TextColor,
                    annotation_swatch(Some(style.color), palette),
                    editor,
                    palette,
                    cx,
                ));
            }
            AnnotateKind::Rectangle
            | AnnotateKind::Ellipse
            | AnnotateKind::Line
            | AnnotateKind::Arrow => {
                row = row
                    .child(self.annotation_field(
                        frame,
                        Property::LineStyle,
                        annotation_line_sample(style.dashed, palette),
                        editor,
                        palette,
                        cx,
                    ))
                    .child(self.annotation_field(
                        frame,
                        Property::StrokeWidth,
                        format!("{}px", style.thickness),
                        editor,
                        palette,
                        cx,
                    ));
                if kind == AnnotateKind::Arrow {
                    row = row.child(self.annotation_field(
                        frame,
                        Property::ArrowEnds,
                        arrow_symbol(style.arrow_ends),
                        editor,
                        palette,
                        cx,
                    ));
                }
                row = row.child(annotation_divider(palette)).child(self.annotation_field(
                    frame,
                    Property::StrokeColor,
                    annotation_swatch(Some(style.color), palette),
                    editor,
                    palette,
                    cx,
                ));
                if matches!(kind, AnnotateKind::Rectangle | AnnotateKind::Ellipse) {
                    row = row.child(
                        self.annotation_field(
                            frame,
                            Property::FillColor,
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(annotation_swatch(style.fill, palette))
                                .child("填充"),
                            editor,
                            palette,
                            cx,
                        ),
                    );
                }
            }
            AnnotateKind::Brush => {
                row = row
                    .child(annotation_toolbar_icon("brush", palette))
                    .child(self.annotation_field(
                        frame,
                        Property::StrokeWidth,
                        format!("{}px", style.thickness),
                        editor,
                        palette,
                        cx,
                    ))
                    .child(self.annotation_field(
                        frame,
                        Property::StrokeColor,
                        annotation_swatch(Some(style.color), palette),
                        editor,
                        palette,
                        cx,
                    ));
            }
            _ => {
                let size = style
                    .marker_size
                    .map_or_else(|| "大小".to_owned(), |size| format!("{size}px"));
                row = row
                    .child(annotation_toolbar_icon(kind.icon(), palette))
                    .child(self.annotation_field(
                        frame,
                        Property::MarkerSize,
                        size,
                        editor,
                        palette,
                        cx,
                    ))
                    .child(self.annotation_field(
                        frame,
                        Property::StrokeColor,
                        annotation_swatch(Some(style.color), palette),
                        editor,
                        palette,
                        cx,
                    ));
            }
        }
        if editing || editor.selected_annotation().is_some() {
            let (label, help) = if editing {
                ("完成", "完成文字编辑 (Enter)")
            } else {
                ("删除", "删除标注 (Delete)")
            };
            row = row.child(annotation_divider(palette)).child(
                annotation_control("annotation-action", help, false, palette)
                    .px(px(7.))
                    .text_color(rgb(if editing { palette.accent } else { palette.muted }))
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(editor) = this.editor.as_mut() {
                            editor.annotation_picker = None;
                        }
                        if editing {
                            this.commit_annotation_text(Some(window), cx);
                        } else {
                            this.delete_selected_annotation(cx);
                        }
                    })),
            );
        }
        Some(
            div()
                .absolute()
                .left(px(geom.canvas_x))
                .top(px(top))
                .w(px(geom.canvas_w))
                .flex()
                .justify_center()
                .child(row)
                .into_any_element(),
        )
    }

    fn annotation_field(
        &self,
        frame: u64,
        property: Property,
        label: impl IntoElement,
        editor: &EditSession,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let open = editor
            .annotation_picker
            .is_some_and(|picker| picker.property == property);
        // 触发控件按内容自适应紧凑排布，避免右侧出现多余留白。
        let control = annotation_control(
            ("annotation-property", property as usize),
            property.label(),
            open,
            palette,
        )
        .gap(px(4.))
        .px(px(6.))
        .child(label)
        .child(disclosure_icon(open, 9.0, palette.muted))
        .on_click(cx.listener(move |this, _, _, cx| {
            let Some(editor) = this.editor.as_mut() else {
                return;
            };
            let previous = editor.annotation_picker.take();
            if !previous.is_some_and(|picker| picker.property == property) {
                let current = current_value(editor.annotation_style(), property);
                let items = choices(editor, property);
                if !items.is_empty() {
                    let cursor = items
                        .iter()
                        .position(|item| Some(item.value) == current)
                        .unwrap_or(0);
                    editor.annotation_picker = Some(AnnotationPicker { property, cursor });
                }
            }
            cx.notify();
        }));

        let triggers = editor.annotation_triggers.clone();
        div()
            .flex()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(&first) = bounds.first() {
                    triggers.set(frame, property, first);
                }
            })
            .child(control)
    }

    pub(super) fn render_annotation_picker(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if !editor.annotations_active() {
            return None;
        }
        let picker = editor.annotation_picker?;
        let geom = self.edit_geom()?;
        let items = choices(editor, picker.property);
        if items.is_empty() {
            return None;
        }
        let columns = picker.property.columns();
        let bar_top = self.annotation_bar_top(editor, geom);
        let space_below = geom.canvas_y + geom.canvas_h - 4.0 - (bar_top + 39.0);
        let space_above = (bar_top - 3.0) - (geom.canvas_y + 4.0);
        let max_height = space_below.max(space_above).max(60.0);
        let selected = current_value(editor.annotation_style(), picker.property);

        let is_grid = columns > 1;
        let swatch_cell = 26.0;
        let row_gap = if is_grid { 3.0 } else { 1.0 };
        let outer_pad = if is_grid { 4.0 } else { 3.0 };
        let mut list = if is_grid {
            div().flex().flex_wrap().gap(px(row_gap))
        } else {
            div().flex().flex_col().gap(px(row_gap))
        };

        for (index, choice) in items.into_iter().enumerate() {
            let value = choice.value;
            let hint = match value {
                Value::Color(None) => "无填充",
                Value::Color(Some(color)) => ANNOTATION_COLORS
                    .iter()
                    .find(|entry| entry.1 == color)
                    .map_or(picker.property.label(), |entry| entry.0),
                _ => picker.property.label(),
            };
            let is_selected = Some(value) == selected;
            let mut cell = annotation_control(
                ("annotation-choice", index),
                hint,
                is_selected,
                palette,
            )
            .rounded(px(5.))
            .on_click(cx.listener(move |this, _, _, cx| this.apply_annotation_choice(value, cx)));

            if is_grid {
                cell = cell.size(px(swatch_cell)).justify_center().px(px(0.));
            } else {
                cell = cell.h(px(24.)).justify_start().px(px(6.));
            }

            if is_selected {
                // 选中文字行用 10% 黑底 + 主色文字；色板选中项改用外圈描边，不加底色。
                cell = if matches!(&value, Value::Color(_)) {
                    cell.bg(rgba(0x00000000))
                        .hover(|style| style.bg(rgba(0x00000000)))
                } else {
                    cell.bg(rgba(0x1A1A1A1A))
                        .hover(|style| style.bg(rgba(0x1A1A1A1A)))
                };
            } else if index == picker.cursor {
                cell = cell
                    .bg(rgba(0x1A1A1A0D))
                    .hover(|style| style.bg(rgba(0x1A1A1A14)));
            } else {
                cell = cell.hover(|style| style.bg(rgba(0x1A1A1A0D)));
            }

            cell = match value {
                Value::Color(color) => {
                    cell.child(annotation_palette_swatch(color, is_selected, palette))
                }
                Value::Dashed(dashed) => cell
                    .gap(px(6.))
                    .child(annotation_line_sample(dashed, palette).flex_shrink_0())
                    .child(choice.label),
                Value::Ends(ends) => cell
                    .gap(px(6.))
                    .child(arrow_symbol(ends))
                    .child(choice.label),
                Value::Font(_) => cell
                    .font_family(font_family(&choice.label))
                    .child(choice.label),
                _ => cell.child(choice.label),
            };
            list = list.child(cell);
        }

        let triggers = editor.annotation_triggers.clone();
        let triggers_for_close = triggers.clone();
        let mut popup = div()
            .id("annotation-picker")
            .occlude()
            .max_h(px(max_height))
            .overflow_y_scroll()
            .whitespace_nowrap()
            .p(px(outer_pad))
            .rounded(px(7.))
            .border_1()
            .border_color(rgba(0x0000001A))
            .bg(rgb(palette.panel))
            .shadow_md()
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if triggers_for_close.contains_current(event.position) {
                    // 交由属性条触发按钮自身处理切换或收起。
                    return;
                }
                if let Some(editor) = this.editor.as_mut() {
                    editor.annotation_picker = None;
                    cx.notify();
                }
            }))
            .child(list);

        if is_grid {
            let grid_width = (outer_pad * 2.0
                + 2.0
                + columns as f32 * swatch_cell
                + (columns - 1) as f32 * row_gap)
                .min((geom.canvas_w - 8.0).max(1.0));
            popup = popup.w(px(grid_width));
        } else if let Some(trigger) = triggers.latest(picker.property) {
            popup = popup.min_w(trigger.size.width);
        }

        Some(
            PickerAnchor {
                child: Some(popup.into_any_element()),
                triggers,
                property: picker.property,
                geom,
            }
            .into_any_element(),
        )
    }

    pub(super) fn on_annotation_picker_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(editor) = self.editor.as_mut() else {
            return false;
        };
        let Some(picker) = editor.annotation_picker else {
            return false;
        };
        match key {
            "escape" => editor.annotation_picker = None,
            "up" | "down" => {
                let len = choices(editor, picker.property).len();
                if len > 0
                    && let Some(state) = editor.annotation_picker.as_mut()
                {
                    let delta = if key == "up" { -1 } else { 1 };
                    state.cursor =
                        (picker.cursor as isize + delta).rem_euclid(len as isize) as usize;
                }
            }
            "enter" => {
                if let Some(value) = choices(editor, picker.property)
                    .get(picker.cursor)
                    .map(|choice| choice.value)
                {
                    self.apply_annotation_choice(value, cx);
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    fn apply_annotation_choice(&mut self, value: Value, cx: &mut Context<Self>) {
        let Some(picker) = self
            .editor
            .as_mut()
            .and_then(|editor| editor.annotation_picker.take())
        else {
            return;
        };
        match (picker.property, value) {
            (Property::Font, Value::Font(index)) => {
                self.update_annotation_style(|style| style.text_font = Some(index), cx)
            }
            (Property::FontSize, Value::Size(size)) => self.set_text_size(size, cx),
            (Property::LineStyle, Value::Dashed(dashed)) => self.set_annotate_dashed(dashed, cx),
            (Property::StrokeWidth, Value::Size(width)) => self.set_annotate_thickness(width, cx),
            (Property::ArrowEnds, Value::Ends(ends)) => {
                self.update_annotation_style(|style| style.arrow_ends = ends, cx)
            }
            (Property::MarkerSize, Value::Size(size)) => {
                self.update_annotation_style(|style| style.marker_size = Some(size), cx)
            }
            (Property::FillColor, Value::Color(color)) => self.set_annotate_fill(color, cx),
            (Property::StrokeColor | Property::TextColor, Value::Color(Some(color))) => {
                self.set_annotate_color(color, cx)
            }
            _ => cx.notify(),
        }
    }
}

fn annotation_control(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    active: bool,
    palette: Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(26.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .text_size(px(13.))
        .text_color(rgb(if active { palette.accent } else { palette.text }))
        .bg(tint(palette.accent, if active { 0.10 } else { 0.0 }))
        .hover(|style| style.bg(tint(palette.accent, 0.12)))
        .cursor(CursorStyle::PointingHand)
        .tooltip(move |_, cx| cx.new(|_| EditTooltip(label, palette)).into())
}

fn annotation_divider(palette: Palette) -> gpui::Div {
    div()
        .w(px(1.))
        .h(px(15.))
        .mx(px(1.))
        .bg(rgb(palette.panel_border))
}

fn annotation_swatch(color: Option<[u8; 4]>, palette: Palette) -> gpui::Div {
    let mut sample = div()
        .size(px(15.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .border_1()
        .border_color(tint(palette.text, 0.18));
    if let Some(color) = color {
        sample = sample.bg(annotation_color(color));
    } else {
        sample = sample.child(
            svg()
                .path(icons::icon_path("grid"))
                .size(px(10.))
                .text_color(rgb(palette.muted)),
        );
    }
    sample
}

/// 色板里的小色块比触发控件里的 15px 预览更大；选中时外圈套 2px 主色描边。
fn annotation_palette_swatch(
    color: Option<[u8; 4]>,
    selected: bool,
    palette: Palette,
) -> gpui::Div {
    let mut sample = div()
        .size(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(tint(palette.text, 0.18));
    if let Some(color) = color {
        sample = sample.bg(annotation_color(color));
    } else {
        sample = sample.child(
            svg()
                .path(icons::icon_path("grid"))
                .size(px(12.))
                .text_color(rgb(palette.muted)),
        );
    }
    div()
        .size(px(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_2()
        .border_color(if selected {
            rgb(palette.accent)
        } else {
            rgba(0x00000000)
        })
        .p(px(1.))
        .child(sample)
}

fn annotation_toolbar_icon(icon: &'static str, palette: Palette) -> gpui::Div {
    div()
        .size(px(23.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(icons::icon_path(icon))
                .size(px(15.))
                .text_color(rgb(palette.muted)),
        )
}

fn annotation_line_sample(dashed: bool, palette: Palette) -> gpui::Div {
    let mut sample = div().w(px(22.)).h(px(12.)).flex().items_center().gap(px(2.));
    // 不用 flex_1：弹层里的行宽由外层单元格决定，flex 基准塌成 0 时
    // 三个虚线短段会一起消失（只剩“虚线”两个字）。固定段宽，保证样例一定可见。
    let (segments, segment_width) = if dashed { (3, 6.) } else { (1, 22.) };
    for _ in 0..segments {
        sample = sample.child(
            div()
                .w(px(segment_width))
                .h(px(2.))
                .rounded_full()
                .bg(rgb(palette.text)),
        );
    }
    sample
}

fn arrow_symbol(ends: ArrowEnds) -> &'static str {
    match ends {
        ArrowEnds::None => "—",
        ArrowEnds::Start => "←",
        ArrowEnds::End => "→",
        ArrowEnds::Both => "↔",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_geom() -> EditGeom {
        EditGeom {
            canvas_x: 0.0,
            canvas_y: 42.0,
            canvas_w: 680.0,
            canvas_h: 580.0,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            image_w: 800.0,
            image_h: 600.0,
        }
    }

    #[test]
    fn picker_aligns_to_trigger_bounds_instead_of_click_offset() {
        let geom = sample_geom();
        // 同一按钮无论从哪处点击打开，传入的都是按钮固定边界，位置恒定。
        let trigger = (300.0, 57.0, 45.0, 26.0);
        let (left, top) = place_annotation_picker(trigger, (46.0, 232.0), geom);
        assert_eq!((left, top), (300.0, 91.0));
    }

    #[test]
    fn picker_flips_above_when_toolbar_is_at_bottom_of_canvas() {
        let geom = sample_geom();
        let trigger = (300.0, 572.0, 45.0, 26.0);
        let (left, top) = place_annotation_picker(trigger, (46.0, 232.0), geom);
        assert_eq!((left, top), (300.0, 332.0));
    }

    #[test]
    fn picker_clamps_horizontally_near_canvas_right_edge() {
        let geom = sample_geom();
        let trigger = (610.0, 57.0, 58.0, 26.0);
        let (left, top) = place_annotation_picker(trigger, (123.0, 94.0), geom);
        assert_eq!((left, top), (553.0, 91.0));
    }
}
