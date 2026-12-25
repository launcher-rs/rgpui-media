//! rgpui 的游戏音频运行时核心：纯逻辑调度层与后端边界。
//!
//! 本 crate 只包含**纯逻辑、零平台依赖**的音频调度能力，不依赖任何声卡库或解码库：
//!
//! - [`MixBus`] / [`Mixer`]：命名混音总线（`bgm` / `sfx` / `voice`…）的音量、静音与感知曲线；
//! - [`SfxPool`]：音效并发名额（单资源限流 + 全局上限 + 最早淘汰）；
//! - [`BgmPlayer`]：BGM 状态机（循环 / 淡入淡出 / 定位），由调用方按步进 `dt` 驱动；
//! - [`Spatial2D`] / [`equal_power_gains`]：2D 声像（equal-power 曲线）；
//! - [`AudioBackend`]：音频输出边界 trait；[`SilentBackend`] 是无设备降级实现。
//!
//! # 分层
//!
//! ```text
//! 应用
//!   └─ rgpui-audio（本 crate，纯逻辑、零依赖）
//!        ├─ Mixer / MixBus     命名总线音量、静音、感知曲线（音量平方）
//!        ├─ SfxPool            音效并发名额与最早淘汰
//!        ├─ BgmPlayer          循环 / 淡入淡出 / 定位状态机
//!        ├─ Spatial2D          equal-power 2D 声像
//!        └─ AudioBackend trait  ← 唯一与声卡 / 解码相关的边界
//!             ├─ SilentBackend  无设备降级（本 crate 内建）
//!             └─ 真实后端       cpal + ruzora-audio（由媒体层输出栈实现）
//! ```
//!
//! # 示例
//!
//! ```
//! use rgpui_audio::{AudioSourceId, BusId, Mixer, SfxPool, VoiceId};
//!
//! let mut mixer = Mixer::new();
//! mixer.bus_mut("sfx").set_volume(0.8);
//! let sfx: BusId = "sfx".into();
//! let gain = mixer.mix_gain(&sfx, 1.0); // 0.8² = 0.64
//! assert!((gain - 0.64).abs() < 1e-6);
//!
//! let mut pool = SfxPool::new(16, 4);
//! let evicted = pool.acquire(AudioSourceId::new("jump"), VoiceId::new(1));
//! assert!(evicted.is_empty());
//! ```
//!
//! # 边界与规划
//!
//! - 真实输出后端（cpal 设备枚举、环形缓冲、音频线程、`ruzora-audio` 解码接入）由
//!   `rgpui-media` 仓库的媒体层实现 [`AudioBackend`]，本 crate 不依赖 cpal / ruzora；
//! - 与主仓 `rgpui` 无依赖关系：主仓不引入音视频栈；
//! - 设计细节与平台降级见 `docs/audio-design.md`，媒体层 TODO 见 `TODO-MEDIA.md`。

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod backend;
mod bgm;
mod bus;
mod error;
mod ids;
mod sfx;
mod spatial;

pub use backend::{AudioBackend, PlaybackParams, SilentBackend};
pub use bgm::{BgmPhase, BgmPlayer, BgmStep};
pub use bus::{MixBus, Mixer};
pub use error::AudioError;
pub use ids::{AudioSourceId, BusId, VoiceId};
pub use sfx::SfxPool;
pub use spatial::{Spatial2D, equal_power_gains};
