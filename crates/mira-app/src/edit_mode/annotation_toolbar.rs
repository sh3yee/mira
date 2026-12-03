use super::*;

/// WPS 图片编辑器的标准字号档位（含文字默认的 32）。
const FONT_SIZES: [u32; 14] = [12, 14, 16, 18, 20, 24, 28, 32, 36, 48, 64, 72, 96, 128];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Property {
    Font,
    FontSize,
    LineStyle,
    StrokeWidth,
    ArrowEnds,
    MarkerSize,
    TextColor,
    StrokeColor,
    FillColor,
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

    fn width(self) -> f32 {
        match self {
            // 字体、字号、线宽、标记大小都用同一宽度，弹出层才能和控件对齐。
            Self::Font | Self::FontSize | Self::StrokeWidth | Self::MarkerSize => 107.0,
            Self::ArrowEnds => 156.0,
            Self::TextColor | Self::StrokeColor | Self::FillColor => 156.0,
            _ => 142.0,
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
    anchor: (f32, f32),
    cursor: usize,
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
                // WPS 字号列表显示 `12px`（无空格）；线宽网格只显示数字。
                let label = if property == Property::FontSize {
                    format!("{size}px")
                } else if property.columns() > 1 {
                    size.to_string()
                } else {
                    format!("{size} px")
                };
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
    pub(super) fn render_annotation_property_bar(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        if !editor.annotations_active() {
            return None;
        }
        let geom = self.edit_geom()?;
        let style = editor.annotation_style();
        let kind = editor.annotation_tool();
        let editing = editor.text_edit.is_some();
        let top = if editor.text_edit.as_ref().is_some_and(|edit| {
            geom.canvas_h >= 180.0 && geom.image_to_screen(edit.anchor).1 < BAR_H + 56.0
        }) {
            BAR_H + geom.canvas_h - 55.0
        } else {
            BAR_H + 10.0
        };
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
                let name = style.text_font.and_then(|i| editor.fonts.get(i)).map_or("字体", |entry| entry.0);
                row = row
                    .child(self.annotation_field(Property::Font, name, editor, palette, cx))
                    .child(self.annotation_field(Property::FontSize, format!("{} px", style.text_size), editor, palette, cx))
                    .child(annotation_divider(palette));
                for (index, (label, help, active)) in [
                    ("B", "加粗", style.text_style.bold),
                    ("I", "斜体", style.text_style.italic),
                    ("U", "下划线", style.text_style.underline),
                    ("S", "删除线", style.text_style.strikethrough),
                ].into_iter().enumerate() {
                    let sample = div().child(label);
                    let sample = match index {
                        0 => sample.font_weight(gpui::FontWeight::BOLD),
                        1 => sample.italic(),
                        2 => sample.underline(),
                        _ => sample.line_through(),
                    };
                    row = row.child(annotation_control(("text-decoration", index), help, active, palette)
                        .min_w(px(25.))
                        .justify_center()
                        .child(sample)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(editor) = this.editor.as_mut() {
                                editor.annotation_picker = None;
                            }
                            this.toggle_text_style(index, cx);
                        })));
                }
                row = row
                    .child(annotation_divider(palette))
                    .child(self.annotation_field(Property::TextColor, annotation_swatch(Some(style.color), palette), editor, palette, cx));
            }
            AnnotateKind::Rectangle | AnnotateKind::Ellipse | AnnotateKind::Line | AnnotateKind::Arrow => {
                row = row
                    .child(self.annotation_field(Property::LineStyle, annotation_line_sample(style.dashed, palette), editor, palette, cx))
                    .child(self.annotation_field(Property::StrokeWidth, format!("{} px", style.thickness), editor, palette, cx));
                if kind == AnnotateKind::Arrow {
                    row = row.child(self.annotation_field(
                        Property::ArrowEnds, arrow_symbol(style.arrow_ends), editor, palette, cx,
                    ));
                }
                row = row.child(annotation_divider(palette)).child(self.annotation_field(
                    Property::StrokeColor, annotation_swatch(Some(style.color), palette), editor, palette, cx,
                ));
                if matches!(kind, AnnotateKind::Rectangle | AnnotateKind::Ellipse) {
                    row = row.child(self.annotation_field(
                        Property::FillColor,
                        div().flex().items_center().gap(px(4.))
                            .child(annotation_swatch(style.fill, palette)).child("填充"),
                        editor, palette, cx,
                    ));
                }
            }
            AnnotateKind::Brush => {
                row = row
                    .child(annotation_toolbar_icon("brush", palette))
                    .child(self.annotation_field(Property::StrokeWidth, format!("{} px", style.thickness), editor, palette, cx))
                    .child(self.annotation_field(Property::StrokeColor, annotation_swatch(Some(style.color), palette), editor, palette, cx));
            }
            _ => {
                let size = style.marker_size.map_or_else(|| "大小".to_owned(), |size| format!("{size} px"));
                row = row
                    .child(annotation_toolbar_icon(kind.icon(), palette))
                    .child(self.annotation_field(Property::MarkerSize, size, editor, palette, cx))
                    .child(self.annotation_field(Property::StrokeColor, annotation_swatch(Some(style.color), palette), editor, palette, cx));
            }
        }
        if editing || editor.selected_annotation().is_some() {
            let (label, help) = if editing { ("完成", "完成文字编辑 (Enter)") } else { ("删除", "删除标注 (Delete)") };
            row = row.child(annotation_divider(palette)).child(
                annotation_control("annotation-action", help, false, palette)
                    .px(px(7.))
                    .text_color(rgb(if editing { palette.accent } else { palette.muted }))
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if editing {
                            this.commit_annotation_text(Some(window), cx);
                        } else {
                            this.delete_selected_annotation(cx);
                        }
                    })),
            );
        }
        Some(
            div().absolute().left(px(geom.canvas_x)).top(px(top)).w(px(geom.canvas_w))
                .flex().justify_center().child(row).into_any_element(),
        )
    }

    fn annotation_field(
        &self,
        property: Property,
        label: impl IntoElement,
        editor: &EditSession,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let open = editor.annotation_picker.is_some_and(|picker| picker.property == property);
        let mut control = annotation_control(
            ("annotation-property", property as usize),
            property.label(),
            open,
            palette,
        );
        if matches!(
            property,
            Property::Font | Property::FontSize | Property::StrokeWidth | Property::MarkerSize
        ) {
            control = control.w(px(property.width()));
        }
        control
            .gap(px(5.))
            .px(px(7.))
            .child(label)
            .child(disclosure_icon(open, 9.0, palette.muted))
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                let Some(editor) = this.editor.as_mut() else { return };
                let previous = editor.annotation_picker.take();
                if !previous.is_some_and(|picker| picker.property == property) {
                    let position = event.position();
                    let current = current_value(editor.annotation_style(), property);
                    let items = choices(editor, property);
                    if !items.is_empty() {
                        let cursor = items.iter().position(|item| Some(item.value) == current).unwrap_or(0);
                        editor.annotation_picker = Some(AnnotationPicker {
                            property, anchor: (f32::from(position.x), f32::from(position.y)), cursor,
                        });
                    }
                }
                cx.notify();
            }))
    }

    pub(super) fn render_annotation_picker(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let picker = editor.annotation_picker?;
        let geom = self.edit_geom()?;
        let items = choices(editor, picker.property);
        let columns = picker.property.columns();
        let width = picker.property.width().min((geom.canvas_w - 8.0).max(1.0));
        let aligned_menu = matches!(
            picker.property,
            Property::Font | Property::FontSize | Property::StrokeWidth | Property::MarkerSize
        );
        let row_height = if aligned_menu { 32.0 } else { 26.0 };
        let row_gap = if aligned_menu { 4.0 } else { 3.0 };
        let rows = items.len().div_ceil(columns) as f32;
        // 12px 是浮层上下内边距。WPS 字号列表没有标题，单列 14 档。
        let height = 12.0 + rows * (row_height + row_gap);
        let max_height = (geom.canvas_h - 18.0).max(1.0);
        let bottom = geom.canvas_y + geom.canvas_h;
        let (x, y) = picker.anchor;
        let left = (x - width * 0.5).clamp(geom.canvas_x, geom.canvas_x + geom.canvas_w - width);
        let height = height.min(max_height);
        let top = if y + 23.0 + height <= bottom {
            y + 23.0
        } else {
            (y - 22.0 - height).max(geom.canvas_y)
        };
        let selected = current_value(editor.annotation_style(), picker.property);
        let mut list = div().flex().flex_wrap().gap(px(row_gap));
        let cell_width = (width - 12.0 - (columns - 1) as f32 * row_gap) / columns as f32;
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
                ("annotation-choice", index), hint, index == picker.cursor, palette,
            )
            .w(px(cell_width.max(1.0)))
            .h(px(row_height))
            .justify_center()
            .on_click(cx.listener(move |this, _, _, cx| this.apply_annotation_choice(value, cx)));
            if aligned_menu {
                // 单列对齐菜单：左侧勾选，选中项加粗并用主色。
                let marker = if is_selected {
                    svg()
                        .path(icons::icon_path("check"))
                        .size(px(10.))
                        .text_color(rgb(palette.accent))
                        .into_any_element()
                } else {
                    div().w(px(10.)).h(px(10.)).into_any_element()
                };
                let label = choice.label;
                cell = cell
                    .justify_start()
                    .gap(px(8.))
                    .px(px(8.))
                    .child(marker);
                if let Value::Font(_) = value {
                    cell = cell.font_family(font_family(&label));
                }
                cell = cell.child(label);
                if is_selected {
                    cell = cell
                        .text_color(rgb(palette.accent))
                        .font_weight(gpui::FontWeight::SEMIBOLD);
                }
            } else {
                cell = match value {
                    Value::Color(color) => cell.child(annotation_swatch(color, palette)),
                    Value::Dashed(dashed) => cell.gap(px(8.)).child(annotation_line_sample(dashed, palette)).child(choice.label),
                    Value::Ends(ends) => cell.gap(px(8.)).child(arrow_symbol(ends)).child(choice.label),
                    Value::Font(_) => cell.font_family(font_family(&choice.label)).child(choice.label),
                    _ => cell.child(choice.label),
                };
                if is_selected {
                    cell = cell.border_1().border_color(tint(palette.accent, 0.55));
                }
            }
            list = list.child(cell);
        }
        Some(
            div().id("annotation-picker").absolute().left(px(left)).top(px(top)).w(px(width))
                .occlude()
                .max_h(px(max_height))
                .overflow_y_scroll()
                .p(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(palette.panel_border))
                .bg(rgb(palette.panel))
                .shadow_md()
                .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
                    if (y - picker.anchor.1).abs() <= 17.0
                        && x >= geom.canvas_x
                        && x < geom.canvas_x + geom.canvas_w
                    {
                        // Let toolbar buttons handle switching or toggling the picker.
                        return;
                    }
                    if let Some(editor) = this.editor.as_mut() {
                        editor.annotation_picker = None;
                        cx.notify();
                    }
                }))
                .child(list)
                .into_any_element(),
        )
    }

    pub(super) fn on_annotation_picker_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(editor) = self.editor.as_mut() else { return false };
        let Some(picker) = editor.annotation_picker else { return false };
        match key {
            "escape" => editor.annotation_picker = None,
            "up" | "down" => {
                let len = choices(editor, picker.property).len();
                if len > 0 && let Some(state) = editor.annotation_picker.as_mut() {
                    let delta = if key == "up" { -1 } else { 1 };
                    state.cursor = (picker.cursor as isize + delta).rem_euclid(len as isize) as usize;
                }
            }
            "enter" => {
                if let Some(value) = choices(editor, picker.property).get(picker.cursor).map(|choice| choice.value) {
                    self.apply_annotation_choice(value, cx);
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    fn apply_annotation_choice(&mut self, value: Value, cx: &mut Context<Self>) {
        let Some(picker) = self.editor.as_mut().and_then(|editor| editor.annotation_picker.take()) else {
            return;
        };
        match (picker.property, value) {
            (Property::Font, Value::Font(index)) => self.update_annotation_style(|style| style.text_font = Some(index), cx),
            (Property::FontSize, Value::Size(size)) => self.set_text_size(size, cx),
            (Property::LineStyle, Value::Dashed(dashed)) => self.set_annotate_dashed(dashed, cx),
            (Property::StrokeWidth, Value::Size(width)) => self.set_annotate_thickness(width, cx),
            (Property::ArrowEnds, Value::Ends(ends)) => self.update_annotation_style(|style| style.arrow_ends = ends, cx),
            (Property::MarkerSize, Value::Size(size)) => self.update_annotation_style(|style| style.marker_size = Some(size), cx),
            (Property::FillColor, Value::Color(color)) => self.set_annotate_fill(color, cx),
            (Property::StrokeColor | Property::TextColor, Value::Color(Some(color))) => self.set_annotate_color(color, cx),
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
    div().id(id)
        .h(px(26.))
        .flex().items_center()
        .rounded(px(5.))
        .text_size(px(13.))
        .text_color(rgb(if active { palette.accent } else { palette.text }))
        .bg(tint(palette.accent, if active { 0.10 } else { 0.0 }))
        .hover(|style| style.bg(tint(palette.accent, 0.12)))
        .cursor(CursorStyle::PointingHand)
        .tooltip(move |_, cx| cx.new(|_| EditTooltip(label, palette)).into())
}

fn annotation_divider(palette: Palette) -> gpui::Div {
    div().w(px(1.)).h(px(15.)).mx(px(1.)).bg(rgb(palette.panel_border))
}

fn annotation_swatch(color: Option<[u8; 4]>, palette: Palette) -> gpui::Div {
    let mut sample = div().size(px(15.)).flex().items_center().justify_center()
        .rounded(px(3.)).border_1().border_color(tint(palette.text, 0.18));
    if let Some(color) = color {
        sample = sample.bg(annotation_color(color));
    } else {
        sample = sample.child(svg().path(icons::icon_path("grid")).size(px(10.)).text_color(rgb(palette.muted)));
    }
    sample
}

fn annotation_toolbar_icon(icon: &'static str, palette: Palette) -> gpui::Div {
    div().size(px(23.)).flex().items_center().justify_center()
        .child(svg().path(icons::icon_path(icon)).size(px(15.)).text_color(rgb(palette.muted)))
}

fn annotation_line_sample(dashed: bool, palette: Palette) -> gpui::Div {
    let mut sample = div().w(px(24.)).h(px(12.)).flex().items_center().gap(px(2.));
    let segments = if dashed { 3 } else { 1 };
    for _ in 0..segments {
        sample = sample.child(div().flex_1().h(px(2.)).rounded_full().bg(rgb(palette.text)));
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
