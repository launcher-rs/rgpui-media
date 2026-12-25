# rgpui-media

rgpui 的**媒体播放层**：视频元素、音频输出、字幕轨与音视频同步。独立 git 仓库，
通过 registry 依赖已发布的 `rgpui` 1.9.0+ 核心，不修改主仓。

> 起点代码复制自 `rgpui-video`（原仓库保留不动），在其基础上扩展为完整媒体层。
> 设计目标见 [`DESIGN.md`](DESIGN.md)，媒体层规划见 [`TODO-MEDIA.md`](TODO-MEDIA.md)，
> 视频元素本身待办见 [`TODO.md`](TODO.md)，游戏音频运行时设计见 [`docs/audio-design.md`](docs/audio-design.md)。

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
| `rgpui-video` | `Player` trait、`video()` 元素、默认 HTML5 控制条、`RuzoraPlayer`；根模块重导出 `SurfaceProducer` / `SurfaceSource` | 已落地 |
| `rgpui-audio` | 游戏音频运行时：混音总线、SFX 并发池、BGM 状态机、2D 声像；默认纯逻辑零依赖，`ruzora-resources` 资源库 + `cpal-backend` 真实输出后端按 feature 启用 | 已落地 |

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
| Android | `full`（ruzora + wgpu CPU 上传） | `stub`（解码已验证、输出未接） | NDK 编译 + 真机 smoke |

## 快速开始

```rust
use rgpui_video::video;

video()
    .source("movie.mp4")
    .controls(true)
    .w(px(1280.0))
    .h(px(720.0))
```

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

## 门禁

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --workspace
```
