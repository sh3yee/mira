# 001: GPUI 壳（无边框 + 大图 + 缩放平移）

**问题**：GPUI 0.2.2 在 Windows 上能否支撑 Mira 的核心体验——无边框窗口、50MP 图秒开、滚轮缩放锚定光标、拖拽平移？

**验收关**（任一条不过就换 iced）：
1. Windows 编译通过、窗口能开
2. 50MP JPEG 能显示，且纹理按视口降采样（不把 200MB 原图塞给 GPU）
3. 滚轮缩放 / 拖拽平移跟手
4. 冷启动计时（双击 → 首帧）与 release exe 体积
5. 无边框：顶栏拖动、边缘缩放、双击最大化、关闭按钮悬停浮现

## 运行

```bash
# 生成测试图（8000x6000 ≈ 48MP，质量 92）
cargo run --release --bin gen -- testdata/p50.jpg 8000 6000
cargo run --release --bin gen -- testdata/p12.jpg 4000 3000

# 打开
cargo run --release -- testdata/p50.jpg
```

操作：滚轮缩放（光标为锚点）、左键拖拽平移、双击切换 适应窗口 ↔ 1:1、Esc 关闭、拖顶栏移动窗口。

## 内建计时（stdout）

| 键 | 含义 |
|---|---|
| `decode_ms` | JPEG 解码耗时 |
| `resize_ms` | Lanczos3 降采样耗时 |
| `window_open_ms` | 进程启动 → 窗口创建 |
| `first_render_ms` | 进程启动 → 首个元素树渲染 |
| `first_paint_ms` | 进程启动 → 首帧上屏（最接近「双击到出图」） |

## 实测结果

环境：Windows 11 / AMD Radeon 780M 核显 / 3840x2160@60Hz / release（LTO + strip）

| 指标 | 48MP (8000×6000) | 12MP (4000×3000) | 目标 |
|---|---|---|---|
| decode | 109 ms | 33 ms | — |
| 降采样 → 纹理 (Lanczos3) | 82 ms (2560×1920) | 28 ms (2560×1920) | 视口 2× |
| first_paint（进程启动→首帧） | 416 ms | 265 ms | 20MP < 300 ms |
| 连续缩放帧率 | 60.0 fps (p50 16.6 / p95 17.9 ms) | 59.6 fps | 60 fps |
| 内存（48MP 打开态） | WS 108 MB / Private 190 MB | — | < 120 MB |
| exe 体积 | **5.5 MB** | — | < 10 MB |

**无边框验证**
- 窗口截图：无系统标题栏/边框，图片满窗，自绘 × 可点击。
- `WM_NCHITTEST` 探针：顶栏 (x+400, y+16) → **2 = HTCAPTION**；客户区 → 1 = HTCLIENT；左缘 → 10 = HTLEFT（原生边缘缩放可用）。
- Esc：真实按键注入 → 进程正常退出。
- 拖窗/双击最大化：命中测试已是 HTCAPTION，系统会按原生拖拽/最大化处理；合成鼠标事件无法进入系统移动循环，手感需人工确认。

**补充微验证（2026-11-27）**
- **DWM 圆角**：`DwmSetWindowAttribute(hwnd, 33, DWMWCP_ROUND=2)` 在无边框窗口上生效。合成截图按 16 级灰度画角，能看到半径约 8 逻辑 px（200% DPI 下 16 物理 px）的圆弧。
- **关闭按钮 hover**：元素带 `.id()` 时 `.hover(|s| s.opacity(1.0).bg(black().opacity(0.75)))` 生效；悬停时圆底变深、× 变纯白（按钮区像素均值 148.8 → 133.1）。
- **中文 IME**：Windows 后端实现了 `WM_IME_STARTCOMPOSITION` / `WM_IME_COMPOSITION`（`GCS_COMPSTR` 组合态 + `GCS_RESULTSTR` 上屏）。拷 `gpui/examples/input.rs` 改成的输入框，微软拼音实测可正常组合、选词上屏。
- **多显示器**：`cx.displays()` 可用，返回逻辑像素 bounds（4K@200% 报 1920×1080）。
- **外部拖放**：Windows 后端实现了 `IDropTarget`，`on_drop` API 存在（结构验证，真实拖拽待人工）。
- **裸窗首帧**：16×16 图实测 `first_paint_ms=206` —— 这是 GPUI 的启动地板，解码必须与窗口初始化并行才能压进 300ms。

## Verdict: VALIDATED（带条件）

### What worked
- 无边框自绘窗口、透明标题栏、自绘关闭按钮，全部可用。
- 48MP 图 → 视口 2× 纹理，内存 108 MB，远优于把原图塞给 GPU（~200MB RGBA）。
- 连续缩放重绘稳定 60fps（p95 帧间隔 17.9ms），核显无压力。
- LTO + strip 后单 exe 5.5 MB，零运行时依赖。
- 解码/降采样耗时落在 100ms 量级，异步化后窗口可先出。

### What didn't
- `window_open_ms ≈ first_paint_ms`：`open_window` 在首帧后才返回，且 spike 是**同步解码**，首帧包含了全部解码时间。生产架构必须「窗口先出 + 后台解码 + 占位符」。
- 滚轮缩放事件未做自动化注入（SB_LINEUP 消息 GPUI 不响应），需人工试；缩放逻辑本身经 `+`/`-` 与 demo 动画验证。

### Surprises
- GPUI 0.2.2 在 Windows 上 `titlebar` 为 `None` 时默认就是无边框（`hide_title_bar` 默认 true）；`window_decorations` 只对 Wayland 生效。
- 拖动条必须带 `.id()`，否则不生成 hitbox，`window_control_area(Drag)` 静默失效。
- `Pixels` 字段对 crate 外私有，要用 `f32::from(px)`；`hover()` 接的是 `StyleRefinement` 而不是 `Self`；没有 `cursor_pointer()`。
- 内置 `image` 0.25.10 与 gpui 同版本，`RenderImage::new(vec![image::Frame::new(rgba)])` 可直接贴图。

### Recommendation for the real build
- 锁定 `gpui = "=0.2.2"`，升级单独 PR；UI 层保持薄，核心逻辑全部进 `mira-core`。
- 打开时序：先开窗（占位 + 文件名）→ 后台解码 → 视口纹理 → 首帧替换，目标窗口可见 < 200ms。
- 纹理策略照搬 spike：`目标长边 = max(视口) × 2`，Lanczos3，绝不把原图传给 GPU。
- 无边框交互照搬：顶栏 `id` + `window_control_area(Drag)`，原生 HTCAPTION/HTLEFT 负责拖拽与缩放。
- 下一步：拆 `mira-core`（scan/decode/resize/view/fileops）+ `mira-app`，把 spike 里的缩放数学原样搬进 core 并补 bench。
