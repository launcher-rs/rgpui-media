# rgpui-audio 设计文档

> 状态：**调度核心 + 资源库 + 真实 cpal 输出后端已落地**（打开 `cpal-backend` 后 35 项单测 + 1 项文档测试）。
> 默认 feature 保持纯逻辑零依赖，`ruzora-resources` / `cpal-backend` 按需开启；进度见
> [`TODO-MEDIA.md`](../TODO-MEDIA.md) P1。顶层定位见 [`DESIGN.md`](../DESIGN.md)，
> 仓库总览见 [`README.md`](../README.md)。

## 定位

`rgpui-audio` 是 `rgpui-media` 仓库里的**游戏音频运行时**：面向游戏 / 交互应用的多 BGM、
多音效、混音总线与 2D 声像；与 `rgpui-video` 里的「单轨视频音频输出」各司其职，共用同一个
后端边界 trait。

- **默认纯逻辑、零外部依赖**：默认 feature 只用 `std`，不依赖 `cpal` / `ruzora-audio` / `rgpui`，
  任何平台（含 wasm）都能编译与单测。
- **真实能力按 feature 叠加**：`ruzora-resources` 引入 `ruzora-audio` 做资源加载与流式语音；
  `cpal-backend` 再引入 `cpal` 做声卡输出（Windows 优先）。
- **解码在 ruzora、输出在 cpal、调度在本 crate**：本 crate 决定「什么时候播、增益多少、淘汰谁」
  以及怎样把多路语音混成设备 PCM。

## 分层

```
应用（游戏 / 桌宠 / 交互应用）
  └─ rgpui-audio（crates/rgpui-audio）
       ├─ Mixer / MixBus        命名总线音量、静音、感知曲线（音量平方）
       ├─ SfxPool               音效并发名额：单资源限流 + 全局上限 + 最早淘汰
       ├─ BgmPlayer             循环 / 淡入淡出 / 定位状态机（步进 dt 驱动）
       ├─ Spatial2D             equal-power 2D 声像（pan → 左右增益）
       ├─ AudioBackend trait    ← 唯一与声卡 / 解码相关的边界
       │    ├─ SilentBackend    无设备降级（默认 feature 内建）
       │    └─ CpalRuzoraBackend 真实后端（`cpal-backend` feature）
       └─ AudioLibrary          资源加载（`ruzora-resources` feature）
            └─ ruzora-audio      AudioRegistry / AudioSource / AudioVoice
```

依赖方向单向：`应用 → rgpui-audio（可选 cpal / ruzora-audio）`。
默认 feature 下 `rgpui-audio` 不知道 cpal 与 ruzora 的存在。

## 与 `rgpui-video` 现有音频输出的关系

`crates/rgpui-video/src/audio.rs` 是视频播放器的单轨输出栈：`ruzora-audio` 流式解码 →
cpal/WASAPI 专用线程 → 环形缓冲 → 设备枚举/切换 → 音画同步主时钟。它已经过真机验证。

`rgpui-audio` 现在自带面向多语音的 `CpalRuzoraBackend`（50 ms 环形缓冲 + 混音线程 + cpal 回调），
暂不迁移 `rgpui-video` 的 `AudioEngine`：视频侧还包含 seek / 倍率 / 音轨切换 / 设备跟随与主时钟，
两边互不阻塞。后续如要合并，目标是让视频音频也实现 [`AudioBackend`]，由本 crate 统一输出设备细节。

## 模块清单

| 文件 | 公开类型 | 职责 |
|---|---|---|
| `src/ids.rs` | `AudioSourceId`、`BusId`、`VoiceId` | newtype 标识；避免相邻 `String`/`u64` 混传 |
| `src/error.rs` | `AudioError` | `InvalidValue` / `Backend` 两类错误，手写 `Display`/`Error`（零依赖） |
| `src/backend.rs` | `AudioBackend` trait、`PlaybackParams`、`SilentBackend` | 输出边界；参数钳制；`take_finished()` 自然结束事件；无设备降级 |
| `src/bus.rs` | `MixBus`、`Mixer` | 命名总线：线性音量、静音、音量平方曲线；未登记按满音量 |
| `src/sfx.rs` | `SfxPool` | 音效并发名额与淘汰；`acquire` 返回需停掉的旧语音；`release_finished` 批量归还自然结束名额 |
| `src/bgm.rs` | `BgmPlayer`、`BgmPhase`、`BgmStep` | BGM 状态机：停止 / 淡入 / 播放 / 淡出；不做时钟 |
| `src/spatial.rs` | `Spatial2D`、`equal_power_gains` | 2D 声像：equal-power 左右增益 |
| `src/library.rs` | `AudioLibrary`、`AudioSourceInfo` | `ruzora-resources`：资源注册（PCM / 预加载 / 文件 / 字节）、卸载、元信息 |
| `src/cpal_backend.rs` | `CpalRuzoraBackend` | `cpal-backend`：多语音混音线程 + cpal 输出流 + 增益/声像 |
| `src/rgpui_audio.rs` | 根模块 | 文档、re-export、crate 级 lint（禁 unwrap/expect/panic） |

