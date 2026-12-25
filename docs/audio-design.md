# rgpui-audio 设计文档

> 状态：**骨架已落地**（纯逻辑调度核心 + 无设备降级，25 项单测 + 1 项文档测试）。
> 真实声卡输出后端（cpal + `ruzora-audio`）与示例待接，进度见 [`TODO-MEDIA.md`](../TODO-MEDIA.md) P1。
> 顶层定位见 [`DESIGN.md`](../DESIGN.md)，仓库总览见 [`README.md`](../README.md)。

## 定位

`rgpui-audio` 是 `rgpui-media` 仓库里的**游戏音频运行时**：面向游戏 / 交互应用的多 BGM、
多音效、混音总线与 2D 声像；与 `rgpui-video` 里的「单轨视频音频输出」各司其职，共用同一个
后端边界 trait。

- **纯逻辑、零外部依赖**：只用 `std`，不依赖 `cpal` / `ruzora-audio` / `rgpui`，任何平台
  （含 wasm）都能编译与单测。
- **不碰解码与声卡**：解码在 `ruzora`，声卡输出在真实后端实现；本 crate 只决定
  「什么时候播、增益多少、淘汰谁」。

## 分层

```
应用（游戏 / 桌宠 / 交互应用）
  └─ rgpui-audio（crates/rgpui-audio，纯逻辑、零依赖）
       ├─ Mixer / MixBus        命名总线音量、静音、感知曲线（音量平方）
       ├─ SfxPool               音效并发名额：单资源限流 + 全局上限 + 最早淘汰
       ├─ BgmPlayer             循环 / 淡入淡出 / 定位状态机（步进 dt 驱动）
       ├─ Spatial2D             equal-power 2D 声像（pan → 左右增益）
       └─ AudioBackend trait    ← 唯一与声卡 / 解码相关的边界
            ├─ SilentBackend    无设备降级（本 crate 内建）
            └─ 真实后端         cpal + ruzora-audio（由媒体层输出栈实现）
```

依赖方向单向：`应用 → rgpui-audio → (trait 实现) 真实后端 → cpal / ruzora-audio`。
`rgpui-audio` 自身不知道 cpal 与 ruzora 的存在。

## 与 `rgpui-video` 现有音频输出的关系

`crates/rgpui-video/src/audio.rs` 是视频播放器的单轨输出栈：`ruzora-audio` 流式解码 →
cpal/WASAPI 专用线程 → 环形缓冲 → 设备枚举/切换 → 音画同步主时钟。它已经过真机验证。

本 crate **不重复造输出栈**；未来把这份输出栈中「设备 + 环形缓冲 + 音频线程 + 解码」
的部分抽成 `CpalRuzoraBackend` 实现 [`AudioBackend`]，让：

- 游戏 BGM / SFX（本 crate）与视频音频共用同一套输出后端；
- `rgpui-video` 的 `AudioEngine` 只负责视频流的时间线/音画同步，不再直接持有设备细节。

在此之前，`rgpui-video` 保持现状不动，两边互不阻塞。

## 模块清单

| 文件 | 公开类型 | 职责 |
|---|---|---|
| `src/ids.rs` | `AudioSourceId`、`BusId`、`VoiceId` | newtype 标识；避免相邻 `String`/`u64` 混传 |
| `src/error.rs` | `AudioError` | `InvalidValue` / `Backend` 两类错误，手写 `Display`/`Error`（零依赖） |
| `src/backend.rs` | `AudioBackend` trait、`PlaybackParams`、`SilentBackend` | 输出边界；参数钳制；无设备降级 |
| `src/bus.rs` | `MixBus`、`Mixer` | 命名总线：线性音量、静音、音量平方曲线；未登记按满音量 |
| `src/sfx.rs` | `SfxPool` | 音效并发名额与淘汰；`acquire` 返回需停掉的旧语音 |
| `src/bgm.rs` | `BgmPlayer`、`BgmPhase`、`BgmStep` | BGM 状态机：停止 / 淡入 / 播放 / 淡出；不做时钟 |
| `src/spatial.rs` | `Spatial2D`、`equal_power_gains` | 2D 声像：equal-power 左右增益 |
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

## 接线顺序（推荐）

```text
启动音效：
  1. 计算最终增益：`let gain = mixer.mix_gain(&bus, voice_gain);`
  2. 启动后端语音：`let voice = backend.play(&source, PlaybackParams { gain, pan, ..Default::default() })?;`
  3. 登记并发名额：`let evicted = pool.acquire(source, voice);`
  4. 停掉被淘汰的旧语音：`for old in evicted { backend.stop(old); }`

每帧 / 固定步：
  - `let step = bgm.advance(dt);`
  - `backend.set_gain(bgm_voice, step.gain);`
  - `if step.stopped { backend.stop(bgm_voice); }`

停止 / 切换场景：
  - `for voice in pool.clear() { backend.stop(voice); }`
```

> `VoiceId` 由 `backend.play` 分配，所以先 `play` 再 `pool.acquire`；若 `play` 失败则不需要登记名额。

## 平台与降级

| 环境 | 后端 | 行为 |
|---|---|---|
| Windows | `CpalRuzoraBackend`（待接，复用 `rgpui-video` WASAPI 输出栈） | 调 `rgpui-video` 现成音频栈 |
| Linux（启用 `linux-audio`） | 同上（cpal/ALSA） | 同上 |
| Android | `SilentBackend`（当前） | `play` 返回 `Backend` 错误，其余 no-op，不 panic |
| macOS / wasm / 无头测试 | `SilentBackend` | 同上；纯逻辑照常运行、可单测 |

`SilentBackend` 保证调度层在任何平台都能跑通：`sample_rate()` 返回占位 48 kHz，
`play` 如实报告「未接入音频输出」，不会谎称成功，也不 panic。

## 现状与下一步

已完成（本 crate，纯逻辑）：

- `AudioSourceId` / `BusId` / `VoiceId`、`AudioError`
- `AudioBackend` trait、`PlaybackParams`、`SilentBackend`
- `MixBus` / `Mixer`、`SfxPool`、`BgmPlayer`、`Spatial2D` / `equal_power_gains`
- 25 项单元测试 + 1 项文档测试；`#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`

待补（见 `TODO-MEDIA.md` P1）：

- `CpalRuzoraBackend`：把 `rgpui-video/src/audio.rs` 的输出栈抽成 `AudioBackend` 实现（Windows 优先）
- 资源加载：`AudioSourceId` → 解码后 PCM / 流式句柄的注册与卸载（消费 `ruzora-audio`）
- 示例：BGM + 多音效 + 总线音量调节的无头演示（`SilentBackend` / 真实后端两套）
- 音效循环与 pitch 变更（`PlaybackParams` 未来扩展）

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
```
