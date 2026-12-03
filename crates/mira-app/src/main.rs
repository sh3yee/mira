//! Mira：双击即开的极简看图器。
//!
//! 这个 crate 只做「壳」：窗口、事件、纹理上传。所有可测逻辑在 `mira-core`。

// 发布版走 Windows 子系统：双击图片不会闪一个黑色控制台窗口。
// 需要命令行输出时用 `MIRA_SILENT=1` 并重定向 stdout。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assoc;
mod chrome;
mod edit_mode;
mod icons;
mod install;
mod state;
mod text_input;
mod theme;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Application, Bounds, ClickEvent, Context, Corners,
    CursorStyle, Entity, ExternalPaths, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Render, RenderImage, ScrollDelta, ScrollWheelEvent,
    Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions, canvas, div,
    ease_out_quint, point, prelude::*, px, rgb, size, svg,
};
use image::RgbaImage;
use mira_core::{decode, fileops, resize, scan, view};

use crate::edit_mode::{EditMode, EditSession, ExitIntent};
use crate::text_input::TextInput;
use crate::theme::Palette;

/// 纹理缓存张数（当前 + 前后预加载）
const CACHE_CAP: usize = 5;
/// 索引条最多显示多少条线（仍会按窗口高度收窄）
const MAX_TICKS: usize = 40;
/// View/Edit 共用的上下 chrome 高度，和 WPS 看图对齐。
const HEADER_H: f32 = edit_mode::BAR_H;
const FOOTER_H: f32 = edit_mode::STATUS_H;

/// GPUI 的 `RenderImage` 按 BGRA 解释字节；`image` 解码得到的是 RGBA。
/// 上传前交换 R/B 并预乘 alpha，否则红蓝会互换（截图里橙色会显示成蓝色）。
pub(crate) fn render_image_from_rgba(mut rgba: RgbaImage) -> RenderImage {
    for pixel in rgba.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        let premultiply = |channel: u8| ((channel as u16 * a as u16) / 255) as u8;
        *pixel = image::Rgba([premultiply(b), premultiply(g), premultiply(r), a]);
    }
    RenderImage::new(vec![image::Frame::new(rgba)])
}

/// 性能验收模式：`--bench` 打首帧耗时，`--bench-fps` 连续重绘 3 秒打帧率。
#[derive(Clone, Copy, PartialEq, Eq)]
enum BenchKind {
    FirstFrame,
    Fps,
}

struct Bench {
    kind: BenchKind,
    start: std::time::Instant,
}

static BENCH: std::sync::OnceLock<Bench> = std::sync::OnceLock::new();
static BENCH_FIRST_PAINT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static BENCH_FPS: std::sync::OnceLock<std::sync::Mutex<FpsState>> = std::sync::OnceLock::new();

// 首帧拆解：进程启动 → GPUI 就绪 / 探测完成 / 解码耗时 / 纹理耗时。
static BENCH_APP_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BENCH_WINDOW_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BENCH_PROBE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BENCH_DECODE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BENCH_TEXTURE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn bench_enabled() -> bool {
    BENCH.get().is_some()
}

fn bench_mark(cell: &std::sync::atomic::AtomicU64) {
    if let Some(bench) = BENCH.get() {
        cell.store(bench.start.elapsed().as_millis() as u64, std::sync::atomic::Ordering::SeqCst);
    }
}

fn bench_store_ms(cell: &std::sync::atomic::AtomicU64, duration: std::time::Duration) {
    if bench_enabled() {
        cell.store(duration.as_millis() as u64, std::sync::atomic::Ordering::SeqCst);
    }
}

fn bench_store_max_ms(cell: &std::sync::atomic::AtomicU64, duration: std::time::Duration) {
    if bench_enabled() {
        let ms = duration.as_millis() as u64;
        cell.fetch_max(ms, std::sync::atomic::Ordering::SeqCst);
    }
}

fn bench_load(cell: &std::sync::atomic::AtomicU64) -> u64 {
    cell.load(std::sync::atomic::Ordering::SeqCst)
}

struct FpsState {
    started: Option<std::time::Instant>,
    last: Option<std::time::Instant>,
    intervals: Vec<f64>,
    done: bool,
}

impl FpsState {
    fn new() -> Self {
        Self {
            started: None,
            last: None,
            intervals: Vec::new(),
            done: false,
        }
    }
}

/// 在图真正画到屏幕上时记录数据；只在 bench 模式启用。
fn bench_paint(window: &mut Window) {
    let Some(bench) = BENCH.get() else {
        return;
    };

    match bench.kind {
        BenchKind::FirstFrame => {
            if !BENCH_FIRST_PAINT.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let elapsed = bench.start.elapsed().as_secs_f64() * 1000.0;
                println!(
                    "MIRA_BENCH first_frame_ms={elapsed:.1} app_ms={} window_ms={} probe_ms={} decode_ms={} texture_ms={}",
                    bench_load(&BENCH_APP_MS),
                    bench_load(&BENCH_WINDOW_MS),
                    bench_load(&BENCH_PROBE_MS),
                    bench_load(&BENCH_DECODE_MS),
                    bench_load(&BENCH_TEXTURE_MS),
                );
            }
        }
        BenchKind::Fps => {
            let state = BENCH_FPS.get_or_init(|| std::sync::Mutex::new(FpsState::new()));
            let mut state = state.lock().unwrap();
            if state.done {
                return;
            }

            let now = std::time::Instant::now();
            let Some(started) = state.started else {
                state.started = Some(now);
                state.last = Some(now);
                drop(state);
                window.request_animation_frame();
                return;
            };

            if let Some(last) = state.last {
                state.intervals.push((now - last).as_secs_f64() * 1000.0);
            }
            state.last = Some(now);

            let elapsed = now.duration_since(started).as_secs_f64();
            if elapsed < 3.0 {
                drop(state);
                window.request_animation_frame();
                return;
            }

            state.done = true;
            let intervals = std::mem::take(&mut state.intervals);
            drop(state);

            let frames = intervals.len();
            if frames == 0 {
                println!("MIRA_BENCH fps=0 frames=0");
                return;
            }
            let mean = intervals.iter().sum::<f64>() / frames as f64;
            let mut sorted = intervals;
            sorted.sort_by(|a, b| a.total_cmp(b));
            let p95 = sorted[((frames as f64 * 0.95) as usize).min(frames - 1)];
            let fps = frames as f64 / elapsed;
            println!(
                "MIRA_BENCH fps={fps:.1} frames={frames} mean_ms={mean:.2} p95_ms={p95:.2}"
            );
        }
    }
}

