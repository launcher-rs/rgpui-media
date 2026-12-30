# rgpui-video

rgpui 的**媒体播放层**：`Player` trait、`video()` 元素、HTML5 形状控制条、音视频同步、
音频试听播放器，以及可替换的解码后端。

解码走独立仓库的 `ruzora`（纯 Rust，WASM 友好）；控制条无头可替换，应用可用默认条或自建 UI。

## 能力

- `Player` trait：播放/暂停、定位、音量/静音、倍速、字幕/音轨、拖动
- `video()` 元素 + `video_controls` 默认控制条
- `RuzoraPlayer`：本地/网络（HLS）音视频播放，音频主时钟 + 同步校正
- `AudioFilePlayer`：音频-only 试听播放器（`.wav` / `.opus` / `.flac` / `.mp3`），
  实现 `Player`，可直接挂 `video_controls`
- 播放列表 / 循环模式、媒体元数据（标签 / 封面 / 章节 / 时长）、多音轨与字幕
- 重导出 `SurfaceProducer` / `SurfaceSource`、`SyncClock` / `SyncCorrector` / `SyncMaster`

## 特性（features）

| feature | 说明 |
|---|---|
| （默认） | ruzora 解码（Windows D3D11 / Linux·Android wgpu） |
| `wsola-stretch` | WSOLA 不变调倍速（纯 Rust） |
| `linux-audio` | Linux 音频输出（cpal/ALSA，需 `libasound2-dev`） |
| `ffmpeg` | 可选 FFmpeg 解码后端（默认关闭，需本机 FFmpeg 共享库） |
| `gstreamer` | 可选 GStreamer 解码后端（默认关闭） |

## 快速开始

视频播放：

```rust
use rgpui_video::video;

video()
    .source("movie.mp4")
    .controls(true)
    .w(px(1280.0))
    .h(px(720.0))
```

音频试听（自带 `Player` 接线，可直接挂 `video_controls` 控制条）：

```rust
use rgpui_video::{AudioFilePlayer, video_controls};

let player = AudioFilePlayer::open(std::path::Path::new("recording.opus"))?;
let controls = video_controls(cx.new(|_| player));
```

需要自定义 UI 时直接读 `Player` 方法（`position()` / `duration()` / `is_playing()` /
`volume()` …）；`set_looping(true)` 可循环试听。

## 平台支持

声明源为 `Cargo.toml` 的 `[package.metadata.rgpui.platforms]`，运行时用
`platform_support()` 查询。

| 平台 | 视频 | 音频 |
|---|---|---|
| Windows | `full`（ruzora + D3D11） | `full`（cpal/WASAPI） |
| Linux | `full`（ruzora + wgpu CPU 上传） | `stub`（需 `linux-audio` feature） |
| macOS | `compile-only`（降级空画面） | 无 |
| Android | `full`（ruzora + wgpu CPU 上传） | `full`（cpal/AAudio，API 26+） |

## 说明

- 本 crate 只做播放 UI 集成与输出调度，不做解码算法（解码在 `ruzora` 仓库）；
- 主仓 `rgpui` 保持纯 UI / 渲染 / 游戏运行时，不引入音视频依赖。