## 核心规则

### 音量感知曲线（`MixBus::gain`）

总线增益 = `volume²`（线性音量 `0..=1`），静音时恒为 `0`。与 `rgpui-video` 的 `volume_gain()`
同一约定：半程线性音量 → `0.25`（约 -12 dB），听感更贴近人耳对数曲线。

最终语音增益通过 `Mixer::mix_gain(bus, voice_gain)` 计算：
`clamp(bus_gain × clamp(voice_gain), 0, 1)`。

### 音效并发池（`SfxPool`）

- 每种 `AudioSourceId` 最多 `max_per_source` 个并发；全池最多 `max_global` 个（两者至少为 1）。
- 新语音启动后调用 `acquire(source, voice)`，超限时**先淘汰同资源最早的语音，再淘汰全池最早的语音**，
  按淘汰顺序返回需要 `stop` 的 `VoiceId` 列表。
- 语音自然结束（或主动停止）后调用 `release(voice)` 归还名额；`clear()` 返回全部活跃语音并清空池。

### BGM 状态机（`BgmPlayer`）

阶段：`Stopped` →（`play(looping, fade_in_secs)`）→ `FadingIn` → `Playing` →
（`stop(fade_out_secs)`）→ `FadingOut` → `Stopped`。

- 不带系统时钟：由调用方每帧/每个固定步调用 `advance(dt)`，适合与固定步主循环对齐，也便于单测与确定性回放。
- `advance` 返回 `BgmStep { gain, stopped }`：`stopped == true` 只在**本步转入停止**时出现一次，
  调用方据此停掉后端语音；其余步只需把 `gain` 写进 `backend.set_gain`。
- `set_duration(Some(d))` 后：循环模式位置按 `d` 回绕；非循环模式到点自动停止并置 `stopped`。
- `seek(secs)` 只改位置状态（负数钳为 0），不触碰后端；调用方自行同步 `play(start_secs)`。

### 2D 声像（`Spatial2D`）

`pan ∈ [-1, 1]` → 角度 `(pan + 1) × π/4` → 左右增益 `[cos θ, sin θ]`（equal-power）：
居中时左右各约 `0.707`，硬左 `[1, 0]`，硬右 `[0, 1]`；左右增益平方和恒为 1。

## 资源加载（`AudioLibrary`，`ruzora-resources` feature）

```rust
use rgpui_audio::{AudioLibrary, AudioSourceId};

let library = AudioLibrary::new();
library.register_pcm("sfx/jump", pcm_samples, 48_000, 1)?;       // 已解码 PCM
library.preload_file("sfx/hit", "assets/hit.wav")?;              // 整文件解码为 PCM（ruzora 提供）
library.preload_bytes("sfx/coin", wav_bytes)?;                   // 整段内存音频解码为 PCM
library.register_file("bgm/theme", "assets/theme.ogg")?;         // 流式重开，多语音独立解码
library.register_bytes("bgm/mem", wav_bytes)?;                   // 内存字节流式源
library.unregister(&AudioSourceId::from("sfx/hit"))?;            // 有活跃语音时拒绝
```

- `register_pcm` / `preload_file` / `preload_bytes`：整段 PCM 常驻内存，触发延迟最低，适合短音效；
  `preload_*` 内部直接调用 ruzora 的 `register_file_as_pcm` / `register_bytes_as_pcm`；
- `register_file` / `register_bytes`：每次 `play` 重开独立解码源，适合长 BGM 与多语音复用；
- `source_info` 提供采样率 / 声道 / 时长 / 是否流式 / 活跃语音数，加载期可做校验；
- `unregister` 在仍有活跃语音时报错；`force_unregister` 立即摘除表项，已分配语音继续播完后自动回收。

## 接线顺序（推荐）

```text
启动音效：
  1. 计算最终增益：`let gain = mixer.mix_gain(&bus, voice_gain);`
  2. 启动后端语音：`let voice = backend.play(&source, PlaybackParams { gain, pan, ..Default::default() })?;`
  3. 登记并发名额：`let evicted = pool.acquire(source, voice);`
  4. 停掉被淘汰的旧语音：`for old in evicted { backend.stop(old); }`

每帧 / 固定步：
  - `let finished = backend.take_finished();`
  - `pool.release_finished(&finished);`            // 自动归还自然结束的音效名额
  - `let step = bgm.advance(dt);`
  - `backend.set_gain(bgm_voice, mixer.mix_gain(&bgm_bus, step.gain));`
  - `if step.stopped { backend.stop(bgm_voice); }`

停止 / 切换场景：
  - `for voice in pool.clear() { backend.stop(voice); }`
```

