//! Mira：双击即开的极简看图器。
//!
//! 这个 crate 只做「壳」：窗口、事件、纹理上传。所有可测逻辑在 `mira-core`。

// 发布版走 Windows 子系统：双击图片不会闪一个黑色控制台窗口。
// 需要命令行输出时用 `MIRA_SILENT=1` 并重定向 stdout。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assoc;
mod install;
mod state;
mod text_input;
mod theme;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, Application, Bounds, ClickEvent, Context, Corners, Entity,
    ExternalPaths, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Render, RenderImage, ScrollDelta, ScrollWheelEvent, Subscription,
    TitlebarOptions, Window, WindowBounds, WindowControlArea, WindowOptions, canvas, div,
    ease_out_quint, point, prelude::*, px, rgb, size,
};
use image::RgbaImage;
use mira_core::{decode, fileops, resize, scan, view};

use crate::text_input::TextInput;
use crate::theme::Palette;

/// 纹理缓存张数（当前 + 前后预加载）
const CACHE_CAP: usize = 5;
/// 索引条最多显示多少条线（仍会按窗口高度收窄）
const MAX_TICKS: usize = 40;

struct Cached {
    path: PathBuf,
    texture: Arc<RenderImage>,
}

struct RenameState {
    input: Entity<TextInput>,
    error: Option<String>,
}

struct Viewer {
    list: Vec<PathBuf>,
    index: usize,
    path: PathBuf,
    info: Option<decode::ImageSize>,
    /// 解码完成、还没缩成纹理的像素
    pending: Option<RgbaImage>,
    texture: Option<Arc<RenderImage>>,
    image: (f32, f32),
    view: view::View,
    fit: bool,
    viewport: (f32, f32),
    drag_last: Option<(f32, f32)>,
    focus: FocusHandle,
    status: Status,
    /// 换图时自增，防止旧解码结果覆盖新图
    generation: u64,
    cache: Vec<Cached>,
    preloading: HashSet<PathBuf>,
    renaming: Option<RenameState>,
    toast: Option<String>,
    title_pending: Option<String>,
    /// 系统亮/暗外观变化时重绘
    appearance_sub: Option<Subscription>,
    /// 窗口位置/大小记忆
    bounds_sub: Option<Subscription>,
    last_saved: Option<state::Memory>,
    last_windowed: (f32, f32, f32, f32),
    was_maximized: bool,
}

enum Status {
    Loading,
    Ready,
    Error(String),
}

impl Viewer {
    fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        let info = decode::probe(&path).ok();
        let image = info.map(|info| info.as_f32()).unwrap_or((1.0, 1.0));

