//! Spike 001: GPUI 壳的最小可用原型
//! 验收：无边框窗口 / 50MP 图 / 滚轮缩放锚定光标 / 拖拽平移 / Esc 关闭 / 启动计时
//! 运行：cargo run --release -- <图片路径>
//! 生成测试图：cargo run --release --bin gen -- testdata/p50.jpg 8000 6000

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use fast_image_resize as fr;
use gpui::{
    canvas, div, point, prelude::*, px, rgb, size, App, Application, Bounds, ClickEvent, Context,
    Corners, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, Render, RenderImage, ScrollDelta, ScrollWheelEvent, Timer, TitlebarOptions,
    Window, WindowBounds, WindowControlArea, WindowOptions,
};

const BG: u32 = 0x141414;

static T0: OnceLock<Instant> = OnceLock::new();
static FIRST_PAINT_LOGGED: AtomicBool = AtomicBool::new(false);
static PAINT_TIMES: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
static DEMO_ON: AtomicBool = AtomicBool::new(false);
static DEMO_FRAME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn ms_since_start() -> u128 {
    T0.get().map(|t| t.elapsed().as_millis()).unwrap_or(0)
}

fn to_point_f32(p: Point<Pixels>) -> Point<f32> {
    Point {
        x: f32::from(p.x),
        y: f32::from(p.y),
    }
}

struct Viewer {
    /// 解码后的原始像素；首次渲染拿到窗口尺寸后降采样，随后丢弃
    full: Option<image::RgbaImage>,
    texture: Option<Arc<RenderImage>>,
    img_w: f32,
    img_h: f32,
    /// 逻辑像素 / 图像像素
    zoom: f32,
    offset: Point<f32>,
    fit: bool,
    viewport: (f32, f32),
    drag_last: Option<Point<f32>>,
    focus: FocusHandle,
    focused_once: bool,
    error: Option<String>,
    decode_ms: u128,
    resize_ms: u128,
    demo: bool,
}

impl Viewer {
    fn new(path: PathBuf, demo: bool, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            full: None,
            texture: None,
            img_w: 0.0,
            img_h: 0.0,
            zoom: 1.0,
            offset: Point { x: 0.0, y: 0.0 },
            fit: true,
            viewport: (1280.0, 800.0),
            drag_last: None,
            focus: cx.focus_handle(),
            focused_once: false,
            error: None,
            decode_ms: 0,
            resize_ms: 0,
            demo,
        };

        let t = Instant::now();
        let decoded = image::ImageReader::open(&path)
            .and_then(|r| r.with_guessed_format())
            .map_err(|e| e.to_string())
            .and_then(|r| r.decode().map_err(|e| e.to_string()));
        match decoded {
            Ok(dyn_img) => {
                let rgba = dyn_img.to_rgba8();
                view.img_w = rgba.width() as f32;
                view.img_h = rgba.height() as f32;
                view.full = Some(rgba);
                view.decode_ms = t.elapsed().as_millis();
                println!(
                    "decode_ms={} img={}x{} ({:.1} MP)",
                    view.decode_ms,
                    view.img_w,
                    view.img_h,
                    view.img_w * view.img_h / 1e6
                );
            }
            Err(e) => {
                view.error = Some(format!("无法打开: {e}"));
                eprintln!("decode failed: {e}");
            }
        }

        if demo {
            // 看门狗：连续重绘由 paint 里的 request_animation_frame 驱动，这里只负责收尾
            cx.spawn(async move |_this, _cx| {
                Timer::after(Duration::from_secs(5)).await;
                let times: Vec<Instant> = PAINT_TIMES.lock().unwrap().clone();
                if times.len() > 10 {
                    let times = &times[10..];
                    let total = times
                        .last()
                        .unwrap()
                        .duration_since(*times.first().unwrap())
                        .as_secs_f64();
                    let fps = (times.len() - 1) as f64 / total;
                    let mut gaps: Vec<f64> = times
                        .windows(2)
                        .map(|w| w[1].duration_since(w[0]).as_secs_f64() * 1000.0)
                        .collect();
                    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    println!(
                        "demo_fps={fps:.1} p50_gap_ms={:.2} p95_gap_ms={:.2} paints={}",
                        gaps[gaps.len() / 2],
                        gaps[gaps.len() * 95 / 100],
                        times.len()
                    );
                } else {
                    println!("demo: not enough paints ({})", times.len());
                }
                std::process::exit(0);
            })
            .detach();
        }

