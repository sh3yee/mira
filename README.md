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

```bash
target/release/mira.exe <图片路径>
```

操作：滚轮缩放（光标为锚点）、拖拽平移、双击切换 适应窗口 ↔ 1:1、`+`/`-` 缩放、`0` 适应窗口、`1` 原始大小、`↑`/`↓`（或 `←`/`→`）同目录翻页、`Delete` 删除到回收站、`F2` 重命名、Esc 关闭；拖顶栏移动窗口、双击顶栏最大化、边缘拖拽缩放。

右侧竖排细线是目录索引：鼠标移入窗口才出现，一条线 = 一张图，当前那张是蓝色，点任意一条可直接跳过去。

## 文件关联

```bash
target/release/mira.exe --register     # 写 HKCU，把 Mira 注册为图片的打开方式
target/release/mira.exe --unregister   # 撤销
```

不需要管理员权限，只动 `HKCU\Software\Classes`。安装包（含右键菜单、卸载项）尚未做。

## 测试

```bash
cargo test -p mira-core
```

## 文档

- `docs/REQUIREMENTS.md` — 需求 v1.0（已定稿）
- `docs/ARCHITECTURE.md` — 架构与线程模型
- `spikes/001-gpui-shell/` — GPUI 可行性验证（已通过，含实测数据）
