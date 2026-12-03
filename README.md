# Mira

<img src="assets/mira.png" width="96" alt="Mira">

双击即开的极简看图器：无边框、无广告、无冗余功能，只把「看」做到极致。

- 技术：纯 Rust + [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) 0.2.2（Apache-2.0），Windows 走 D3D11
- 结构：`mira-core`（纯逻辑，无 GUI 依赖）+ `mira-app`（GPUI 壳，产物 `mira.exe`）

## 构建

```bash
cargo build --release -p mira-app
# 产物：target/release/mira.exe
```

## 运行

在仓库根目录一条命令编译并打开图片：

```powershell
# cargo run --release -p mira-app -- "C:\Users\she\Pictures\3.png" 
cargo run --release -p mira-app -- "C:\图片\示例.png"
```

已经编译时，可以直接启动：

```powershell
.\target\release\mira.exe "C:\图片\示例.png"
.\target\release\mira.exe            # 无参数时弹出图片选择框
.\target\release\mira.exe --version
```

代码改动通过进程重启加载。先正常关闭旧窗口，再重新执行同一条 `cargo run` 命令。关闭时，Mira 会提示处理未保存的编辑。

从开始菜单点 Mira 就是无参数启动，会弹文件选择框；双击图片文件则直接进看图窗口。

操作：滚轮缩放（光标为锚点）、拖拽平移、双击切换 适应窗口 ↔ 1:1、`+`/`-` 缩放、`0` 适应窗口、`1` 原始大小、`↑`/`↓`（或 `←`/`→`）同目录翻页、`Delete` 删除到回收站、`F2` 重命名、`Ctrl+E` 在资源管理器里定位当前图片、`E` 进入编辑模式、Esc 关闭；鼠标移到顶部会浮出 24px 细标题条，左侧显示文件名、右上角是 `×`，拖标题条移动窗口、双击标题条最大化/还原；鼠标靠近窗口边缘会浮出细描边，拖边缘或右下角斜线调整大小。编辑模式支持裁剪、90° 旋转、水平/垂直翻转、改尺寸，以及保存/另存为、撤销/重做；`Esc` 退出编辑。

右侧竖排细线是目录索引：鼠标移入窗口才出现，一条线 = 一张图，当前那张是蓝色，点任意一条可直接跳过去。

默认浅色（WPS 看图基线），`MIRA_THEME=dark` 或 `MIRA_THEME=system` 可覆盖；系统深色不再自动跟随。

窗口的位置、大小、最大化状态会被记住（`%LOCALAPPDATA%\Mira\window.txt`），下次打开回到原处；记忆只覆盖主屏（GPUI 0.2.2 在混合 DPI 的多屏上放置窗口不可靠），副屏上关掉的窗口下次会回到主屏居中。

## 安装 / 卸载

不需要管理员权限，全部写在当前用户下：

```bash
mira.exe --install      # 复制到 %LOCALAPPDATA%\Mira，加开始菜单快捷方式、右键菜单、文件关联、卸载项
mira.exe --uninstall    # 全部撤销（「设置 → 应用」里也能卸载）
```

安装后资源管理器里对图片右键会多出「用 Mira 打开」和「用 Mira 设为默认打开方式」；后者会打开 Windows 的默认应用设置页并定位到 Mira（Windows 不允许程序静默抢默认，只能引导）。

安装/卸载本身是 GUI 程序，成功/失败用消息框提示；脚本里加 `--quiet`（或 `MIRA_SILENT=1`）改成只打印。

## 分发包

```powershell
./packaging/package.ps1   # 需要先 cargo build -p mira-app --release
```

产物 `dist/Mira-<version>-win64.zip`（`Mira.exe` + `install.cmd` + `uninstall.cmd` + `README.txt`）和同名 `.sha256`。对方解压后双击 `install.cmd` 即可，不需要管理员权限。

推 `v*` tag 时 `.github/workflows/release.yml` 会在 windows-latest 上跑测试、构建、打包，并把 zip 挂到 GitHub Release；也可以在 Actions 页面手动触发，只取 artifact 不发布。

## 文件关联（单独注册）

```bash
mira.exe --register     # 写 HKCU，把 Mira 注册为图片的打开方式 + 右键菜单
mira.exe --unregister   # 撤销
mira.exe --set-default  # 打开「默认应用」设置页并定位到 Mira
```

不需要管理员权限，只动 `HKCU\Software\Classes` 和 `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall`。

## 测试

```bash
cargo test -p mira-core
```

## 性能验收

```powershell
./packaging/bench.ps1            # 构建 release，跑全部性能线
./packaging/bench.ps1 -SkipBuild # 用现有 target/release/mira.exe
```

脚本会生成 20MP / 50MP 合成测试图（`target/bench/`，不入库），每张图单独放一个目录以免触发前后张预加载；先预热一次丢弃，每次运行间隔 0.8s，首帧和内存各跑 3 次取中位数，再跑 3 秒连续重绘测 fps。验收线：20MP 首帧 < 300ms、50MP < 1s、窗口上屏即有图、缩放/平移 ≥ 59fps（帧时间 p95 < 20ms）、常驻内存 < 120MB、exe < 10MB。任一不达标脚本以退出码 1 结束。

`--bench` / `--bench-fps` 是 exe 的隐藏模式，正常使用不受影响；输出形如 `MIRA_BENCH first_frame_ms=... window_ms=... decode_ms=...`。

## 变更记录

见 [CHANGELOG.md](CHANGELOG.md)。

## 文档

- `docs/REQUIREMENTS.md` — 需求 v1.0（已定稿；2026-11-30 追加编辑方向）
- `docs/WPS-PARITY.md` — **WPS 图片菜单 / 面板功能与样式规范（UI 唯一依据，含实拍截图）**
- `docs/EDITING.md` — 图片编辑实现计划与 E0–E6 分期（UI 以 WPS-PARITY 为准）
- `docs/ARCHITECTURE.md` — 架构与线程模型
- `docs/GPUI-VALIDATION.md` — GPUI 0.2.2 可行性验证结论（原 spike 001，已归档）