> `VoiceId` 由 `backend.play` 分配，所以先 `play` 再 `pool.acquire`；若 `play` 失败则不需要登记名额。
> `PlaybackParams::gain` 是最终线性增益（总线平方曲线已在 `mixer.mix_gain` 里乘好），
> `CpalRuzoraBackend` 直接按它缩放，不再重复做平方映射。
> 语音非循环播完后，`CpalRuzoraBackend` 的混音线程会自动把它从活跃集合移除（`active_voices` 随之减少），
> 并进入 `take_finished()` 事件队列（边沿触发，同一语音只上报一次；手动 `stop` 不上报）；
> 队列上限 1024 条，调用方长期不轮询时丢弃最旧事件。
> 混音线程用 ruzora 的 `read_frames_reuse`（带限多相 sinc 重采样 + `DownmixMatrix` 下混 + 零分配复用缓冲）拉取语音 PCM。

## 平台与降级

| 环境 | 后端 | 行为 |
|---|---|---|
| Windows | `CpalRuzoraBackend`（`cpal-backend` feature） | 50 ms 环形缓冲 + 混音线程 + cpal/WASAPI 输出；无声卡时 `new()` 返回错误，调用方可降级 |
| Linux（启用 `cpal-backend`，需系统 ALSA 开发库） | 同上（cpal/ALSA） | 未做真机验证；默认不开 feature |
| Android / macOS / wasm / 无头测试 | `SilentBackend`（默认 feature） | `play` 返回 `Backend` 错误，其余 no-op，不 panic |

`SilentBackend` 保证调度层在任何平台都能跑通：`sample_rate()` 返回占位 48 kHz，
`play` 如实报告「未接入音频输出」，不会谎称成功，也不 panic。
`CpalRuzoraBackend` 的声像在立体声及多声道输出的前两路（左 / 右）应用平衡增益：
居中 `[1, 1]`、硬左 `[1, 0]`、硬右 `[0, 1]`；单声道输出忽略声像；多声道其余声道只乘增益。
混音结果在写入设备前钳制到 `[-1, 1]`。

## 现状与下一步

已完成：

- `AudioSourceId` / `BusId` / `VoiceId`、`AudioError`
- `AudioBackend` trait、`PlaybackParams`、`SilentBackend`
- `MixBus` / `Mixer`、`SfxPool`、`BgmPlayer`、`Spatial2D` / `equal_power_gains`
- `AudioLibrary`（`ruzora-resources`）：PCM / 预加载（文件与内存字节）/ 流式注册与卸载、元信息查询
- `CpalRuzoraBackend`（`cpal-backend`）：资源库委托、多语音混音线程、增益 / 声像 / 音调、
  `read_frames_reuse` 零分配读取、自然结束事件（`take_finished`）；`PlaybackParams::pitch`
  与运行时 `set_voice_pitch` / `set_voice_looping`（`0.25..=4.0`，越界钳制）；
  输出设备枚举与运行时切换（稳定 `DeviceId`，未显式选设备时跟随系统默认）
- `SfxPool::release_finished`：批量归还自然结束的音效名额（配合 `backend.take_finished()`）
- `examples/game_audio.rs`：BGM 淡入循环 + 多音效 + 总线音量调节 + 自然结束回收；无声卡或 `--silent` 走 `SilentBackend`
- 打开 `cpal-backend` 后 35 项单测 + 1 项文档测试；`#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`

已对齐 ruzora 2026-12-26 的 `AudioVoice` 优化：带限多相 sinc 重采样、`DownmixMatrix`
（含 Opus Vorbis 布局重排）、零分配 `read_frames_into` / `read_frames_reuse`、
`take_finished` 结束事件队列、`register_file_as_pcm` / `register_bytes_as_pcm`。

### 倍速后端 CPU 吞吐基准

`cargo test -p rgpui-video --lib --release audio::tests::stretch_throughput -- --ignored --nocapture`
（30 秒 48 kHz 立体声合成信号，模拟 Feeder 的 0.25s 有界缓冲），Windows release 实测：

| 后端 | 0.5x | 1x | 2x |
| --- | --- | --- | --- |
| 基本（整帧复制/丢弃） | 441x 实时 | 574x 实时 | 530x 实时 |
| WSOLA（`wsola-stretch`） | 4.8x 实时 | 9.5x 实时 | 18.4x 实时 |

默认仍用基本后端（开销可忽略）；WSOLA 在 0.5x 约占单核 20%，且带约 0.2s 前瞻延迟，
因此只作为可选 feature 提供。主观听感对比未自动验证。

待补：

- 将 `rgpui-video/src/audio.rs` 的视频音频输出也迁到共享后端

## 相关文档

- [`DESIGN.md`](../DESIGN.md)：仓库总体设计目标
- [`TODO-MEDIA.md`](../TODO-MEDIA.md)：媒体层规划与勾选进度
- [`consumer-integration.md`](consumer-integration.md)：消费方集成指南（视频侧）
- [`README.md`](../README.md)：仓库总览与平台矩阵

## 质量门禁

```sh
cargo fmt -p rgpui-audio -- --check
cargo clippy -p rgpui-audio --all-targets --offline -- -D warnings
cargo test -p rgpui-audio --offline
# 打开资源库 / 真实后端与示例：
cargo clippy -p rgpui-audio --all-targets --features cpal-backend --offline -- -D warnings
cargo test -p rgpui-audio --features cpal-backend --offline
cargo run -p rgpui-audio --features cpal-backend --example game_audio -- --silent
```
