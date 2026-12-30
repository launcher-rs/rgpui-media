# 更新日志

本文件记录 `rgpui-media` 仓库（`rgpui-video` / `rgpui-audio` / `ruplayer`）的版本变更。
格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循
[语义化版本](https://semver.org/lang/zh-CN/)。

## [未发布]

### 新增

- `rgpui-audio`：`PlaybackParams::pitch`（`0.25..=4.0`，越界钳制）与运行时
  `CpalRuzoraBackend::set_voice_pitch` / `set_voice_looping`
- `rgpui-audio`：输出设备枚举与运行时切换（`output_devices` / `set_output_device_id` /
  `set_default_output_device`，未显式选设备时跟随系统默认）
- 新增 `rgpui-recorder`：音频录制一行封装（`record_audio` / `record_system_audio` /
  `record_microphone`），内置设备枚举、系统输出回环 / 麦克风采集、重采样混音与动态设备
  切换（插拔 / 默认输出变更后自动换源，时间线补静音不中断）；输出格式按扩展名推断
  `.wav` / `.aac` / `.m4a` / `.mp3`（流式编码复用 `ruzora-transcode`）
- `rgpui-recorder`：录屏与音画同录（`ScreenRecording` / `ScreenRecordConfig` / `RgbaFrame`），
  RGBA 帧 → H.264 → MP4；可选同时录音频（AAC），音视频共用统一 `RecordingClock`
- `rgpui-recorder`：截图落盘 `save_screenshot(&RgbaFrame, path)`（PNG，复用 `ruzora-video` 的图片桥接）
- `rgpui-recorder`：`edit` 图片编辑模块——`crop` / `resize` / `rotate` / `flip_horizontal` /
  `flip_vertical`（输入输出均为 `RgbaFrame`，底层复用 `ruzora-video` 滤镜）

### 修复

- Linux `RuzoraPlayer` 补齐字幕/音轨查询与切换 API（`subtitle_tracks`、`subtitles_enabled`、
  `audio_tracks`、`current_audio_track_index` 等），Linux 下整个 workspace 可完整编译
- 音频 `Feeder` 不再持环形缓冲锁解码/重采样，避免阻塞 cpal 实时回调
- 切换输出设备时先停旧流、清环形缓冲、对齐参数后再启动新流，避免新旧流同时消费同一缓冲
- 纹理上传 `Map` 失败时立即归还帧池租约
- 移除未使用的 workspace 依赖 `rgpui-audio`
- 排查 debug 首帧偏慢：dev profile 给三方依赖开 `opt-level = 2`（720p 首帧解码实测约
  1.8s → 0.2s），并把 Linux CPU 转色 `yuv420_to_rgba` 改为 2x2 块处理、拒绝奇数尺寸

### 构建

- 依赖切到 crates.io：`rgpui` 1.9.0、`ruzora` 0.3.0，CI 不再 checkout 私有 ruzora 仓库
- Android CI job 使用 runner 自带 NDK clang 作为 cc 交叉编译器
- Linux CI 补齐 `cargo clippy --workspace --all-targets` 与 `cargo test --workspace`
- CI 补充 `wsola-stretch` feature 的 clippy/test 门禁（Windows 与 Linux job）
- `tests/audio_decode_real.rs` 改用仓库内 AAC 测试素材（`tests/fixtures/audio_aac.m4a`），
  从 ignored 变为默认执行
- 缺素材时跳过 `engine_outputs_samples_on_default_device` 测试

### 文档

- `docs/audio-design.md` 补充 WSOLA 倍速后端 CPU 吞吐基准（基本后端 441–574x 实时，
  WSOLA 4.8–18.4x）与「默认保持基本后端」的策略结论
- README 补徽章、安装说明、门禁与发布检查；移除「起点代码复制自 rgpui-video」说明
- 更新 AGENTS.md / 消费方集成指南 / Linux 真机指南 / 平台规范中的依赖与状态描述
- 新增本 CHANGELOG.md，清理 TODO.md 中已完成的条目

## [0.1.2] - 2026-12-30

### 修复

- 适配 `ruzora-audio` 0.3.0 `VoiceParams` 新增的 `tempo` 字段

### 构建

- CI 补充 Linux `cpal-backend` 编译检查

## [0.1.1] - 2026-12-30

### 文档

- 为 `rgpui-video` / `rgpui-audio` 补齐 crates.io README

## [0.1.0] - 2026-12-30

初始发布。

### 新增

- `rgpui-video`：`Player` trait、`video()` 元素、默认控制条、`RuzoraPlayer`
  （Windows D3D11 / Linux·Android wgpu 上传）、HLS、字幕/多音轨、播放列表/元数据、音频主时钟与音画同步
- `rgpui-video`：`AudioFilePlayer` 音频试听播放器、WSOLA 不变调倍速（`wsola-stretch`）、
  可选 FFmpeg / GStreamer 解码后端（`ffmpeg` / `gstreamer` feature）
- `rgpui-audio`：混音总线、SFX 并发池、BGM 状态机、2D 声像；`cpal-backend` 真实输出、
  `ruzora-resources` 资源库
- Android 音频输出（cpal/AAudio）
- `ruplayer` 桌面参考播放器：播放列表、元数据/封面/章节、字幕/多轨、文件对话框与快捷键
- 依赖走 crates.io：`rgpui` 1.9.0、`ruzora` 0.3.0
