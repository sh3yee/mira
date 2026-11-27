# Mira 架构

## Workspace 布局

```
mira/
├── Cargo.toml            # [workspace]
├── docs/
├── spikes/               # 一次性验证，代码不进正式 crate
└── crates/
    ├── mira-core/        # 纯逻辑库，不依赖任何 GUI crate
    └── mira-app/         # GPUI 壳，产物 mira.exe
```

依赖方向：`mira-app → mira-core`，单向。验收规则：`grep -r "gpui" crates/mira-core` 必须为空。

## mira-core 模块

| 模块 | 职责 |
|---|---|
| `scan.rs` | 目录枚举、扩展名过滤、自然排序、前后张查找 |
| `decode.rs` | magic bytes 格式探测 → `image` crate 解码（50MP 约数百 ms，必须跑后台线程） |
| `resize.rs` | `fast_image_resize` 视口降采样（Lanczos3）；规则：源像素 > 2× 视口才降采样 |
| `view.rs` | 缩放/平移纯数学：fit、1:1、光标锚点缩放、边界钳制 |
| `fileops.rs` | 删除到回收站（`trash` crate）、重命名 |
| `error.rs` | 统一错误类型 |

## 线程模型

- **UI 线程（GPUI）**：只做事件处理、纹理上传、绘制。禁止阻塞 IO / 解码。
- **解码线程池**（N=2）：当前图优先；前后各 1 张预解码进纹理缓存；完成 → 通知 UI 换纹理。
- **打开时序**：先读文件头拿尺寸（`probe`，<1ms）→ 开窗占位（GPUI 首帧实测 ~206ms 地板）→ 解码与窗口初始化并行 → 首帧直接带图。白屏视为 bug。
- **mira-app 模块**：`main.rs`（窗口/事件/索引条/窗口几何记忆接线）、`theme.rs`（亮/暗两套 Palette，随 `WindowAppearance` 切换）、`text_input.rs`（单行输入，支持中文 IME 组合态，用于 F2 重命名）、`assoc.rs`（HKCU 文件关联 + `SystemFileAssociations` 右键菜单 + `--set-default` 引导）、`install.rs`（免管理员安装/卸载：复制自身、mslnk 快捷方式、HKCU Uninstall 项、MessageBox 反馈）、`state.rs`（窗口几何的文本持久化）。
- **安装布局**：程序 `%LOCALAPPDATA%\Mira\mira.exe`；快捷方式 `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Mira.lnk`；卸载项 `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Mira`；右键菜单 `HKCU\Software\Classes\SystemFileAssociations\.{ext}\shell\Mira`（7 个扩展）与 `...\image\shell\Mira`。
- **主题**：`theme::Palette::for_window(window.appearance())` 每帧取色；`Context::observe_window_appearance` 注册重绘，Windows 侧由 `WM_SETTINGCHANGE` / `ImmersiveColorSet` 驱动。`MIRA_THEME=light|dark` 仅作调试覆盖。
- **release 子系统**：`#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`，双击图片不闪控制台；安装/卸载/注册的命令行反馈走 `MessageBoxW`，脚本用 `--quiet` / `MIRA_SILENT=1`。

## 渲染策略

- 每张图只保留一份「视口适配纹理」+ 原始尺寸元数据；
- 纹理缓存 5 张（当前 + 已预加载的前后张），按离当前图的距离淘汰；
- 平移/缩放只改目标矩形的几何，不重新解码、不重传纹理；
- 放大超过纹理密度 1.25× 且停手 150ms 后，按新视口重解码 + 重采样（先糊后清，稳态内存不随放大膨胀）。
- 右侧索引条：鼠标进入窗口才淡入（离开即消失，隐藏时不占点击区域）；一条线 = 一张图，右对齐、当前项蓝色加长，点击跳转。最多 40 条线并按窗口高度收窄，超出则以当前图为中心开窗。

## 窗口 / 进程模型

- 一个窗口 = 一个进程，启动参数带文件路径；
- 文件关联直接调用 `mira.exe "%1"`，无 IPC、无单实例检测；
- 关窗即退出进程。

## 已知风险

| 风险 | 应对 |
|---|---|
| GPUI pre-1.0 breaking change | 锁 0.2.x；升级单独 PR；mira-core 不受影响 |
| 无边框自绘（拖动/边缘缩放/最大化/圆角） | 已验证：HTCAPTION/HTLEFT 命中、DWM 圆角（`DWMWA_WINDOW_CORNER_PREFERENCE`）均可用 |
| 50MP 解码耗时 | 后台解码 + 窗口先出；必要时换 zune-jpeg |
| 无代码签名被 SmartScreen 拦截 | 文档说明；后续再考虑签名 |
