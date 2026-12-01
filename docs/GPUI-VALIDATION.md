# GPUI 可行性验证（原 spike 001）

2026-11 对 GPUI 0.2.2 做的一次性验证，结论 **VALIDATED（带条件）**：GPUI 可以支撑 Mira 的「无边框窗口 + 大图 + 缩放平移」核心体验。验证程序已删除，这里保留结论和数据，供架构决策与性能基线对照。

## 验证问题

GPUI 0.2.2 在 Windows 上能否做到：

1. Windows 编译通过、窗口能开；
2. 50MP JPEG 能显示，纹理按视口降采样，而不是把原图塞给 GPU；
3. 滚轮缩放锚定光标、拖拽平移跟手；
4. 冷启动（双击 → 首帧）与 release exe 体积可接受；
5. 无边框窗口的顶栏拖动、边缘缩放、双击最大化、关闭按钮悬停可用。

## 环境

Windows 11 / AMD Radeon 780M 核显 / 3840×2160@60Hz / release（LTO + strip）。

## 实测数据

| 指标 | 48MP（8000×6000） | 12MP（4000×3000） | 当时目标 |
|---|---:|---:|---:|
| JPEG 解码 | 109 ms | 33 ms | — |
| Lanczos3 降采样 → 纹理 | 82 ms（2560×1920） | 28 ms（2560×1920） | 视口 2× |
| first_paint（进程启动 → 首帧） | 416 ms | 265 ms | 20MP < 300 ms |
| 连续缩放帧率 | 60.0 fps（p50 16.6 / p95 17.9 ms） | 59.6 fps | 60 fps |
| 内存（48MP 打开态） | WS 108 MB / Private 190 MB | — | < 120 MB |
| release exe 体积 | 5.5 MB | — | < 10 MB |

> 416 ms 是**同步解码**口径，首帧包含了全部解码时间；正式实现改成「先开窗 + 后台解码 + 占位符」后不再用这个数字作为产品首帧指标。

## 交互验证

- 无系统标题栏/边框，图片满窗，自绘关闭按钮可点击。
- `WM_NCHITTEST` 探针：顶栏 → `HTCAPTION`，客户区 → `HTCLIENT`，左缘 → `HTLEFT`，原生边缘缩放可用。
- `Esc` 真实按键注入后进程正常退出。
- DWM 圆角：`DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND)` 在无边框窗口上生效，半径约 8 逻辑 px。
- 关闭按钮 hover：元素带 `.id()` 时 `hover()` 生效。
- 中文 IME：Windows 后端支持 `WM_IME_STARTCOMPOSITION` / `WM_IME_COMPOSITION`，微软拼音可组合、选词、上屏。
- 多显示器：`cx.displays()` 返回逻辑像素 bounds（4K@200% 报 1920×1080）。
- 外部拖放：Windows 后端实现了 `IDropTarget`，`on_drop` API 存在（当时仅结构验证）。
- 裸窗首帧：16×16 图 `first_paint_ms=206`，是 GPUI 的启动地板。

## 结论

**可用：**

- 无边框自绘窗口、透明标题栏、自绘按钮全部可用。
- 48MP 图只生成视口 2× 纹理，内存 108 MB，远优于把原图（约 200 MB RGBA）传给 GPU。
- 连续缩放稳定 60fps（p95 帧间隔 17.9ms），核显无压力。
- LTO + strip 后单 exe 5.5 MB，零运行时依赖。
- 解码/降采样在 100ms 量级，异步化后窗口可以先出。

**限制：**

- `open_window` 在首帧后才返回，验证程序又是同步解码，所以 `window_open_ms ≈ first_paint_ms`；正式实现必须窗口先出、后台解码。
- 滚轮缩放事件没有做成自动化注入（`SB_LINEUP` 消息 GPUI 不响应），当时靠 `+` / `-` 与 demo 动画验证缩放逻辑。

## 对正式实现的影响

- 锁定 `gpui = "=0.2.2"`，升级单独评估；UI 层保持薄，纯逻辑放 `mira-core`。
- 打开时序：先开窗（占位 + 文件名）→ 后台解码 → 视口纹理 → 首帧替换。
- 纹理策略：`目标长边 = max(视口) × 2`，Lanczos3 降采样，不把原图直接传给 GPU。
- 无边框交互：正式实现没有依赖 GPUI 的 `WindowControlArea(Drag)`（Windows 上不可靠、`start_window_move` 无实现），改用 Win32 `WM_NCLBUTTONDOWN` 走系统原生移动/缩放回路；DWM 圆角与自绘命中区继续使用。
- 性能基线改由 `packaging/bench.ps1` 固化：20MP 首帧 < 300ms、50MP < 1s、60fps、常驻内存 < 120MB、exe < 10MB。

历史验证程序（含测试图生成器和 IME 示例）已从仓库删除；测试图生成能力由 `crates/mira-core/examples/gen_bench_images.rs` 承担。
