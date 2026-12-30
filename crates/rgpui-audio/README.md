# rgpui-audio

rgpui 的**游戏音频运行时**：混音总线、SFX 并发池、BGM 状态机、2D 声像与可插拔输出后端。

默认 feature 为**纯逻辑、零外部依赖**（不依赖声卡库或解码库），可在 wasm / 无设备平台编译；
真实输出与资源加载按 feature 启用。

## 能力

- `Mixer` / `MixBus`：命名总线的音量、静音与感知曲线（音量平方）
- `SfxPool`：音效并发名额（单资源限流 + 全局上限 + 最早淘汰）
- `BgmPlayer`：BGM 状态机（循环 / 淡入淡出 / 定位），调用方按 `dt` 步进
- `Spatial2D` / `equal_power_gains`：2D 声像（equal-power）
- `AudioBackend` trait：音频输出边界；`SilentBackend` 为无设备降级
- `CpalRuzoraBackend`（`cpal-backend`）：cpal + ruzora-audio 真实输出（增益 / 声像 / 音调 / 循环）
- `AudioLibrary`（`ruzora-resources`）：`AudioSourceId` → PCM / 文件流式句柄

## 特性（features）

| feature | 说明 | 依赖 |
|---|---|---|
| （默认） | 纯逻辑调度核心 | 无 |
| `ruzora-resources` | 音频资源加载（解码 PCM / 流式句柄） | `ruzora-audio` |
| `cpal-backend` | 真实声卡输出（cpal + ruzora-audio） | `cpal`、`ruzora-audio` |

Linux 使用 cpal 需要系统 ALSA 开发库（`libasound2-dev`）；Windows 走 WASAPI，Android 走 AAudio。

## 快速开始

```rust
use rgpui_audio::{AudioSourceId, BusId, Mixer, SfxPool, VoiceId};

let mut mixer = Mixer::new();
mixer.bus_mut("sfx").set_volume(0.8);       // 感知音量平方：0.8² = 0.64
let sfx: BusId = "sfx".into();
let gain = mixer.mix_gain(&sfx, 1.0);

let mut pool = SfxPool::new(16, 4);          // 全局 16 并发、单资源 4 并发
let evicted = pool.acquire(AudioSourceId::new("jump"), VoiceId::new(1));
```

真实声卡输出（`cpal-backend` feature）：

```rust
use rgpui_audio::{AudioSourceId, CpalRuzoraBackend, PlaybackParams};
use std::path::Path;

let backend = CpalRuzoraBackend::new()?;
let src = AudioSourceId::from("bgm");
backend.register_file(src.clone(), Path::new("bgm.opus"))?; // .wav/.opus/.flac/.mp3 等
let voice = backend.play(&src, PlaybackParams::default())?;
backend.set_gain(voice, 0.8);
backend.seek_voice(voice, 2.0);
let pos = backend.voice_position(voice);
```

需要现成的播放控制条 UI 时，见 [`rgpui-video`](https://crates.io/crates/rgpui-video) 的
`AudioFilePlayer` 与 `video_controls`。

## 说明

- 解码由独立仓库的 `ruzora-audio` 完成（纯 Rust），本 crate 只做调度与输出；
- 与主仓 `rgpui` 无依赖关系：主仓保持纯 UI / 渲染 / 游戏运行时。