        view
    }

    fn build_texture(&mut self) {
        let Some(full) = self.full.take() else { return };
        let t = Instant::now();

        let max_side = self.img_w.max(self.img_h);
        // 纹理上限：视口长边 2 倍，留出放大余量
        let target = (self.viewport.0.max(self.viewport.1) * 2.0)
            .min(max_side)
            .max(64.0);
        let s = target / max_side;
        let nw = ((self.img_w * s).round() as u32).max(1);
        let nh = ((self.img_h * s).round() as u32).max(1);

        let rgba = if s < 0.999 {
            let src = fr::images::Image::from_vec_u8(
                full.width(),
                full.height(),
                full.into_raw(),
                fr::PixelType::U8x4,
            )
            .expect("src image");
            let mut dst = fr::images::Image::new(nw, nh, fr::PixelType::U8x4);
            let mut resizer = fr::Resizer::new();
            resizer.resize(&src, &mut dst, None).expect("resize");
            image::RgbaImage::from_raw(nw, nh, dst.into_vec()).expect("dst image")
        } else {
            full
        };

        self.resize_ms = t.elapsed().as_millis();
        println!(
            "resize_ms={} tex={}x{}",
            self.resize_ms,
            rgba.width(),
            rgba.height()
        );
        self.texture = Some(Arc::new(RenderImage::new(vec![image::Frame::new(
            rgba,
        )])));
    }

    fn clamp_offsets(&mut self, vp: (f32, f32)) {
        let dw = self.img_w * self.zoom;
        let dh = self.img_h * self.zoom;
        if dw <= vp.0 {
            self.offset.x = (vp.0 - dw) / 2.0;
        } else {
            self.offset.x = self.offset.x.clamp(vp.0 - dw, 0.0);
        }
        if dh <= vp.1 {
            self.offset.y = (vp.1 - dh) / 2.0;
        } else {
            self.offset.y = self.offset.y.clamp(vp.1 - dh, 0.0);
        }
    }

    fn set_zoom_at(&mut self, cursor: Point<Pixels>, new_zoom: f32) {
        let new_zoom = new_zoom.clamp(0.02, 64.0);
        if (new_zoom - self.zoom).abs() < f32::EPSILON {
            return;
        }
        let cx = f32::from(cursor.x);
        let cy = f32::from(cursor.y);
        let ix = (cx - self.offset.x) / self.zoom;
        let iy = (cy - self.offset.y) / self.zoom;
        self.zoom = new_zoom;
        self.fit = false;
        self.offset = Point {
            x: cx - ix * new_zoom,
            y: cy - iy * new_zoom,
        };
        self.clamp_offsets(self.viewport);
    }

    fn on_wheel(&mut self, ev: &ScrollWheelEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.img_w <= 0.0 {
            return;
        }
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 40.0,
        };
        if dy.abs() < f32::EPSILON {
            return;
        }
        let factor = 1.2f32.powf(dy / 3.0);
        let new_zoom = self.zoom * factor;
        self.set_zoom_at(ev.position, new_zoom);
        cx.notify();
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, _w: &mut Window, _cx: &mut Context<Self>) {
        self.drag_last = Some(to_point_f32(ev.position));
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(last) = self.drag_last else { return };
        let now = to_point_f32(ev.position);
        self.offset.x += now.x - last.x;
        self.offset.y += now.y - last.y;
        self.drag_last = Some(now);
        self.fit = false;
        self.clamp_offsets(self.viewport);
        cx.notify();
    }

    fn on_mouse_up(&mut self, _ev: &MouseUpEvent, _w: &mut Window, _cx: &mut Context<Self>) {
        self.drag_last = None;
    }

    fn on_click(&mut self, ev: &ClickEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if ev.click_count() == 2 && self.img_w > 0.0 {
            if self.fit {
                self.set_zoom_at(ev.position(), 1.0);
            } else {
                self.fit = true;
            }
            cx.notify();
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let center = Point {
            x: px(self.viewport.0 / 2.0),
            y: px(self.viewport.1 / 2.0),
        };
        match ev.keystroke.key.as_str() {
            "escape" => {
                window.remove_window();
                cx.quit();
            }
            "=" | "+" => {
                self.set_zoom_at(center, self.zoom * 1.25);
                cx.notify();
            }
            "-" | "_" => {
                self.set_zoom_at(center, self.zoom / 1.25);
                cx.notify();
            }
            _ => {}
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wb = window.bounds().size;
        self.viewport = (f32::from(wb.width), f32::from(wb.height));

        if !self.focused_once {
            window.focus(&self.focus);
            self.focused_once = true;
            println!(
                "first_render_ms={} viewport={}x{}",
                ms_since_start(),
                self.viewport.0,
                self.viewport.1
            );
        }

        if self.texture.is_none() && self.full.is_some() {
            self.build_texture();
        }

        if self.fit {
            if self.img_w > 0.0 {
                self.zoom = (self.viewport.0 / self.img_w)
                    .min(self.viewport.1 / self.img_h)
                    .min(1.0);
                self.offset = Point {
                    x: (self.viewport.0 - self.img_w * self.zoom) / 2.0,
                    y: (self.viewport.1 - self.img_h * self.zoom) / 2.0,
                };
            }
        } else {
            self.clamp_offsets(self.viewport);
        }

        if DEMO_ON.load(Ordering::Relaxed) && self.img_w > 0.0 {
            self.fit = false;
            let base = (self.viewport.0 / self.img_w)
                .min(self.viewport.1 / self.img_h)
                .min(1.0);
            let f = DEMO_FRAME.load(Ordering::Relaxed) as f32;
            self.zoom = base * (0.7 + 0.6 * (f * 0.06).sin().abs());
            self.offset = Point {
                x: (self.viewport.0 - self.img_w * self.zoom) / 2.0,
                y: (self.viewport.1 - self.img_h * self.zoom) / 2.0,
            };
        }

        let rect = Bounds {
            origin: point(px(self.offset.x), px(self.offset.y)),
            size: size(px(self.img_w * self.zoom), px(self.img_h * self.zoom)),
        };
        let paint: Option<(Arc<RenderImage>, Bounds<Pixels>)> =
            self.texture.clone().map(|t| (t, rect));

        div()
            .id("root")
            .relative()
            .size_full()
            .bg(rgb(BG))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_click(cx.listener(Self::on_click))
            .on_drop(|paths: &gpui::ExternalPaths, _window, _cx| {
                println!("drop: {:?}", paths.paths());
            })
            .child(
                canvas(
                    move |_b, _w, _c| paint,
                    move |_b, state: Option<(Arc<RenderImage>, Bounds<Pixels>)>, window, _c| {
                        if let Some((img, rect)) = state {
                            let _ = window.paint_image(rect, Corners::default(), img, 0, false);
                            if !FIRST_PAINT_LOGGED.swap(true, Ordering::SeqCst) {
                                println!("first_paint_ms={}", ms_since_start());
                            }
                            let mut times = PAINT_TIMES.lock().unwrap();
                            times.push(Instant::now());
                            if times.len() > 3000 {
                                times.drain(0..1500);
                            }
                            drop(times);
                            if DEMO_ON.load(Ordering::Relaxed) {
                                DEMO_FRAME.fetch_add(1, Ordering::Relaxed);
                                window.request_animation_frame();
                            }
                        }
                    },
                )
                .size_full(),
            )
            .when_some(self.error.clone(), |this, err| {
                this.child(
                    div()
                        .absolute()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(gpui::white())
                        .child(err),
                )
            })
            // 顶部拖动条：交给系统 HTCAPTION；双击 = 最大化（系统原生行为）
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
                    .hover(|s| s.opacity(1.0).bg(gpui::black().opacity(0.75)))
                    .child("×")
                    .on_click(|_, window, cx| {
                        window.remove_window();
                        cx.quit();
                    }),
            )
    }
}

fn main() {
    T0.set(Instant::now()).ok();

    let mut args = std::env::args().skip(1);
    let Some(path) = args.next().map(PathBuf::from) else {
        eprintln!("usage: mira-spike <image path> [--demo]");
        std::process::exit(2);
    };
    let demo = args.any(|a| a == "--demo");
    DEMO_ON.store(demo, Ordering::Relaxed);

    Application::new().run(move |cx: &mut App| {
        for d in cx.displays() {
            println!("display {:?} bounds={:?}", d.id(), d.bounds());
        }
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Mira spike".into());
        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let path_for_view = path.clone();

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(name.into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                window_min_size: Some(size(px(320.), px(240.))),
                ..Default::default()
            },
            move |_window, cx| cx.new(|cx| Viewer::new(path_for_view, demo, cx)),
        )
        .expect("open window");

        println!("window_open_ms={}", ms_since_start());
        cx.activate(true);
    });
}