struct Cached {
    path: PathBuf,
    texture: Arc<RenderImage>,
}

struct RenameState {
    input: Entity<TextInput>,
    error: Option<String>,
}

/// 启动时提前在独立线程解码，和 GPUI 初始化并行；窗口出来后直接取结果。
type InitialDecode = std::sync::mpsc::Receiver<mira_core::Result<RgbaImage>>;

struct Viewer {
    list: Vec<PathBuf>,
    index: usize,
    path: PathBuf,
    initial_decode: Option<InitialDecode>,
    initial_texture: Option<Arc<RenderImage>>,
    initial_error: Option<String>,
    /// 解码完成、还没缩成纹理的像素
    pending: Option<RgbaImage>,
    info: Option<decode::ImageSize>,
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
    /// 鼠标是否在窗口内；在就显示上下栏，移出立即收起
    chrome_visible: bool,
    /// 是否已经历过一次显示（用于避免启动时先闪一下）
    chrome_anim_seen: bool,
    chrome_anim_epoch: u64,
    /// 鼠标靠近哪条边，用来显示窗口边界提示
    edge_hint: Option<chrome::Edge>,
    /// View / Edit 双态
    mode: EditMode,
    /// 编辑会话；进入 Edit 后异步解码原图，完成前为 None
    editor: Option<EditSession>,
    edit_loading: bool,
    edit_texture_generation: u64,
    edit_error: Option<String>,
    /// 进入编辑前的视图状态，放弃修改退出时恢复
    edit_restore: Option<(view::View, bool)>,
    /// 未保存确认弹层：记录确认后是回看图还是直接关窗
    edit_exit_prompt: Option<ExitIntent>,
    /// 「裁剪旋转」卡内的折叠区；默认收起，和 WPS 的参数面板一致
    rotate_section_open: bool,
    resize_section_open: bool,
    straighten_section_open: bool,
    ai_expand_open: bool,
    ai_expand_mode: usize,
    ai_expand_ratio: usize,
    slider_drag: Option<crate::edit_mode::SliderId>,
    rotate_angle: i16,
    rotate_free_op_index: Option<usize>,
    watermark_selected: Option<usize>,
    watermark_favorite: Option<state::FavoriteWatermark>,
    watermark_text: String,
    watermark_font: usize,
    watermark_size: u32,
    watermark_bold: bool,
    watermark_tile: bool,
    watermark_opacity: u32,
    watermark_angle: i16,
    watermark_spacing: u32,
    watermark_color: [u8; 4],
    watermark_op_index: Option<usize>,
    watermark_input: Option<Entity<TextInput>>,
    watermark_number_input: Option<(crate::edit_mode::WatermarkField, Entity<TextInput>)>,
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

/// 开窗前视口已知：直接把启动图缩成纹理，窗口创建完即可首帧。
fn prepare_initial_texture(
    rx: Option<InitialDecode>,
    viewport: Option<(u32, u32)>,
) -> (Option<Arc<RenderImage>>, Option<InitialDecode>, Option<String>) {
    let Some(rx) = rx else {
        return (None, None, None);
    };
    // 最大化窗口的视口由系统决定，没预缩过的原图留给后面的后台任务。
    let Some(viewport) = viewport else {
        return (None, Some(rx), None);
    };
    match rx.try_recv() {
        Ok(Ok(rgba)) => {
            let started = std::time::Instant::now();
            let resized = resize::fit_to_viewport(rgba, viewport);
            bench_store_max_ms(&BENCH_TEXTURE_MS, started.elapsed());
            match resized {
                Ok(rgba) => (
                    Some(Arc::new(render_image_from_rgba(rgba))),
                    None,
                    None,
                ),
                Err(error) => (None, None, Some(error.to_string())),
            }
        }
        Ok(Err(error)) => (None, None, Some(error.to_string())),
        Err(std::sync::mpsc::TryRecvError::Empty) => (None, Some(rx), None),
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            (None, None, Some("解码线程意外退出".to_owned()))
        }
    }
}

