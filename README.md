# rgpui-media

[![CI](https://github.com/launcher-rs/rgpui-media/actions/workflows/ci.yml/badge.svg)](https://github.com/launcher-rs/rgpui-media/actions/workflows/ci.yml)
[![crates.io rgpui-video](https://img.shields.io/crates/v/rgpui-video.svg)](https://crates.io/crates/rgpui-video)
[![crates.io rgpui-audio](https://img.shields.io/crates/v/rgpui-audio.svg)](https://crates.io/crates/rgpui-audio)

rgpui 的**媒体播放层**：视频元素、音频输出、字幕轨与音视频同步。独立 git 仓库，
通过 registry 依赖已发布的 `rgpui` 1.9.0+ 核心，不修改主仓。

> 设计目标见 [`DESIGN.md`](DESIGN.md)，媒体层规划见 [`TODO-MEDIA.md`](TODO-MEDIA.md)，
> 视频元素本身待办见 [`TODO.md`](TODO.md)，游戏音频运行时设计见 [`docs/audio-design.md`](docs/audio-design.md)。

## 安装

```toml
[dependencies]
rgpui-video = "0.1"   # 视频元素 / Player / 控制条 / AudioFilePlayer
rgpui-audio = "0.1"   # 游戏音频运行时（默认零依赖；按 feature 启用真实输出）
rgpui = "1.9"         # 主仓 UI / 渲染 / 游戏运行时（本仓依赖它）
```

可选 feature：`rgpui-audio` 的 `cpal-backend`（cpal 真实输出）、`ruzora-resources`（资源库）；
`rgpui-video` 的 `wsola-stretch`（保调倍速）、`linux-audio`（Linux ALSA 输出）、
`ffmpeg` / `gstreamer`（可选解码后端）。

## 定位

```
应用 → rgpui-media（本仓库）→ rgpui（registry 1.9.0+）
                          ↘ ruzora-audio / ruzora-video（独立仓库，纯 Rust 解码）
                          ↘ cpal（实时音频输出）
```

本仓库**只做媒体播放的 UI 集成与输出调度**，不做解码算法（解码全在 ruzora）。
主仓 `rgpui` 保持纯 UI/渲染/游戏运行时，不引入音视频依赖。

## 结构

| crate | 职责 | 状态 |
|---|---|---|
| `rgpui-video` | `Player` trait、`video()` 元素、默认 HTML5 控制条、`RuzoraPlayer`；可选 feature `ffmpeg` 提供 `FfmpegPlayer`、`gstreamer` 提供 `GstPlayer`；根模块重导出 `SurfaceProducer` / `SurfaceSource` | 已落地 |
| `rgpui-audio` | 游戏音频运行时：混音总线、SFX 并发池、BGM 状态机、2D 声像；默认纯逻辑零依赖，`ruzora-resources` 资源库 + `cpal-backend` 真实输出后端按 feature 启用 | 已落地 |
| `rgpui-recorder` | 录制一行封装：录音（系统回环 / 麦克风、动态设备切换）、录屏（RGBA 帧 → H.264 → MP4，可音画同录）、截图 PNG 落盘与基础编辑（`crop` / `resize` / `rotate` / 翻转）；Linux 需 `linux-audio` feature | 已落地 |
| `ruplayer` | 桌面参考播放器二进制：音视频播放、播放列表/循环/随机、元数据与封面、章节跳转、字幕/多音轨、文件对话框与拖放 | 已落地 |

平台接缝不单独建 crate：`SurfaceProducer` / `SurfaceSource` 直接来自主仓 `rgpui`，由 `rgpui-video`
根模块重导出，供视频消费方与 3D 视口 / 截图等生产者复用。
音视频同步时钟也不单独建 crate：直接复用 `ruzora-playback` 的 `SyncClock` / `SyncCorrector` / `SyncMaster`，
并由 `rgpui-video` 根模块重导出、接入 `RuzoraPlayer` 的音频主时钟校正。
播放列表 / 循环模式、轨道清单与媒体元数据（标签 / 封面 / 章节 / 时长）同样复用 ruzora 的
`Playlist` / `MediaTracks` / `MediaMetadata`，由 `rgpui-video` 根模块重导出。

## 平台支持

声明源是 `crates/rgpui-video/Cargo.toml` 的 `[package.metadata.rgpui.platforms]`，
规范见 `docs/plugin-platform-spec.md`，运行时查询 `rgpui_video::platform_support()`。

| 平台 | 视频 | 音频 | 备注 |
|---|---|---|---|
| Windows | `full`（ruzora + D3D11） | `full`（cpal/WASAPI） | CI windows job，WARP 真跑 |
| Linux | `full`（ruzora + wgpu CPU 上传） | `stub`（需 `linux-audio` feature） | CI check job |
| macOS | `compile-only`（降级空画面） | 无 | CI check job |
| Android | `full`（ruzora + wgpu CPU 上传） | `full`（cpal/AAudio，API 26+） | NDK 编译 + 真机 smoke（含 AAudio 输出） |

## 快速开始

```rust
use rgpui_video::video;

video()
    .source("movie.mp4")
    .controls(true)
    .w(px(1280.0))
    .h(px(720.0))
```

音频试听（`AudioFilePlayer`：`.wav` / `.opus` / `.flac` / `.mp3` 等录音文件，自带 `Player` 接线，可直接挂 `video_controls` 控制条）：

```rust
use rgpui_video::{AudioFilePlayer, video_controls};

// 打开即开始播放；返回 Err 仅表示文件不存在
let player = AudioFilePlayer::open(std::path::Path::new("recording.opus"))?;
let controls = video_controls(cx.new(|_| player)); // 现成 UI：播放/暂停、进度、音量、静音
```

需要自定义 UI 时直接读 `Player` 方法（`position()` / `duration()` / `is_playing()` / `volume()` …），
或用 `set_looping(true)` 循环试听。

更多用法、控制条、快捷键、音画同步说明见 [`TODO.md`](TODO.md) 与
[消费方集成指南](docs/consumer-integration.md)。

游戏音频（`rgpui-audio`，纯逻辑调度核心，零外部依赖）：

```rust
use rgpui_audio::{AudioSourceId, BusId, Mixer, SfxPool, VoiceId};

let mut mixer = Mixer::new();
mixer.bus_mut("sfx").set_volume(0.8); // 音量平方曲线：0.8² = 0.64
let sfx: BusId = "sfx".into();
let gain = mixer.mix_gain(&sfx, 1.0);

let mut pool = SfxPool::new(16, 4); // 全局 16 并发、单资源 4 并发
let evicted = pool.acquire(AudioSourceId::new("jump"), VoiceId::new(1)); // 超限返回需 stop 的旧语音
```

真实声卡输出由可选 feature `cpal-backend` 的 `CpalRuzoraBackend`（cpal + ruzora-audio 多语音混音）
负责，资源加载由 `ruzora-resources` 的 `AudioLibrary` 负责：

```sh
# 真实后端 + 游戏 BGM/SFX 叠加示例（无声卡自动降级，--silent 强制无头）
cargo run -p rgpui-audio --features cpal-backend --example game_audio
cargo test -p rgpui-audio --features cpal-backend
```

默认 feature 不引入 cpal / ruzora-audio，无声卡或未接输出平台可用 `SilentBackend` 降级。
详见 [`docs/audio-design.md`](docs/audio-design.md)。

## 参考播放器 ruplayer

`crates/ruplayer` 是本仓库 dogfooding 的桌面播放器（参考主流播放器布局）：

- 视频走 `RuzoraPlayer` + `video()`；纯音频走 `rgpui_video::AudioFilePlayer`（底层复用
  真实音频引擎），实现 `Player`，因此统一复用 `video_controls` 控制条（播放/暂停、拖动进度、音量/静音、
  倍率、全屏与时间码）；
- 左侧播放列表（打开/添加、循环模式、随机、点击切歌）；中间视频画面或音频封面；
  右侧媒体信息（标题/艺人/专辑/时长/文件、封面缩略图、章节点击跳转、音轨/字幕状态与切换）；
- 支持文件对话框（`Ctrl+O` / 打开 / 添加）、拖放媒体文件、播放列表自动切歌（片尾按循环/随机规则）；
- 快捷键：空格播放/暂停、←/→ ±5s、↑/↓ 音量、M 静音、F 全屏、N/P 切歌、
  L 列表、I 信息、C/Shift+C 字幕、A 音轨、R 循环、S 随机。

```sh
cargo run --offline -p ruplayer -- [媒体文件...]
cargo run --offline -p ruplayer -- --help
```

音频-only 模式复用 `CpalRuzoraBackend` 的语音控制（暂停 / 定位 / 位置 / 结束检测），
倍速固定 1x；后续计划见 [`TODO-MEDIA.md`](TODO-MEDIA.md) 的 P5 章节。

## 可选 FFmpeg 后端（feature `ffmpeg`，默认关闭）

默认解码全部走 ruzora；需要播放 ruzora 尚未覆盖的容器/编码时，可开启可选 feature `ffmpeg`
（`ffmpeg-next` 9.1 链接本机 FFmpeg 9.1 shared 库），显式创建 `FfmpegPlayer` 实体接入：

```rust
use rgpui_video::{FfmpegPlayer, video};

let player = cx.new(|cx| {
    let mut player = FfmpegPlayer::open("movie.wmv").expect("打开失败");
    player.start_heartbeat(cx);
    player.play();
    player
});
video().player(player).controls(true)
```

```sh
# 需本机 FFmpeg 9.1 shared 构建与 pkg-config/libclang 环境，完整变量见 AGENTS.md
cargo test -p rgpui-video --features ffmpeg --lib
cargo run -p rgpui-video --features ffmpeg --example ffmpeg_player -- sample.mp4
```

当前真机路径限 Windows：后台线程解码 BGRA 帧 + D3D11 同设备上传 + cpal 音频主时钟（支持播放/暂停、
seek、音量/静音；v1 固定 1x 倍速、无字幕）。其它平台开启 feature 可编译但 `open` 返回不支持。
`video().source(path)` 仍固定走 ruzora，不会因该 feature 隐式切换后端。

## 可选 GStreamer 后端（feature `gstreamer`，默认关闭）

与 FFmpeg 并列的第二个可选 `Player` 后端：开启 feature `gstreamer`（`gstreamer` /
`gstreamer-video` / `gstreamer-app` 0.25 链接本机 GStreamer 1.28 MSVC x64 的 runtime + devel），
由 `playbin` 负责解复用、解码、音频输出与音画同步，视频经
`videoconvert ! video/x-raw,format=BGRA ! appsink` 交出 BGRA 帧，再走与 `RuzoraPlayer` 相同的
D3D11 同设备上传：

```rust
use rgpui_video::{GstPlayer, video};

let player = cx.new(|cx| {
    let mut player = GstPlayer::open("movie.mkv").expect("打开失败");
    player.start_heartbeat(cx);
    player.play();
    player
});
video().player(player).controls(true)
```

```sh
# 需本机 GStreamer 1.28 MSVC x64（runtime + devel）与 pkg-config，环境变量见 AGENTS.md
cargo test -p rgpui-video --features gstreamer --lib
cargo run -p rgpui-video --features gstreamer --example gst_player -- sample.mp4
```

当前真机路径限 Windows，支持播放/暂停、seek、音量/静音；v1 固定 1x、无字幕。`video().source(path)`
仍固定走 ruzora，不因 feature 隐式切换。

## 门禁

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --workspace

# 含 cpal 真实后端的门禁（Windows；Linux 先装 libasound2-dev）
cargo clippy --workspace --all-targets --features rgpui-audio/cpal-backend -- -D warnings
cargo test --workspace --features rgpui-audio/cpal-backend
```

CI（`.github/workflows/ci.yml`）在 Windows 上跑上面两套（含 `cpal-backend`），
在 Linux / macOS 上跑默认 feature 的 check；Linux 侧另装 `libasound2-dev` 后
`cargo check -p rgpui-audio --lib --features cpal-backend`，确保上游 `ruzora-audio`
的 API 变更（例如新增字段）在 Linux 也能被编译检查到。

## 发布

1. 版本号统一在根 `Cargo.toml` 的 `[workspace.package].version` 维护；
2. **发布前必须等 CI 全绿**（尤其 Windows job 的 `cpal-backend` 编译），
   本地可用上面的门禁复跑，避免只跑默认 feature 漏掉真实后端；
3. `cargo publish -p rgpui-audio --dry-run` / `-p rgpui-video --dry-run` 通过后再正式发布。
