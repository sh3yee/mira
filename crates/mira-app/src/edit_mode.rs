//! Edit 态的骨架与 E0 裁剪工具。
//!
//! View 态保持纯图；只有进入 Edit 才出现 32px 全局栏、44px 左轨、右侧检查器
//! 和 24px 状态条。E0 的目标是把「进入编辑 → 框选裁剪 → 保存 → 回到 View」
//! 这条链路跑通，其余工具在左轨上留位、标明后续阶段。

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, CursorStyle, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, RenderImage, ScrollDelta, ScrollWheelEvent, Window,
    canvas, div, point, prelude::*, px, rgb, size,
};
use image::RgbaImage;
use mira_core::edit::{CropRect, EditDoc, EditOp, export};
use mira_core::{decode, fileops, resize, view};

use crate::theme::Palette;
use crate::{Viewer, center_next_dialog, chrome};

pub(crate) const BAR_H: f32 = 32.0;
pub(crate) const RAIL_W: f32 = 44.0;
pub(crate) const INSPECTOR_W: f32 = 300.0;
pub(crate) const STATUS_H: f32 = 24.0;
/// 窗口窄于这个宽度时收起检查器，优先保住画布。
const INSPECTOR_MIN_WINDOW: f32 = 760.0;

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
    Adjust,
    Filter,
    Watermark,
    Sticker,
    Ai,
}

pub(crate) const TOOLS: [EditTool; 8] = [
    EditTool::Crop,
    EditTool::Rotate,
    EditTool::Annotate,
    EditTool::Adjust,
    EditTool::Filter,
    EditTool::Watermark,
    EditTool::Sticker,
    EditTool::Ai,
];

impl EditTool {
    pub(crate) fn glyph(self) -> &'static str {
        match self {
            EditTool::Crop => "裁",
            EditTool::Rotate => "旋",
            EditTool::Annotate => "注",
            EditTool::Adjust => "调",
            EditTool::Filter => "滤",
            EditTool::Watermark => "水",
            EditTool::Sticker => "素",
            EditTool::Ai => "AI",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            EditTool::Crop => "裁剪",
            EditTool::Rotate => "旋转",
            EditTool::Annotate => "标注",
            EditTool::Adjust => "调色",
            EditTool::Filter => "滤镜",
            EditTool::Watermark => "水印",
            EditTool::Sticker => "素材",
            EditTool::Ai => "AI",
        }
    }

    pub(crate) fn ready(self) -> bool {
        matches!(self, EditTool::Crop)
    }

    fn roadmap(self) -> &'static str {
        match self {
            EditTool::Crop => "拖动框选裁剪区域，Enter 应用。",
            EditTool::Rotate => "E1：90° 旋转、水平/垂直翻转、拉直。",
            EditTool::Annotate => "E2：文字、矩形、椭圆、箭头、画笔、序号。",
            EditTool::Adjust => "E3：亮度、对比度、饱和度、色温。",
            EditTool::Filter => "E3：滤镜预设与强度。",
            EditTool::Watermark => "E2：文字/图片水印、透明度、平铺。",
            EditTool::Sticker => "E2：贴纸、素材与模板。",
            EditTool::Ai => "E5：抠图、消除、放大、修复。",
        }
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
    texture: Option<Arc<RenderImage>>,
    texture_generation: u64,
    view: view::View,
    fit: bool,
    saved: bool,
}