impl Viewer {
    fn new(
        path: PathBuf,
        initial_texture: Option<Arc<RenderImage>>,
        initial_decode: Option<InitialDecode>,
        initial_error: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let info = decode::probe(&path).ok();
        let image = info.map(|info| info.as_f32()).unwrap_or((1.0, 1.0));

        let mut viewer = Self {
            list: Vec::new(),
            index: 0,
            path: PathBuf::new(),
            initial_decode,
            initial_texture,
            initial_error,
            pending: None,
            info,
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
            chrome_visible: false,
            chrome_anim_seen: false,
            chrome_anim_epoch: 0,
            edge_hint: None,
            mode: EditMode::View,
            editor: None,
            edit_loading: false,
            edit_texture_generation: 0,
            edit_error: None,
            edit_restore: None,
            edit_exit_prompt: None,
            rotate_section_open: false,
            resize_section_open: false,
            straighten_section_open: false,
            ai_expand_open: false,
            ai_expand_mode: 0,
            ai_expand_ratio: 0,
            slider_drag: None,
            rotate_angle: 0,
            rotate_free_op_index: None,
            watermark_selected: None,
            watermark_favorite: state::FavoriteWatermark::load(),
            watermark_text: "文本水印".to_owned(),
            watermark_font: 0,
            watermark_size: 32,
            watermark_bold: false,
            watermark_tile: true,
            watermark_opacity: 100,
            watermark_angle: -15,
            watermark_spacing: 133,
            watermark_color: [128, 128, 128, 255],
            watermark_op_index: None,
            watermark_input: None,
            watermark_number_input: None,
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

    /// 系统关闭（Alt+F4 / 任务栏关闭）先走编辑态的未保存确认。
    fn attach_close_guard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(view) = handle.upgrade() else {
                return true;
            };
            view.update(cx, |this, cx| this.allow_window_close(window, cx))
        });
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
            if let Some(texture) = self.initial_texture.take() {
                self.cache_insert(self.path.clone(), texture.clone());
                self.texture = Some(texture);
                self.status = Status::Ready;
            } else if let Some(error) = self.initial_error.take() {
                self.status = Status::Error(error.clone());
                self.toast = Some(error);
            } else if let Some(rx) = self.initial_decode.take() {
                self.await_initial_decode(rx, cx);
            } else {
                self.decode_current(cx);
            }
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
                .spawn(async move {
                    let started = std::time::Instant::now();
                    let decoded = decode::decode(&path);
                    bench_store_ms(&BENCH_DECODE_MS, started.elapsed());
                    decoded
                })
                .await;