        let mut viewer = Self {
            list: Vec::new(),
            index: 0,
            path: PathBuf::new(),
            info,
            pending: None,
            texture: None,
            image,
            view: view::View { scale: 1.0, offset: (0.0, 0.0) },
            fit: true,
            viewport: (1280.0, 800.0),
            drag_last: None,
            focus: cx.focus_handle(),
            status: Status::Loading,
            generation: 0,
            cache: Vec::new(),
            preloading: HashSet::new(),
            renaming: None,
            toast: None,
            title_pending: None,
            appearance_sub: None,
            bounds_sub: None,
            last_saved: None,
            last_windowed: (0.0, 0.0, 1280.0, 800.0),
            was_maximized: false,
        };
        viewer.open_path(path, cx);
        viewer
    }

    /// 记住窗口位置/大小：绑定窗口 bounds 变化，节流写入；最大化时记住还原尺寸。
    fn attach_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.appearance_sub = Some(cx.observe_window_appearance(window, |_this, window, cx| {
            if std::env::var_os("MIRA_DEBUG").is_some() {
                eprintln!("appearance={:?}", window.appearance());
            }
            cx.notify();
        }));
    }

    fn attach_bounds_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.record_bounds(window, true);
        self.bounds_sub = Some(
            cx.observe_window_bounds(window, |this, window, _cx| this.record_bounds(window, false)),
        );
    }

    fn record_bounds(&mut self, window: &Window, _force: bool) {
        let bounds = window.bounds();
        let maximized = window.is_maximized();
        if !maximized {
            self.last_windowed = (
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
            );
        }
        self.was_maximized = maximized;
        let memory = state::Memory {
            x: self.last_windowed.0,
            y: self.last_windowed.1,
            w: self.last_windowed.2,
            h: self.last_windowed.3,
            maximized,
        };
        if self.last_saved != Some(memory) {
            memory.save();
            self.last_saved = Some(memory);
        }
    }

    /// 打开一张新图（拖放 / 启动），重建同目录列表。
    fn open_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.list = scan::siblings(&path).unwrap_or_default();
        self.index = self
            .list
            .iter()
            .position(|candidate| candidate == &path)
            .unwrap_or(0);
        if self.list.is_empty() {
            self.list.push(path);
            self.index = 0;
        }
        self.show(self.index, cx);
    }

    /// 切到列表里的第 `index` 张。命中缓存则立即可见，否则后台解码。
    fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.list.len() {
            return;
        }
        self.index = index;
        self.path = self.list[index].clone();
        self.fit = true;
        self.drag_last = None;
        self.toast = None;
        self.pending = None;
        self.generation += 1;

        if let Ok(info) = decode::probe(&self.path) {
            self.info = Some(info);
            self.image = info.as_f32();
        }

        if let Some(cached) = self.cache.iter().find(|entry| entry.path == self.path) {
            self.texture = Some(cached.texture.clone());
            self.status = Status::Ready;
            if std::env::var_os("MIRA_DEBUG").is_some() {
                eprintln!("show index={index} cache=hit");
            }
        } else {
            self.texture = None;
            self.status = Status::Loading;
            self.decode_current(cx);
            if std::env::var_os("MIRA_DEBUG").is_some() {
                eprintln!("show index={index} cache=miss");
            }
        }

        self.title_pending = Some(self.title());
        self.preload(cx);
        self.trim_cache();
        cx.notify();
    }

    fn title(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "Mira".to_owned())
    }

    fn decode_current(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let generation = self.generation;

        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { decode::decode(&path) })
                .await;

            this.update(cx, |viewer, cx| {
                if viewer.generation != generation {
                    return;
                }
                match decoded {
                    Ok(rgba) => {
                        viewer.image = (rgba.width() as f32, rgba.height() as f32);
                        viewer.pending = Some(rgba);
                        viewer.status = Status::Ready;
                    }
                    Err(error) => {
                        viewer.status = Status::Error(error.to_string());
                        viewer.toast = Some(error.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 视口已知后，把原图缩成纹理（后台线程，避免卡 UI）。
    fn start_texture_build(&mut self, rgba: RgbaImage, cx: &mut Context<Self>) {
        let viewport = self.viewport;
        let generation = self.generation;

        cx.spawn(async move |this, cx| {
            let texture = cx
                .background_executor()
                .spawn(async move {
                    resize::fit_to_viewport(
                        rgba,
                        (viewport.0.max(1.0) as u32, viewport.1.max(1.0) as u32),
                    )
                })
                .await;

            this.update(cx, |viewer, cx| {
                if viewer.generation != generation {
                    return;
                }
                match texture {
                    Ok(rgba) => {
                        let texture = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
                        viewer.cache_insert(viewer.path.clone(), texture.clone());
                        viewer.texture = Some(texture);
                        viewer.preload(cx);
                    }
                    Err(error) => viewer.status = Status::Error(error.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn cache_insert(&mut self, path: PathBuf, texture: Arc<RenderImage>) {
        self.cache.retain(|entry| entry.path != path);
        self.cache.push(Cached { path, texture });
        self.trim_cache();
    }

    /// 只保留离当前图最近的几张纹理。
    fn trim_cache(&mut self) {
        while self.cache.len() > CACHE_CAP {
            let current = self.index;
            let mut farthest = 0;
            let mut farthest_distance = 0;
            for (slot, entry) in self.cache.iter().enumerate() {
                let distance = self
                    .list
                    .iter()
                    .position(|candidate| candidate == &entry.path)
                    .map(|idx| idx.abs_diff(current))
                    .unwrap_or(usize::MAX);
                if distance >= farthest_distance {
                    farthest_distance = distance;
                    farthest = slot;
                }
            }
            self.cache.remove(farthest);
        }
    }

    /// 后台把前后各一张解码好，翻页时直接命中缓存。
    fn preload(&mut self, cx: &mut Context<Self>) {
        let viewport = self.viewport;
        for offset in [-1i64, 1] {
            let target = self.index as i64 + offset;
            if target < 0 || target as usize >= self.list.len() {
                continue;
            }
            let path = self.list[target as usize].clone();
            if path == self.path
                || self.cache.iter().any(|entry| entry.path == path)
                || !self.preloading.insert(path.clone())
            {
                continue;
            }

            cx.spawn(async move |this, cx| {
                let decode_path = path.clone();
                let prepared = cx
                    .background_executor()
                    .spawn(async move {
                        decode::decode(&decode_path).and_then(|rgba| {
                            resize::fit_to_viewport(
                                rgba,
                                (viewport.0.max(1.0) as u32, viewport.1.max(1.0) as u32),
                            )
                        })
                    })
                    .await;

                this.update(cx, |viewer, _cx| {
                    viewer.preloading.remove(&path);
                    if let Ok(rgba) = prepared {
                        let texture = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
                        viewer.cache_insert(path, texture);
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    fn step(&mut self, delta: i64, cx: &mut Context<Self>) {
        let target = self.index as i64 + delta;
        if target >= 0 && (target as usize) < self.list.len() {
            self.show(target as usize, cx);
        }
    }

    fn delete_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.list.is_empty() {
            return;
        }
        match fileops::delete_to_trash(&self.path) {
            Ok(()) => {
                let removed = self.path.clone();
                self.cache.retain(|entry| entry.path != removed);
                if self.index < self.list.len() && self.list[self.index] == removed {
                    self.list.remove(self.index);
                } else {
                    self.list.retain(|candidate| candidate != &removed);
                }
                if self.list.is_empty() {
                    window.remove_window();
                    cx.quit();
                    return;
                }
                let next = self.index.min(self.list.len() - 1);
                self.show(next, cx);
            }
            Err(error) => {
                self.toast = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.title();
        let color = rgb(Palette::for_window(window.appearance()).text);
        let input = cx.new(|cx| TextInput::new(name, color.into(), cx));
        window.focus(&input.read(cx).focus_handle());
        self.renaming = Some(RenameState { input, error: None });
        self.toast = None;
        cx.notify();
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = None;
        window.focus(&self.focus);
        cx.notify();
    }

    fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.renaming.take() else {
            return;
        };
        let input = state.input.clone();
        let name = input.read(cx).text().trim().to_owned();

        match fileops::rename(&self.path, &name) {
            Ok(new_path) => {
                if self.index < self.list.len() {
                    self.list[self.index] = new_path.clone();
                }
                self.path = new_path.clone();
                self.list.sort_by(|a, b| scan::natural_cmp(a, b));
                if let Some(slot) = self.list.iter().position(|candidate| candidate == &new_path) {
                    self.index = slot;
                }
                self.title_pending = Some(self.title());
                window.focus(&self.focus);
            }
            Err(error) => {
                window.focus(&input.read(cx).focus_handle());
                self.renaming = Some(RenameState {
                    input,
                    error: Some(error.to_string()),
                });
            }
        }
        cx.notify();
    }

    fn on_rename_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_none() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                self.cancel_rename(window, cx);
            }
            "enter" => {
                cx.stop_propagation();
                self.commit_rename(window, cx);
            }
            _ => {}
        }
    }

    fn on_wheel(&mut self, event: &ScrollWheelEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.image.0 <= 0.0 {
            return;
        }
        let delta = match event.delta {
            ScrollDelta::Lines(pixels) => pixels.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 40.0,
        };
        if delta.abs() < f32::EPSILON {
            return;
        }

        let cursor = (f32::from(event.position.x), f32::from(event.position.y));
        let target = self.view.scale * 1.2f32.powf(delta / 3.0);
        self.view = view::zoom_at(self.image, self.viewport, self.view, cursor, target);
        self.fit = false;
        cx.notify();
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.drag_last = Some((f32::from(event.position.x), f32::from(event.position.y)));
        self.toast = None;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.drag_last else {
            return;
        };
        let now = (f32::from(event.position.x), f32::from(event.position.y));
        self.view = view::pan(self.image, self.viewport, self.view, (now.0 - last.0, now.1 - last.1));
        self.drag_last = Some(now);
        self.fit = false;
        cx.notify();
    }

    fn on_mouse_up(&mut self, _event: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.drag_last = None;
    }

    fn on_click(&mut self, event: &ClickEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.click_count() != 2 || self.image.0 <= 0.0 {
            return;
        }
        if self.fit {
            let cursor = (f32::from(event.position().x), f32::from(event.position().y));
            self.view = view::zoom_at(self.image, self.viewport, self.view, cursor, 1.0);
            self.fit = false;
        } else {
            self.fit = true;
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            self.on_rename_key(event, window, cx);
            return;
        }

        let center = (self.viewport.0 / 2.0, self.viewport.1 / 2.0);
        if std::env::var_os("MIRA_DEBUG").is_some() {
            eprintln!(
                "key={:?} index={} list={}",
                event.keystroke.key,
                self.index,
                self.list.len()
            );
        }

        match event.keystroke.key.as_str() {
            "escape" => {
                window.remove_window();
                cx.quit();
            }
            "=" | "+" => {
                let target = self.view.scale * 1.25;
                self.view = view::zoom_at(self.image, self.viewport, self.view, center, target);
                self.fit = false;
                cx.notify();
            }
            "-" | "_" => {
                let target = self.view.scale / 1.25;
                self.view = view::zoom_at(self.image, self.viewport, self.view, center, target);
                self.fit = false;
                cx.notify();
            }
            "0" => {
                self.fit = true;
                cx.notify();
            }
            "1" => {
                self.view = view::zoom_at(self.image, self.viewport, self.view, center, 1.0);
                self.fit = false;
                cx.notify();
            }
            "up" | "left" => self.step(-1, cx),
            "down" | "right" => self.step(1, cx),
            "delete" => self.delete_current(window, cx),
            "f2" => self.begin_rename(window, cx),
            "e" if event.keystroke.modifiers.control => self.open_in_explorer(cx),
            _ => {}
        }
    }

    /// 在资源管理器里定位当前图片（选中该文件）。
    fn open_in_explorer(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        // 分开传参：把 `/select,` 和路径作为两个 argv。若拼成一个带引号的参数，
        // Rust 会为内嵌的 `"` 做转义，explorer 解析失败后会回落到桌面。
        let result = std::process::Command::new("explorer")
            .arg("/select,")
            .arg(&path)
            .spawn();
        if result.is_err() {
            self.toast = Some("打开文件夹失败".to_owned());
            cx.notify();
        }
    }

    fn on_drop(&mut self, paths: &ExternalPaths, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = paths.paths().iter().find(|path| scan::is_supported(path)) {
            self.open_path(path.clone(), cx);
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let window_size = window.bounds().size;
        self.viewport = (f32::from(window_size.width), f32::from(window_size.height));
        let palette = Palette::for_window(window.appearance());

        if self.renaming.is_none() {
            window.focus(&self.focus);
        }
        if let Some(title) = self.title_pending.take() {
            window.set_window_title(&title);
        }

        if let Some(rgba) = self.pending.take() {
            self.start_texture_build(rgba, cx);
        }

        if self.fit {
            self.view = view::fitted(self.image, self.viewport);
        } else {
            self.view = view::clamp(self.image, self.viewport, self.view);
        }

        let image_bounds = Bounds {
            origin: point(px(self.view.offset.0), px(self.view.offset.1)),
            size: size(
                px(self.image.0 * self.view.scale),
                px(self.image.1 * self.view.scale),
            ),
        };
        let paint: Option<(Arc<RenderImage>, Bounds<Pixels>)> =
            self.texture.clone().map(|texture| (texture, image_bounds));

        let placeholder: Option<String> = match &self.status {
            Status::Loading => Some("载入中…".to_owned()),
            Status::Error(message) => Some(message.clone()),
            Status::Ready if self.texture.is_none() => Some("载入中…".to_owned()),
            Status::Ready => None,
        };

        let file_name = self.title();

        // 右侧索引条：鼠标进入窗口才出现（隐藏时不占点击区域）。
        // 样式参考 Hermes：只有一列短细线，没有底槽、没有阴影、没有胶囊。
        let window_hovered = window.is_window_hovered();
        let ticks = if self.list.len() > 1 && window_hovered {
            let total = self.list.len();
            let max_lines = (((self.viewport.1 - 120.0) / 15.0) as usize).clamp(5, MAX_TICKS);
            let start = if total <= max_lines {
                0
            } else {
                self.index
                    .saturating_sub(max_lines / 2)
                    .min(total - max_lines)
            };
            let end = (start + max_lines).min(total);

            let mut lines = div().flex().flex_col().items_end().gap(px(5.5));
            for slot in start..end {
                let selected = slot == self.index;
                let bar = if selected {
                    div()
                        .w(px(16.))
                        .h(px(2.))
                        .rounded_full()
                        .bg(rgb(palette.accent))
                        .into_any_element()
                } else {
                    div()
                        .id(("tick-bar", slot))
                        .w(px(9.))
                        .h(px(1.5))
                        .rounded_full()
                        .bg(palette.tick())
                        .hover(|style| style.bg(palette.tick_hover()))
                        .into_any_element()
                };
                lines = lines.child(
                    div()
                        .id(("tick", slot))
                        .h(px(9.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(bar)
                        .on_click(cx.listener(move |this, _, _, cx| this.show(slot, cx))),
                );
            }

            let rail = div()
                .absolute()
                .right(px(7.))
                .top(px(0.))
                .bottom(px(0.))
                .flex()
                .items_center()
                .justify_end()
                .child(lines);

            Some(
                rail.with_animation(
                    ("ticks", self.index),
                    Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                    move |el, t| el.opacity(t),
                )
                .into_any_element(),
            )
        } else {
            None
        };

        let rename_overlay = self.renaming.as_ref().map(|state| {
            div()
                .absolute()
                .bottom(px(34.))
                .left(px(0.))
                .right(px(0.))
                .flex()
                .justify_center()
                .on_key_down(cx.listener(Self::on_rename_key))
                .child(
                    div()
                        .w(px(440.))
                        .p(px(10.))
                        .rounded(px(10.))
                        .bg(rgb(palette.panel))
                        .border_1()
                        .border_color(rgb(palette.panel_border))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .child("重命名 · Enter 确认 · Esc 取消"),
                        )
                        .child(state.input.clone())
                        .children(state.error.as_ref().map(|error| {
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(palette.error_text))
                                .child(error.clone())
                        })),
                )
                .into_any_element()
        });

        let toast = self.toast.clone().map(|message| {
            div()
                .absolute()
                .bottom(px(34.))
                .left(px(0.))
                .right(px(0.))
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
        });

        div()
            .id("root")
            .relative()
            .size_full()
            .bg(rgb(palette.bg))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_click(cx.listener(Self::on_click))
            .on_drop(cx.listener(Self::on_drop))
            .child(
                canvas(
                    move |_bounds, _window, _cx| paint,
                    move |_bounds, state: Option<(Arc<RenderImage>, Bounds<Pixels>)>, window, _cx| {
                        if let Some((image, bounds)) = state {
                            let _ = window.paint_image(bounds, Corners::default(), image, 0, false);
                        }
                    },
                )
                .size_full(),
            )
            .children(placeholder.map(|text| {
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(palette.muted))
                    .child(text)
            }))
            .children(ticks)
            // 顶部拖动条：交给系统 HTCAPTION
            .child(
                div()
                    .id("titlebar-drag")
                    .absolute()
                    .top(px(0.))
                    .left(px(0.))
                    .right(px(0.))
                    .h(px(36.))
                    .window_control_area(WindowControlArea::Drag),
            )
            // 关闭按钮：悬停浮现
            .child(
                div()
                    .id("close")
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(gpui::black().opacity(0.45))
                    .text_color(gpui::white())
                    .opacity(0.35)
                    .hover(|style| style.opacity(1.0).bg(gpui::black().opacity(0.75)))
                    .child("×")
                    .on_click(|_, window, cx| {
                        window.remove_window();
                        cx.quit();
                    }),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(8.))
                    .left(px(12.))
                    .text_size(px(12.))
                    .text_color(rgb(palette.faint))
                    .child(file_name),
            )
            .children(rename_overlay)
            .children(toast)
    }
}

fn fitted_window_size(info: decode::ImageSize, display: (f32, f32)) -> (f32, f32) {
    let max_width = display.0 * 0.85;
    let max_height = display.1 * 0.80;
    let scale = (max_width / info.width as f32)
        .min(max_height / info.height as f32)
        .min(1.0);
    (
        (info.width as f32 * scale).clamp(320.0, max_width),
        (info.height as f32 * scale).clamp(240.0, max_height),
    )
}

#[cfg(windows)]
fn center_next_dialog() {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId,
        SetForegroundWindow, SetWindowPos, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOSIZE,
        SWP_NOZORDER,
    };

    struct Ctx {
        pid: u32,
        hwnd: HWND,
    }

    unsafe extern "system" fn find_dialog(hwnd: HWND, lparam: LPARAM) -> i32 {
        let ctx = unsafe { &mut *(lparam as *mut Ctx) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != ctx.pid {
            return 1;
        }
        let mut class = [0u16; 32];
        let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        if len > 0 && String::from_utf16_lossy(&class[..len as usize]) == "#32770" {
            ctx.hwnd = hwnd;
            return 0;
        }
        1
    }

    // rfd 的对话框没有 owner，系统会把 960×540 的对话框摆在屏幕左上角。
    // 这里等它出现后挪到屏幕正中；用本进程的 DPI 上下文计算，混合 DPI 也不会偏。
    std::thread::spawn(|| {
        let mut ctx = Ctx {
            pid: std::process::id(),
            hwnd: std::ptr::null_mut(),
        };
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(30));
            unsafe { EnumWindows(Some(find_dialog), &mut ctx as *mut Ctx as LPARAM) };
            if !ctx.hwnd.is_null() {
                break;
            }
        }
        if ctx.hwnd.is_null() {
            return;
        }
        // 没有 owner 的对话框可能开在别的窗口后面，先把它提到前台。
        unsafe { SetForegroundWindow(ctx.hwnd) };
        // 文件对话框会恢复上次的位置，恢复动作发生在我们第一次移动之后，
        // 所以多摆几次，最后一次盖过它的恢复。
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(150));
            unsafe {
                let mut rect = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                if GetWindowRect(ctx.hwnd, &mut rect) == 0 {
                    return;
                }
                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                let cx = GetSystemMetrics(SM_CXSCREEN);
                let cy = GetSystemMetrics(SM_CYSCREEN);
                SetWindowPos(
                    ctx.hwnd,
                    std::ptr::null_mut(),
                    (cx - width) / 2,
                    (cy - height) / 2,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    });
}

fn pick_image() -> Option<PathBuf> {
    #[cfg(windows)]
    center_next_dialog();
    rfd::FileDialog::new()
        .set_title("Mira — 选择图片")
        .add_filter("图片", &["jpg", "jpeg", "png", "webp", "bmp", "gif", "ico"])
        .pick_file()
}

fn main() {
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        // 从开始菜单启动时没有图片参数：弹系统文件选择框，选完直接打开。
        match pick_image() {
            Some(path) => args.push(path.into_os_string()),
            None => return,
        }
    }
    let Some(first) = args.first() else {
        eprintln!(
            "Mira {} — 极简看图器\nusage: mira <image> | mira --install | mira --uninstall | mira --register | mira --unregister | mira --set-default | mira --version",
            env!("CARGO_PKG_VERSION")
        );
        std::process::exit(2);
    };
    let first = PathBuf::from(first);

    if let Some(flag) = first.to_str() {
        if matches!(flag, "--version" | "-v" | "-V") {
            println!("Mira {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        let quiet = args
            .iter()
            .any(|arg| arg.to_str() == Some("--quiet") || arg.to_str() == Some("--silent"));
        match flag.to_ascii_lowercase().as_str() {
            "--register" | "--unregister" => {
                let exe = std::env::current_exe().expect("current exe");
                let result = if flag.eq_ignore_ascii_case("--register") {
                    assoc::register(&exe)
                } else {
                    assoc::unregister()
                };
                match result {
                    Ok(()) => install::notify(&format!("{flag} ok"), false),
                    Err(error) => {
                        install::notify(&format!("{flag} 失败：{error}"), true);
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--install" => {
                match install::install() {
                    Ok(message) => install::notify(&message, false),
                    Err(error) => {
                        install::notify(&error, true);
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--uninstall" => {
                if !quiet
                    && !install::confirm(
                        "确定卸载 Mira？\n\n会移除开始菜单快捷方式、右键菜单、文件关联和程序文件。",
                    )
                {
                    return;
                }
                match install::uninstall() {
                    Ok(message) => install::notify(&message, false),
                    Err(error) => {
                        install::notify(&error, true);
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--set-default" => {
                if let Err(error) = assoc::set_default() {
                    install::notify(&format!("打开默认应用设置失败：{error}"), true);
                }
                return;
            }
            _ => {}
        }
    }

    let path = first;

    Application::new().run(move |cx: &mut App| {
        cx.bind_keys(text_input::bindings());

        let displays = cx.displays();
        if std::env::var_os("MIRA_DEBUG").is_some() {
            for display in &displays {
                eprintln!("display bounds={:?}", display.bounds());
            }
        }
        // 没有记忆时按主屏尺寸决定开窗大小（displays 的顺序不保证主屏在前）。
        let display_size = cx
            .primary_display()
            .map(|display| {
                let bounds = display.bounds();
                (f32::from(bounds.size.width), f32::from(bounds.size.height))
            })
            .unwrap_or((1920.0, 1080.0));

        let (width, height) = match decode::probe(&path) {
            Ok(info) => fitted_window_size(info, display_size),
            Err(_) => (1280.0, 800.0),
        };

        let window_size = size(px(width), px(height));

        // 恢复上次的位置/大小。只恢复主屏上的记忆：
        // GPUI 0.2.2 在混合 DPI 的多屏上放置窗口不可靠（会把窗口算到屏幕外），
        // 与其回到一个错位置，不如回到主屏居中。
        // 主屏之外的记忆（拔了副屏、或在副屏关的窗口）直接丢弃。
        let primary = cx.primary_display();
        let memory = state::Memory::load().filter(|memory| {
            let Some(display) = primary.as_ref() else {
                return true;
            };
            let bounds = display.bounds();
            let left = f32::from(bounds.origin.x);
            let top = f32::from(bounds.origin.y);
            let right = left + f32::from(bounds.size.width);
            let bottom = top + f32::from(bounds.size.height);
            let center_x = memory.x + memory.w / 2.0;
            let center_y = memory.y + memory.h / 2.0;
            (left..right).contains(&center_x) && (top..bottom).contains(&center_y)
        });

        if std::env::var_os("MIRA_DEBUG").is_some() {
            eprintln!("memory={memory:?}");
        }

        let window_bounds = match memory {
            Some(memory) => {
                let bounds = Bounds::new(
                    point(px(memory.x), px(memory.y)),
                    size(px(memory.w), px(memory.h)),
                );
                if memory.maximized {
                    WindowBounds::Maximized(bounds)
                } else {
                    WindowBounds::Windowed(bounds)
                }
            }
            None => WindowBounds::Windowed(Bounds::centered(None, window_size, cx)),
        };

        let title = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "Mira".to_owned());
        let path_for_view = path.clone();

        cx.open_window(
            WindowOptions {
                window_bounds: Some(window_bounds),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                window_min_size: Some(size(px(320.), px(240.))),
                ..Default::default()
            },
            move |window, cx| {
                if std::env::var_os("MIRA_DEBUG").is_some() {
                    eprintln!("opened bounds={:?} scale={:?}", window.bounds(), window.scale_factor());
                }
                let view = cx.new(|cx| Viewer::new(path_for_view.clone(), cx));
                view.update(cx, |view, cx| {
                    view.attach_appearance(window, cx);
                    view.attach_bounds_memory(window, cx);
                });
                view
            },
        )
        .expect("open window");

        cx.activate(true);
    });
}
