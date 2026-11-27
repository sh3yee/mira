# Changelog

## [0.2.1] - 2026-11-27

### Added

- 无参数启动时弹出系统图片选择框，只列图片，选中即打开。
- 隐藏性能模式 `--bench` / `--bench-fps`：拆解首帧、窗口创建、解码、纹理耗时与内存。
- `packaging/bench.ps1`：自动生成 20MP / 50MP 测试图，跑首帧、内存、帧率、p95、exe 体积验收。
- 20MP / 50MP 合成测试图生成器（`mira-core` example），测试图不入库。

### Changed

- 启动图在 GPUI 初始化前并行解码；窗口创建前按视口预缩纹理，窗口上屏即有图。
- 20MP 首帧中位数约 260ms，50MP 约 385ms；连续缩放 60fps，p95 帧时间 < 18ms。

### Fixed

- 验收脚本中位数取值错误（3 个样本时取到最大值）。

## 更早版本

0.2.0 及之前的功能见 git history 与 `docs/REQUIREMENTS.md`。