            this.update(cx, |viewer, cx| viewer.apply_decoded(decoded, generation, cx))
                .ok();
        })
        .detach();
    }

    /// 取启动线程的解码结果（和 GPUI 初始化并行，省掉首帧里最大的一段串行时间）。
    fn await_initial_decode(&mut self, rx: InitialDecode, cx: &mut Context<Self>) {
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    rx.recv().unwrap_or_else(|_| {
                        Err(mira_core::Error::Decode("解码线程意外退出".to_owned()))
                    })
                })
                .await;
            this.update(cx, |viewer, cx| viewer.apply_decoded(decoded, generation, cx))
                .ok();
        })
        .detach();
    }

    fn apply_decoded(
        &mut self,
        decoded: mira_core::Result<RgbaImage>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.generation != generation {
            return;
        }
        match decoded {
            Ok(rgba) => {
                // 尺寸以 show() 里的 probe 为准：这里拿到的可能是已按视口缩过的纹理。
                self.pending = Some(rgba);
                self.status = Status::Ready;
            }
            Err(error) => {
                self.status = Status::Error(error.to_string());
                self.toast = Some(error.to_string());
            }
        }
        cx.notify();
    }

    /// 视口已知后，把原图缩成纹理（后台线程，避免卡 UI）。
    fn start_texture_build(&mut self, rgba: RgbaImage, cx: &mut Context<Self>) {
        let viewport = self.viewport;
        let generation = self.generation;

        cx.spawn(async move |this, cx| {
            let texture = cx
                .background_executor()
                .spawn(async move {
                    let started = std::time::Instant::now();
                    let resized = resize::fit_to_viewport(
                        rgba,
                        (viewport.0.max(1.0) as u32, viewport.1.max(1.0) as u32),
                    );
                    bench_store_max_ms(&BENCH_TEXTURE_MS, started.elapsed());
                    resized
                })
                .await;

            this.update(cx, |viewer, cx| {
                if viewer.generation != generation {
                    return;
                }
                match texture {
                    Ok(rgba) => {
                        let texture = Arc::new(render_image_from_rgba(rgba));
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
                        let texture = Arc::new(render_image_from_rgba(rgba));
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

    fn on_wheel(&mut self, event: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditMode::Edit {
            self.on_edit_wheel(event, window, cx);
            return;
        }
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

        let cursor = (
            f32::from(event.position.x),
            f32::from(event.position.y) - self.canvas_top(),
        );
        let canvas = self.canvas_size();
        if cursor.1 < 0.0 || cursor.1 > canvas.1 {
            return;
        }
        let target = self.view.scale * 1.2f32.powf(delta / 3.0);
        self.view = view::zoom_at(self.image, canvas, self.view, cursor, target);
        self.fit = false;
        cx.notify();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        let width = self.viewport.0;
        let height = self.viewport.1;
        if std::env::var_os("MIRA_DEBUG").is_some() {
            eprintln!("mousedown x={x:.1} y={y:.1} click={} viewport={width:.0}x{height:.0}", event.click_count);
        }

        // 顶栏按钮/底部状态条由各自的子元素处理，不触发画布拖动。
        if self.mode == EditMode::View
            && self.chrome_visible
            && (y < HEADER_H || y > height - FOOTER_H)
        {
            self.drag_last = None;
            return;
        }

        // Edit 态顶部 56px 是全局栏，按钮由子元素处理；不让它触发窗口拖动/缩放。
        if self.mode == EditMode::Edit && y < edit_mode::BAR_H {
            self.drag_last = None;
            self.on_edit_mouse_down(event, window, cx);
            return;
        }

        // 四边/四角优先，其次是画布拖动。
        if let Some(edge) = chrome::edge_at(x, y, width, height) {
            self.drag_last = None;
            chrome::begin_resize(window, edge);
            return;
        }

        if self.mode == EditMode::Edit {
            self.drag_last = None;
            self.on_edit_mouse_down(event, window, cx);
            return;
        }

        self.drag_last = Some((x, y));
        self.toast = None;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditMode::Edit {
            self.on_edit_mouse_move(event, window, cx);
            return;
        }
        let now = (f32::from(event.position.x), f32::from(event.position.y));
        if !self.chrome_visible {
            self.chrome_visible = true;
            self.chrome_anim_epoch = self.chrome_anim_epoch.wrapping_add(1);
            cx.notify();
        }
        let edge = chrome::edge_at(now.0, now.1, self.viewport.0, self.viewport.1);
        if self.edge_hint != edge {
            self.edge_hint = edge;
            cx.notify();
        }

        let Some(last) = self.drag_last else {
            return;
        };
        self.view = view::pan(self.image, self.canvas_size(), self.view, (now.0 - last.0, now.1 - last.1));
        self.drag_last = Some(now);
        self.fit = false;
        cx.notify();
    }

    fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode == EditMode::Edit {
            self.on_edit_mouse_up(event, window, cx);
            return;
        }
        self.drag_last = None;
    }

    fn on_click(&mut self, event: &ClickEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditMode::Edit {
            return;
        }
        if event.click_count() != 2 || self.image.0 <= 0.0 {
            return;
        }
        let x = f32::from(event.position().x);
        let y = f32::from(event.position().y);
        // 顶栏和缩放区是窗口交互区，不触发图片的双击缩放。
        if self.chrome_visible
            && (y < HEADER_H
                || y > self.viewport.1 - FOOTER_H
                || chrome::edge_at(x, y, self.viewport.0, self.viewport.1).is_some())
        {
            return;
        }
        let canvas = self.canvas_size();
        if self.fit {
            let cursor = (x, y - self.canvas_top());
            self.view = view::zoom_at(self.image, canvas, self.view, cursor, 1.0);
            self.fit = false;
        } else {
            self.fit = true;
        }
        cx.notify();
    }

    /// View 态真正用来放图片的区域。上下栏是浮层，不再挤压图片，
    /// 这样它们滑入滑出时画布不会跟着跳。
    fn canvas_size(&self) -> (f32, f32) {
        (
            self.viewport.0.max(1.0),
            self.viewport.1.max(1.0),
        )
    }

    fn canvas_top(&self) -> f32 {
        0.0
    }

    fn zoom_view(&mut self, factor: f32, cx: &mut Context<Self>) {
        let canvas = self.canvas_size();
        let center = (canvas.0 / 2.0, canvas.1 / 2.0);
        let target = self.view.scale * factor;
        self.view = view::zoom_at(self.image, canvas, self.view, center, target);
        self.fit = false;
        cx.notify();
    }

    fn set_view_zoom(&mut self, scale: f32, cx: &mut Context<Self>) {
        let canvas = self.canvas_size();
        let center = (canvas.0 / 2.0, canvas.1 / 2.0);
        self.view = view::zoom_at(self.image, canvas, self.view, center, scale);
        self.fit = false;
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == EditMode::Edit {
            self.on_edit_key(event, window, cx);
            return;
        }
        if self.renaming.is_some() {
            self.on_rename_key(event, window, cx);
            return;
        }

        let canvas = self.canvas_size();
        let center = (canvas.0 / 2.0, canvas.1 / 2.0);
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
                self.view = view::zoom_at(self.image, canvas, self.view, center, target);
                self.fit = false;
                cx.notify();
            }
            "-" | "_" => {
                let target = self.view.scale / 1.25;
                self.view = view::zoom_at(self.image, canvas, self.view, center, target);
                self.fit = false;
                cx.notify();
            }
            "0" => {
                self.fit = true;
                cx.notify();
            }
            "1" => {
                self.view = view::zoom_at(self.image, canvas, self.view, center, 1.0);
                self.fit = false;
                cx.notify();
            }
            "up" | "left" => self.step(-1, cx),
            "down" | "right" => self.step(1, cx),
            "delete" => self.delete_current(window, cx),
            "f2" => self.begin_rename(window, cx),
            "e" if event.keystroke.modifiers.control => self.open_in_explorer(cx),
            "e" => self.enter_edit(window, cx),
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
        if self.mode == EditMode::Edit {
            self.toast = Some("退出编辑后再打开其他图片".to_owned());
            cx.notify();
            return;
        }
        if let Some(path) = paths.paths().iter().find(|path| scan::is_supported(path)) {
            self.open_path(path.clone(), cx);
        }
    }

    fn resize_zone(&self, id: &'static str, cursor: CursorStyle) -> gpui::Stateful<gpui::Div> {
        div().id(id).absolute().cursor(cursor)
    }
}

impl Viewer {
    fn render_view_header(
        &self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let compact = self.viewport.0 < 620.0;
        let edit = div()
            .id("open-edit")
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
            .child("编辑")
            .on_click(cx.listener(|this, _, window, cx| {
                this.enter_edit(window, cx);
            }));

        let rename = div()
            .id("rename")
            .h(px(30.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(12.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| {
                style
                    .bg(edit_mode::tint(palette.panel_border, 0.5))
                    .text_color(rgb(palette.text))
            })
            .child("重命名")
            .on_click(cx.listener(|this, _, window, cx| this.begin_rename(window, cx)));

        let delete = div()
            .id("delete")
            .h(px(30.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(12.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| {
                style
                    .bg(edit_mode::tint(palette.error_text, 0.10))
                    .text_color(rgb(palette.error_text))
            })
            .child("删除")
            .on_click(cx.listener(|this, _, window, cx| this.delete_current(window, cx)));

        let locate = div()
            .id("locate")
            .h(px(30.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(12.))
            .text_color(rgb(palette.muted))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| {
                style
                    .bg(edit_mode::tint(palette.panel_border, 0.5))
                    .text_color(rgb(palette.text))
            })
            .child("打开位置")
            .on_click(cx.listener(|this, _, _, cx| this.open_in_explorer(cx)));

        let mut left = div().flex().items_center().gap(px(6.)).child(edit);
        if !compact {
            left = left
                .child(div().w(px(1.)).h(px(20.)).bg(rgb(palette.panel_border)))
                .child(rename)
                .child(delete)
                .child(locate);
        }

        let minimize = view_window_button(
            "view-min",
            "window-min",
            false,
            palette,
            cx.listener(|_, _, window, _| chrome::minimize(window)),
        );
        let maximize = view_window_button(
            "view-max",
            if window.is_maximized() {
                "window-restore"
            } else {
                "window-max"
            },
            false,
            palette,
            cx.listener(|_, _, window, _| chrome::toggle_maximize(window)),
        );
        let close = view_window_button(
            "view-close",
            "window-close",
            true,
            palette,
            cx.listener(|this, _, window, cx| this.close_requested(window, cx)),
        );
        let right = div()
            .flex()
            .items_center()
            .gap(px(0.))
            .child(minimize)
            .child(maximize)
            .child(close);

        let title_width = (self.viewport.0 - 600.0).clamp(120.0, 360.0);
        let title = div()
            .id("view-title-drag")
            .absolute()
            .left(px((self.viewport.0 - title_width) / 2.0))
            .top(px(0.))
            .w(px(title_width))
            .h(px(HEADER_H))
            .flex()
            .items_center()
            .justify_center()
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
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(palette.text))
                    .child(self.title()),
            );

        let visible = self.chrome_visible;
        let seen = self.chrome_anim_seen;
        let epoch = self.chrome_anim_epoch;
        let header = div()
            .id("view-header")
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(HEADER_H))
            .px(px(16.))
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(palette.panel))
            .child(left)
            .child(title)
            .child(right);
        if seen {
            header
                .with_animation(
                    ("view-header", epoch),
                    Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                    move |el, t| {
                        let p = if visible { t } else { 1.0 - t };
                        el.top(px(-HEADER_H * (1.0 - p))).opacity(p)
                    },
                )
                .into_any_element()
        } else {
            header.top(px(-HEADER_H)).opacity(0.).into_any_element()
        }
    }

    fn render_view_footer(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let (width, height) = self
            .info
            .map(|info| (info.width, info.height))
            .unwrap_or((self.image.0 as u32, self.image.1 as u32));
        let size = std::fs::metadata(&self.path)
            .ok()
            .map(|metadata| edit_mode::format_size(metadata.len()))
            .unwrap_or_default();
        let page = format!("{} / {}", self.index + 1, self.list.len());
        let meta = format!("{} × {}  ·  {}", width, height, size);

        let prev = view_nav_button(
            "view-prev",
            "chevron-left",
            self.index > 0,
            palette,
            cx.listener(|this, _, _, cx| this.step(-1, cx)),
        );
        let next = view_nav_button(
            "view-next",
            "chevron-right",
            self.index + 1 < self.list.len(),
            palette,
            cx.listener(|this, _, _, cx| this.step(1, cx)),
        );
        let nav = div()
            .flex()
            .items_center()
            .h(px(26.))
            .px(px(2.))
            .rounded(px(6.))
            .bg(edit_mode::tint(palette.panel_border, 0.35))
            .child(prev)
            .child(
                div()
                    .w(px(46.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.))
                    .text_color(rgb(palette.muted))
                    .child(page),
            )
            .child(next);

        let zoom_out = div()
            .id("view-zoom-out")
            .w(px(24.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(edit_mode::tint(palette.panel_border, 0.55)))
            .child(
                svg()
                    .path(icons::icon_path("window-min"))
                    .size(px(12.))
                    .text_color(rgb(palette.text)),
            )
            .on_click(cx.listener(|this, _, _, cx| this.zoom_view(1.0 / 1.25, cx)));
        let zoom_in = div()
            .id("view-zoom-in")
            .w(px(24.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_color(rgb(palette.text))
            .cursor(CursorStyle::PointingHand)
            .hover(|style| style.bg(edit_mode::tint(palette.panel_border, 0.55)))
            .child(
                svg()
                    .path(icons::icon_path("plus"))
                    .size(px(12.))
                    .text_color(rgb(palette.text)),
            )
            .on_click(cx.listener(|this, _, _, cx| this.zoom_view(1.25, cx)));
        let zoom_label = div()
            .w(px(46.))
            .h(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.))
            .text_color(rgb(palette.text))
            .child(format!("{:.0}%", self.view.scale * 100.0));
        let fit = div()
            .id("view-fit")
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
                    .bg(edit_mode::tint(palette.panel_border, 0.5))
                    .text_color(rgb(palette.text))
            })
            .child("适应")
            .on_click(cx.listener(|this, _, _, cx| {
                this.fit = true;
                cx.notify();
            }));
        let one = div()
            .id("view-one")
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
                    .bg(edit_mode::tint(palette.panel_border, 0.5))
                    .text_color(rgb(palette.text))
            })
            .child("1:1")
            .on_click(cx.listener(|this, _, _, cx| this.set_view_zoom(1.0, cx)));

        let visible = self.chrome_visible;
        let seen = self.chrome_anim_seen;
        let epoch = self.chrome_anim_epoch;
        let footer = div()
            .absolute()
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .h(px(FOOTER_H))
            .pl(px(16.))
            .pr(px(10.))
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(palette.panel))
            .text_size(px(11.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .children((self.list.len() > 1).then_some(nav))
                    .child(div().text_color(rgb(palette.muted)).child(meta)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(26.))
                            .px(px(2.))
                            .rounded(px(6.))
                            .bg(edit_mode::tint(palette.panel_border, 0.35))
                            .child(zoom_out)
                            .child(zoom_label)
                            .child(zoom_in),
                    )
                    .child(fit)
                    .child(one),
            );
        if seen {
            footer
                .with_animation(
                    ("view-footer", epoch),
                    Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                    move |el, t| {
                        let p = if visible { t } else { 1.0 - t };
                        el.bottom(px(-FOOTER_H * (1.0 - p))).opacity(p)
                    },
                )
                .into_any_element()
        } else {
            footer
                .bottom(px(-FOOTER_H))
                .opacity(0.)
                .into_any_element()
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let window_size = window.bounds().size;
        self.viewport = (f32::from(window_size.width), f32::from(window_size.height));
        let palette = Palette::for_window(window.appearance());
        if self.mode == EditMode::View {
            let hovered = window.is_window_hovered();
            if self.chrome_visible != hovered {
                self.chrome_visible = hovered;
                self.chrome_anim_epoch = self.chrome_anim_epoch.wrapping_add(1);
                if !hovered {
                    self.edge_hint = None;
                }
            }
            if self.chrome_visible {
                self.chrome_anim_seen = true;
            }
        }
        let edge_opacity = if self.edge_hint.is_some() { 0.55 } else { 0.0 };

        if self.renaming.is_none() {
            window.focus(&self.focus);
        }
        if let Some(title) = self.title_pending.take() {
            window.set_window_title(&title);
        }

        if let Some(rgba) = self.pending.take() {
            self.start_texture_build(rgba, cx);
        }

        if self.mode == EditMode::Edit {
            self.edit_loading = self.editor.is_none() && self.edit_error.is_none();
            return self.render_edit(window, cx, palette).into_any_element();
        }

        let canvas_area = self.canvas_size();
        if self.fit {
            self.view = view::fitted_padded(self.image, canvas_area, view::FIT_PADDING);
        } else {
            self.view = view::clamp(self.image, canvas_area, self.view);
        }

        let image_bounds = Bounds {
            origin: point(
                px(self.view.offset.0),
                px(self.canvas_top() + self.view.offset.1),
            ),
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

        // 右侧索引条：鼠标进入窗口才出现（隐藏时不占点击区域）。
        // 样式参考 Hermes：只有一列短细线，没有底槽、没有阴影、没有胶囊。
        let window_hovered = window.is_window_hovered();
        let ticks = if self.list.len() > 1 && window_hovered {
            let total = self.list.len();
            let max_lines = (((self.viewport.1 - HEADER_H - FOOTER_H - 40.0) / 15.0) as usize)
                .clamp(5, MAX_TICKS);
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
                let group = format!("tick-group-{slot}");
                let hover_group = group.clone();
                let label_group = group.clone();
                let bar = if selected {
                    div()
                        .w(px(18.))
                        .h(px(2.5))
                        .rounded_full()
                        .bg(rgb(palette.accent))
                        .into_any_element()
                } else {
                    div()
                        .w(px(9.))
                        .h(px(1.5))
                        .rounded_full()
                        .bg(palette.tick())
                        .group_hover(hover_group, |style| {
                            style
                                .w(px(19.))
                                .h(px(2.5))
                                .bg(rgb(palette.accent))
                        })
                        .into_any_element()
                };
                let name = self
                    .list
                    .get(slot)
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let label = if name.is_empty() {
                    format!("{} / {}", slot + 1, total)
                } else {
                    format!("{} · {}", slot + 1, name)
                };
                lines = lines.child(
                    div()
                        .id(("tick", slot))
                        .relative()
                        .group(group)
                        .w(px(30.))
                        .h(px(10.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .cursor(CursorStyle::PointingHand)
                        .child(
                            div()
                                .absolute()
                                .right(px(22.))
                                .top(px(-4.))
                                .h(px(18.))
                                .px(px(6.))
                                .max_w(px(260.))
                                .truncate()
                                .flex()
                                .items_center()
                                .rounded(px(5.))
                                .bg(rgb(palette.text))
                                .text_size(px(10.))
                                .text_color(rgb(palette.panel))
                                .opacity(0.)
                                .group_hover(label_group, |style| style.opacity(1.))
                                .child(label),
                        )
                        .child(bar)
                        .on_click(cx.listener(move |this, _, _, cx| this.show(slot, cx))),
                );
            }

            let rail = div()
                .absolute()
                .right(px(10.))
                .top(px(HEADER_H))
                .bottom(px(FOOTER_H))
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
                .bottom(px(FOOTER_H + 12.))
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
                .bottom(px(FOOTER_H + 12.))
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
            .bg(rgb(palette.panel))
            .track_focus(&self.focus)
            .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                if this.mode != EditMode::View {
                    return;
                }
                let inside = *hovered || window.is_window_hovered();
                if this.chrome_visible != inside {
                    this.chrome_visible = inside;
                    this.chrome_anim_epoch = this.chrome_anim_epoch.wrapping_add(1);
                    if !inside {
                        this.edge_hint = None;
                    }
                    cx.notify();
                } else if !inside && this.edge_hint.is_some() {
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
            .on_drop(cx.listener(Self::on_drop))
            .child(
                canvas(
                    move |_bounds, _window, _cx| paint,
                    move |_bounds, state: Option<(Arc<RenderImage>, Bounds<Pixels>)>, window, _cx| {
                        if let Some((image, bounds)) = state {
                            bench_paint(window);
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
            // 窗口边界提示：鼠标靠近四边/四角时浮出一圈 1px 内描边。
            // 只在靠近时出现，平时保持纯图。
            .child(
                div()
                    .absolute()
                    .top(px(0.))
                    .left(px(0.))
                    .right(px(0.))
                    .h(px(1.))
                    .bg(rgb(palette.faint))
                    .opacity(edge_opacity),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(0.))
                    .left(px(0.))
                    .right(px(0.))
                    .h(px(1.))
                    .bg(rgb(palette.faint))
                    .opacity(edge_opacity),
            )
            .child(
                div()
                    .absolute()
                    .top(px(0.))
                    .bottom(px(0.))
                    .left(px(0.))
                    .w(px(1.))
                    .bg(rgb(palette.faint))
                    .opacity(edge_opacity),
            )
            .child(
                div()
                    .absolute()
                    .top(px(0.))
                    .bottom(px(0.))
                    .right(px(0.))
                    .w(px(1.))
                    .bg(rgb(palette.faint))
                    .opacity(edge_opacity),
            )
            .child(self.render_view_header(palette, window, cx))
            // 八向缩放：透明命中区 + 原生 WM_NCLBUTTONDOWN，比系统的几像素边框好抓
            .child(
                self.resize_zone("rz-top", CursorStyle::ResizeUpDown)
                    .top(px(0.))
                    .left(px(chrome::EDGE))
                    .right(px(chrome::EDGE))
                    .h(px(chrome::EDGE)),
            )
            .child(
                self.resize_zone("rz-bottom", CursorStyle::ResizeUpDown)
                    .bottom(px(0.))
                    .left(px(chrome::EDGE))
                    .right(px(chrome::EDGE))
                    .h(px(chrome::EDGE)),
            )
            .child(
                self.resize_zone("rz-left", CursorStyle::ResizeLeftRight)
                    .left(px(0.))
                    .top(px(chrome::EDGE))
                    .bottom(px(chrome::EDGE))
                    .w(px(chrome::EDGE)),
            )
            .child(
                self.resize_zone("rz-right", CursorStyle::ResizeLeftRight)
                    .right(px(0.))
                    .top(px(chrome::EDGE))
                    .bottom(px(chrome::EDGE))
                    .w(px(chrome::EDGE)),
            )
            .child(
                self.resize_zone("rz-top-left", CursorStyle::ResizeUpLeftDownRight)
                    .top(px(0.))
                    .left(px(0.))
                    .size(px(chrome::CORNER)),
            )
            .child(
                self.resize_zone("rz-top-right", CursorStyle::ResizeUpRightDownLeft)
                    .top(px(0.))
                    .right(px(0.))
                    .size(px(chrome::CORNER)),
            )
            .child(
                self.resize_zone("rz-bottom-left", CursorStyle::ResizeUpRightDownLeft)
                    .bottom(px(0.))
                    .left(px(0.))
                    .size(px(chrome::CORNER)),
            )
            .child(
                self.resize_zone("rz-bottom-right", CursorStyle::ResizeUpLeftDownRight)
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
            .child(self.render_view_footer(palette, cx))
            .children(rename_overlay)
            .children(toast)
            .into_any_element()
    }
}

fn view_nav_button(
    id: &'static str,
    icon: &'static str,
    enabled: bool,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut button = div()
        .id(id)
        .w(px(22.))
        .h(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .text_color(rgb(palette.muted));
    if enabled {
        button = button
            .cursor(CursorStyle::PointingHand)
            .hover(|style| {
                style
                    .bg(edit_mode::tint(palette.panel_border, 0.55))
                    .text_color(rgb(palette.text))
            })
            .on_click(listener);
    } else {
        button = button.opacity(0.35);
    }
    button
        .child(
            svg()
                .path(icons::icon_path(icon))
                .size(px(16.))
                .text_color(rgb(palette.muted)),
        )
        .into_any_element()
}

fn view_window_button(
    id: &'static str,
    icon: &'static str,
    danger: bool,
    palette: Palette,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let hover_bg = if danger {
        gpui::Hsla::from(rgb(0xE5484D))
    } else {
        edit_mode::tint(palette.panel_border, 0.55)
    };
    let hover_fg = if danger {
        gpui::white()
    } else {
        gpui::Hsla::from(rgb(palette.text))
    };
    div()
        .id(id)
        .group(id)
        .w(px(40.))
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
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
        SetForegroundWindow, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };

    struct Ctx {
        pid: u32,
        owner: HWND,
        dialog: HWND,
    }

    unsafe extern "system" fn find_dialog(hwnd: HWND, lparam: LPARAM) -> i32 {
        let ctx = unsafe { &mut *(lparam as *mut Ctx) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != ctx.pid || unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut class = [0u16; 32];
        let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        if len > 0 && String::from_utf16_lossy(&class[..len as usize]) == "#32770" {
            ctx.dialog = hwnd;
            return 1;
        }
        if ctx.owner.is_null() {
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if unsafe { GetWindowRect(hwnd, &mut rect) } != 0
                && rect.right - rect.left > 400
                && rect.bottom - rect.top > 300
            {
                ctx.owner = hwnd;
            }
        }
        1
    }

    // rfd 的对话框没有 owner，系统会把它摆在主屏。这里等它出现后挪到
    // Mira 窗口所在显示器的中央；多屏和混合 DPI 下都不会跑到主屏去。
    std::thread::spawn(|| {
        let mut ctx = Ctx {
            pid: std::process::id(),
            owner: std::ptr::null_mut(),
            dialog: std::ptr::null_mut(),
        };
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(30));
            unsafe { EnumWindows(Some(find_dialog), &mut ctx as *mut Ctx as LPARAM) };
            if !ctx.dialog.is_null() {
                break;
            }
        }
        if ctx.dialog.is_null() {
            return;
        }
        // 没有 owner 的对话框可能开在别的窗口后面，先把它提到前台。
        unsafe { SetForegroundWindow(ctx.dialog) };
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
                if GetWindowRect(ctx.dialog, &mut rect) == 0 {
                    return;
                }
                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                let monitor = MonitorFromWindow(
                    if ctx.owner.is_null() { ctx.dialog } else { ctx.owner },
                    MONITOR_DEFAULTTONEAREST,
                );
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    rcMonitor: RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    },
                    rcWork: RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    },
                    dwFlags: 0,
                };
                if GetMonitorInfoW(monitor, &mut info) == 0 {
                    return;
                }
                let work = info.rcWork;
                let x = work.left + ((work.right - work.left) - width) / 2;
                let y = work.top + ((work.bottom - work.top) - height) / 2;
                SetWindowPos(
                    ctx.dialog,
                    std::ptr::null_mut(),
                    x,
                    y,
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
    let process_start = std::time::Instant::now();
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();

    // 隐藏的性能验收入口：跑完由 bench 脚本杀进程，不影响普通启动。
    if let Some(flag) = args.first().and_then(|arg| arg.to_str()) {
        let kind = match flag {
            "--bench" => Some(BenchKind::FirstFrame),
            "--bench-fps" => Some(BenchKind::Fps),
            _ => None,
        };
        if let Some(kind) = kind {
            if args.len() < 2 {
                eprintln!("usage: mira --bench <image> | mira --bench-fps <image>");
                std::process::exit(2);
            }
            args.remove(0);
            let _ = BENCH.set(Bench {
                kind,
                start: process_start,
            });
        }
    }

    if args.is_empty() {
        // 从开始菜单启动时没有图片参数：弹系统文件选择框，选完直接打开。
        match pick_image() {
            Some(path) => args.push(path.into_os_string()),
            None => return,
        }
    }
    let Some(first) = args.first() else {
        eprintln!(
            "Mira {} — 极简看图器\nusage: mira <image> | mira --install | mira --uninstall | mira --register | mira --unregister | mira --set-default | mira --version | mira --bench <image>",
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

    // 先把解码跑起来，和 GPUI/D3D 初始化并行；窗口不必等解码。
    let (initial_tx, initial_rx) = std::sync::mpsc::channel();
    {
        let decode_path = path.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let decoded = decode::decode(&decode_path);
            bench_store_ms(&BENCH_DECODE_MS, started.elapsed());
            let _ = initial_tx.send(decoded);
        });
    }

    Application::new()
        .with_assets(icons::Assets)
        .run(move |cx: &mut App| {
        bench_mark(&BENCH_APP_MS);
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
        bench_mark(&BENCH_PROBE_MS);

        let window_size = size(px(width), px(height));

        // 恢复上次的位置/大小。只恢复主屏上的记忆：
        // GPUI 0.2.2 在混合 DPI 的多屏上放置窗口不可靠（会把窗口算到屏幕外），
        // 与其回到一个错位置，不如回到主屏居中。
        // 主屏之外的记忆（拔了副屏、或在副屏关的窗口）直接丢弃。
        let primary = cx.primary_display();
        let memory = (BENCH.get().is_none())
            .then(state::Memory::load)
            .flatten()
            .filter(|memory| {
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

        // 开窗时视口就是窗口大小；最大化时实际尺寸由系统决定，先不预缩。
        let initial_viewport = match &memory {
            Some(memory) if !memory.maximized => {
                Some((memory.w.max(1.0) as u32, memory.h.max(1.0) as u32))
            }
            Some(_) => None,
            None => Some((width.max(1.0) as u32, height.max(1.0) as u32)),
        };

        let (initial_texture, initial_decode, initial_error) =
            prepare_initial_texture(Some(initial_rx), initial_viewport);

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
                chrome::round_corners(window);
                if std::env::var_os("MIRA_DEBUG").is_some() {
                    eprintln!("opened bounds={:?} scale={:?}", window.bounds(), window.scale_factor());
                }
                let view = cx.new(move |cx| {
                    Viewer::new(
                        path_for_view.clone(),
                        initial_texture,
                        initial_decode,
                        initial_error,
                        cx,
                    )
                });
                bench_mark(&BENCH_WINDOW_MS);
                view.update(cx, |view, cx| {
                    view.attach_appearance(window, cx);
                    view.attach_bounds_memory(window, cx);
                    view.attach_close_guard(window, cx);
                });
                view
            },
        )
        .expect("open window");

        cx.activate(true);
    });
}

#[cfg(test)]
mod render_tests {
    use super::*;

    #[test]
    fn textures_are_uploaded_as_bgra() {
        let image = RgbaImage::from_pixel(1, 1, image::Rgba([200, 100, 50, 255]));
        let texture = render_image_from_rgba(image);
        assert_eq!(texture.as_bytes(0).unwrap(), &[50, 100, 200, 255]);
    }

    #[test]
    fn texture_alpha_is_premultiplied() {
        let image = RgbaImage::from_pixel(1, 1, image::Rgba([200, 100, 50, 128]));
        let texture = render_image_from_rgba(image);
        assert_eq!(texture.as_bytes(0).unwrap(), &[25, 50, 100, 128]);
    }
}