impl EditSession {
    fn new(source: RgbaImage) -> Self {
        Self {
            doc: EditDoc::new(source),
            tool: EditTool::Crop,
            crop: None,
            crop_drag: None,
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
        self.edit_restore = Some((self.view, self.fit));
        self.titlebar_hovered = false;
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
                            Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])));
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
            INSPECTOR_W
        } else {
            0.0
        };
        (
            (self.viewport.0 - RAIL_W - inspector).max(1.0),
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
            view::fitted(image, canvas)
        } else {
            view::clamp(image, canvas, editor.view)
        };
    }

    fn edit_geom(&self) -> Option<EditGeom> {
        let editor = self.editor.as_ref()?;
        let (canvas_w, canvas_h) = self.edit_canvas_size();
        let image = editor.dimensions();
        Some(EditGeom {
            canvas_x: RAIL_W,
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
        if editor.tool != tool {
            editor.tool = tool;
            editor.crop = None;
            editor.crop_drag = None;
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
        if selection.is_full((dimensions.0 as f32, dimensions.1 as f32)) {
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

        match editor.doc.apply(EditOp::Crop(rect)) {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.fit = true;
                self.refresh_edit_texture(cx);
            }
            Err(error) => {
                self.toast = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn undo_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        match editor.doc.undo() {
            Ok(()) => {
                editor.crop = None;
                editor.crop_drag = None;
                editor.fit = true;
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
                editor.fit = true;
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
                self.titlebar_hovered = false;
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
        self.titlebar_hovered = false;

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
            if let Some(drag) = editor.crop_drag {
                let current = geom.screen_to_image_clamped(now);
                let bounds = (
                    editor.doc.width() as f32,
                    editor.doc.height() as f32,
                );
                let next = match drag.kind {
                    DragKind::New => CropRectF::from_points(drag.anchor, current, bounds),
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
        window.focus(&self.focus);
        self.sync_edit_view();

        let editor_ready = self.editor.is_some();
        let canvas_layer = self.render_edit_canvas(palette, cx);
        let crop_layer = self.render_crop_overlay(palette);

        let root = div()
            .id("edit-root")
            .relative()
            .size_full()
            .bg(rgb(palette.bg))
            .track_focus(&self.focus)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    let changed = this.titlebar_hovered || this.edge_hint.is_some();
                    this.titlebar_hovered = false;
                    this.edge_hint = None;
                    if changed {
                        cx.notify();
                    }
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
            .children(self.render_edit_loading(palette))
            .child(self.render_edit_rail(palette, cx))
            .child(self.render_edit_inspector(palette, cx))
            .child(self.render_edit_global_bar(palette, window, cx))
            .child(self.render_edit_status_bar(palette, cx))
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
                .left(px(RAIL_W))
                .top(px(BAR_H))
                .w(px(canvas_w))
                .h(px(canvas_h))
                .bg(rgb(palette.bg))
                .into_any_element();
        };

        let image = editor.dimensions();
        let view = editor.view;
        // `window.paint_image` 使用窗口坐标；画布层本身从 (RAIL_W, BAR_H) 开始，
        // 直接把 view.offset 当成窗口坐标会把图往左上画进左轨并被裁掉。
        let bounds = gpui::Bounds {
            origin: point(
                px(RAIL_W + view.offset.0),
                px(BAR_H + view.offset.1),
            ),
            size: size(px(image.0 * view.scale), px(image.1 * view.scale)),
        };
        let paint: Option<(Arc<RenderImage>, gpui::Bounds<Pixels>)> =
            editor.texture.clone().map(|texture| (texture, bounds));

        let mut layer = div()
            .absolute()
            .left(px(RAIL_W))
            .top(px(BAR_H))
            .w(px(canvas_w))
            .h(px(canvas_h))
            .overflow_hidden()
            .cursor(if editor.tool == EditTool::Crop {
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
                .left(px(RAIL_W))
                .top(px(BAR_H))
                .right(px(if self.viewport.0 >= INSPECTOR_MIN_WINDOW {
                    INSPECTOR_W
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

    fn render_edit_rail(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let active = self
            .editor
            .as_ref()
            .map(|editor| editor.tool)
            .unwrap_or(EditTool::Crop);
        let mut rail = div()
            .absolute()
            .left(px(0.))
            .top(px(BAR_H))
            .bottom(px(STATUS_H))
            .w(px(RAIL_W))
            .bg(rgb(palette.panel))
            .border_r_1()
            .border_color(rgb(palette.panel_border))
            .flex()
            .flex_col()
            .items_center()
            .pt(px(6.))
            .gap(px(2.));

        for (index, tool) in TOOLS.into_iter().enumerate() {
            let is_active = tool == active;
            let ready = tool.ready() && self.editor.is_some();
            let mut item = div()
                .id(("edit-tool", index))
                .relative()
                .h(px(40.))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(if tool == EditTool::Ai { 11. } else { 14. }))
                .text_color(if is_active {
                    rgb(palette.accent)
                } else if ready {
                    rgb(palette.text)
                } else {
                    rgb(palette.faint)
                })
                .opacity(if ready || is_active || !palette.dark {
                    1.0
                } else {
                    0.42
                })
                .cursor(if ready {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::Arrow
                })
                .child(tool.glyph());
            if is_active {
                item = item.bg(tint(palette.accent, 0.13)).child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .top(px(8.))
                        .bottom(px(8.))
                        .w(px(2.))
                        .bg(rgb(palette.accent)),
                );
            } else if ready {
                item = item.hover(|style| style.bg(tint(palette.panel_border, 0.45)));
            }
            if ready {
                item = item.on_click(cx.listener(move |this, _, _, cx| this.select_tool(tool, cx)));
            }
            rail = rail.child(item);
        }
        rail.into_any_element()
    }

    fn render_edit_inspector(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.viewport.0 < INSPECTOR_MIN_WINDOW {
            return div().into_any_element();
        }
        let tool = self
            .editor
            .as_ref()
            .map(|editor| editor.tool)
            .unwrap_or(EditTool::Crop);
        let crop = self.editor.as_ref().and_then(|editor| editor.crop);
        let dimensions = self
            .editor
            .as_ref()
            .map(EditSession::dimensions)
            .unwrap_or((0.0, 0.0));

        let mut body = div().flex().flex_col().gap(px(10.)).p(px(14.));
        body = body.child(
            div()
                .text_size(px(10.))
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
        } else {
            body = body.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(palette.text))
                    .child("在图上拖动框选"),
            );
        }

        let can_apply = crop.is_some();
        let mut actions = div().flex().gap(px(8.)).mt(px(4.));
        let reset = div()
            .id("edit-crop-reset")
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
            .cursor(if can_apply {
                CursorStyle::PointingHand
            } else {
                CursorStyle::Arrow
            })
            .opacity(if can_apply { 1.0 } else { 0.35 })
            .child("重置")
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(editor) = this.editor.as_mut() {
                    editor.crop = None;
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
            .h(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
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
        body = body.child(actions);

        body = body.child(
            div()
                .text_size(px(10.))
                .text_color(rgb(palette.faint))
                .child(if tool.ready() {
                    "Enter 应用 · Esc 取消选区"
                } else {
                    tool.roadmap()
                }),
        );
        if !tool.ready() {
            body = body.child(
                div()
                    .text_size(px(10.))
                    .text_color(rgb(palette.faint))
                    .child(format!("当前 {}×{}，先完成裁剪与保存链路。", dimensions.0 as u32, dimensions.1 as u32)),
            );
        }

        div()
            .absolute()
            .right(px(0.))
            .top(px(BAR_H))
            .bottom(px(STATUS_H))
            .w(px(INSPECTOR_W))
            .bg(rgb(palette.panel))
            .border_l_1()
            .border_color(rgb(palette.panel_border))
            .child(
                div()
                    .h(px(32.))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(rgb(palette.panel_border))
                    .text_size(px(11.))
                    .text_color(rgb(palette.text))
                    .child(tool.label()),
            )
            .child(body)
            .into_any_element()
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
            .w(px(24.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(17.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .child("‹")
            .on_click(cx.listener(|this, _, window, cx| {
                this.request_exit_edit(ExitIntent::Edit, window, cx);
            }));

        let undo = bar_icon(
            "edit-undo",
            "↶",
            can_undo,
            palette,
            cx.listener(|this, _, _, cx| this.undo_edit(cx)),
        );
        let redo = bar_icon(
            "edit-redo",
            "↷",
            can_redo,
            palette,
            cx.listener(|this, _, _, cx| this.redo_edit(cx)),
        );
        let save = div()
            .id("edit-save")
            .h(px(22.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(11.))
            .text_color(rgb(palette.accent))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .child("保存")
            .on_click(cx.listener(|this, _, _, cx| {
                this.save_editor(false, cx);
            }));
        let close = div()
            .id("edit-close")
            .w(px(20.))
            .h(px(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(palette.close_face())
            .border_1()
            .border_color(palette.close_ring())
            .text_color(palette.close_ink())
            .text_size(px(13.))
            .cursor(CursorStyle::PointingHand)
            .opacity(if palette.dark { 0.35 } else { 0.7 })
            .hover(move |style| {
                style
                    .opacity(1.0)
                    .bg(palette.close_face_hover())
            })
            .child("×")
            .on_click(cx.listener(|this, _, window, cx| this.close_requested(window, cx)));

        let left = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(back)
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(palette.text))
                    .truncate()
                    .child(self.title()),
            )
            .children(dirty.then(|| {
                div()
                    .w(px(5.))
                    .h(px(5.))
                    .rounded_full()
                    .bg(rgb(palette.accent))
            }));
        let right = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(undo)
            .child(redo)
            .child(save)
            .child(close);

        let _ = window;
        div()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(BAR_H))
            .px(px(4.))
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(palette.panel))
            .border_b_1()
            .border_color(rgb(palette.panel_border))
            .child(left)
            .child(right)
            .into_any_element()
    }

    fn render_edit_status_bar(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let (width, height) = self
            .editor
            .as_ref()
            .map(EditSession::dimensions)
            .or_else(|| self.info.map(|info| (info.width as f32, info.height as f32)))
            .unwrap_or((0.0, 0.0));
        let scale = self
            .editor
            .as_ref()
            .map(|editor| editor.view.scale)
            .unwrap_or(1.0);
        let size = std::fs::metadata(&self.path)
            .ok()
            .map(|metadata| format_size(metadata.len()))
            .unwrap_or_default();
        let text = format!(
            "{}×{} · {:.0}% · {}",
            width as u32,
            height as u32,
            scale * 100.0,
            size
        );

        let fit = div()
            .id("edit-fit")
            .px(px(6.))
            .h(px(18.))
            .flex()
            .items_center()
            .rounded(px(3.))
            .text_size(px(10.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.5)))
            .child("适应")
            .on_click(cx.listener(|this, _, _, cx| this.fit_edit(cx)));
        let one = div()
            .id("edit-one")
            .px(px(6.))
            .h(px(18.))
            .flex()
            .items_center()
            .rounded(px(3.))
            .text_size(px(10.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(tint(palette.panel_border, 0.5)))
            .child("1:1")
            .on_click(cx.listener(|this, _, _, cx| this.set_edit_zoom(1.0, cx)));

        div()
            .absolute()
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(STATUS_H))
            .px(px(10.))
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(palette.panel))
            .border_t_1()
            .border_color(rgb(palette.panel_border))
            .text_size(px(10.))
            .text_color(rgb(palette.faint))
            .child(text)
            .child(div().flex().items_center().gap(px(4.)).child(fit).child(one))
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
                .left(px(RAIL_W))
                .right(px(if self.viewport.0 >= INSPECTOR_MIN_WINDOW {
                    INSPECTOR_W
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

    fn render_crop_overlay(&self, _palette: Palette) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let crop = editor.crop?;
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

        let outline = div()
            .absolute()
            .left(px(sel_x - 1.0))
            .top(px(sel_y - 1.0))
            .w(px(sel_w + 2.0))
            .h(px(sel_h + 2.0))
            .border_1()
            .border_color(gpui::black().opacity(0.65));
        let border = div()
            .absolute()
            .left(px(sel_x))
            .top(px(sel_y))
            .w(px(sel_w))
            .h(px(sel_h))
            .border_1()
            .border_color(gpui::white().opacity(0.9));
        overlay = overlay.child(outline).child(border);

        if sel_w > 24.0 && sel_h > 24.0 {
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
                        .bg(gpui::white().opacity(0.28)),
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
                    .left(px(x - 3.5))
                    .top(px(y - 3.5))
                    .w(px(7.))
                    .h(px(7.))
                    .rounded(px(1.))
                    .bg(gpui::white())
                    .border_1()
                    .border_color(gpui::black().opacity(0.35)),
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

fn bar_icon(
    id: &'static str,
    glyph: &'static str,
    enabled: bool,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut button = div()
        .id(id)
        .w(px(24.))
        .h(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .text_size(px(15.))
        .text_color(rgb(palette.text))
        .opacity(if enabled { 1.0 } else { 0.3 })
        .cursor(if enabled {
            CursorStyle::PointingHand
        } else {
            CursorStyle::Arrow
        });
    if enabled {
        button = button
            .hover(|style| style.bg(tint(palette.panel_border, 0.55)))
            .on_click(listener);
    }
    button.child(glyph).into_any_element()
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

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "K", "M", "G"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes}B")
    } else {
        format!("{value:.2}{}", UNITS[unit])
    }
}
