//! 视频视图：播放器交给它的帧每帧合成，配 HTML5 形状的控制条。
//!
//! `rgpui-video` 是平台解码器之上的门面——如今是 Windows 的 D3D11 生产者，
//! 将来是 Linux 的 VA-API / macOS 的 VideoToolbox——所以应用从不点名解码器。
//! 它要么给视图一个 source 让门面打开解码器，要么直接递一个自己的 player 实体。
//!
//! # 平台支持
//!
//! 与 `Cargo.toml` 的 `[package.metadata.rgpui.platforms]`、README 平台矩阵三处一致。
//! 运行时用 [`platform_support()`] 查询，避免「编译过了但黑屏」。
//!
//! | 平台 | 等级 | 内建 `source()` | 说明 |
//! |---|---|---|---|
//! | Windows | full | ruzora + D3D11 | CI 真跑（WARP + demo） |
//! | Linux | full | ruzora + wgpu（CPU 上传 v1） | 音频需 `linux-audio` feature |
//! | macOS | compile-only | 降级为空画面 | 请用 `player()` / `producer()` 自带帧来源 |
//! | Android | full | ruzora + wgpu（CPU 上传 v1） | 真机已验证（视频 + AAudio 音频） |
//!
//! 控制条是无头且可替换的：无头状态是 [`Transport`]；[`video_controls`] 是它的
//! 一种渲染（HTML5 形状的条），而 [`Video::controls`] 接受 `true`、`false` 或任意
//! element——用户自定义的条通过顶替默认条被传进去。

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::any::Any;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rgpui::{
    AnyElement, App, AppContext, Entity, EntityId, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ObjectFit, ParentElement, Refineable, StyleRefinement, Styled, View,
    ViewElement, Window, div, px, rgb, rgba, surface,
};

/// 平台接缝类型从主仓重新导出：视频消费方以及 3D 视口 / 截图等生产者都可直接用
/// `rgpui_video::{SurfaceProducer, SurfaceSource}`，不单独拆 platform crate。
pub use rgpui::{SurfaceProducer, SurfaceSource};

// 音频：Windows（WASAPI）、Android（AAudio）与开了 linux-audio 的 Linux（ALSA）
// 用真实 cpal 引擎；其余平台（macOS、未开 feature 的 Linux）走存根。
// 视频解码与 wgpu 上传在 Linux/Android 共用一条路径。
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
mod audio;
#[cfg(not(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
)))]
mod audio_stub;
mod audio_verify;
mod audio_player;
mod color;
mod controls;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
mod decode;
// 可选 FFmpeg 解码后端：默认关闭，Windows 提供真机路径，其它平台保留编译占位。
#[cfg(all(feature = "ffmpeg", target_os = "windows"))]
mod ffmpeg_backend;
#[cfg(all(feature = "ffmpeg", not(target_os = "windows")))]
#[path = "ffmpeg_backend_stub.rs"]
mod ffmpeg_backend;
// 可选 GStreamer 解码后端：默认关闭，Windows 提供真机路径，其它平台保留编译占位。
mod fit;
#[cfg(all(feature = "gstreamer", target_os = "windows"))]
mod gst_backend;
#[cfg(all(feature = "gstreamer", not(target_os = "windows")))]
#[path = "gst_backend_stub.rs"]
mod gst_backend;
mod media;
mod platform_support;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod ruzora_linux;
#[cfg(target_os = "windows")]
mod ruzora_source;
mod shortcuts;
mod transport_player;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod wgpu_uploader;

pub use audio_verify::{AudioDecodeReport, verify_bytes, verify_file};
pub use audio_player::AudioFilePlayer;
#[cfg(feature = "ffmpeg")]
pub use ffmpeg_backend::FfmpegPlayer;
#[cfg(feature = "gstreamer")]
pub use gst_backend::GstPlayer;
pub use media::{
    Chapter, CoverArt, MediaMetadata, MediaTrackInfo, MediaTracks, Playlist, PlaylistAction,
    PlaylistItem, RepeatMode, TrackKind, playlist_from_paths, playlist_item, probe_metadata,
    probe_metadata_bytes, probe_tracks,
};
pub use platform_support::{PlatformSupport, SupportLevel, platform_support};

/// 音频引擎按平台/feature 选择真实实现或存根；播放器接线对两者一致。
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
// audio_engine 仅被 Linux/Android 共用模块 ruzora_linux.rs 引用；Windows 下该模块不编译，
// 故此处 alias 在 Windows clippy 下会被判为未使用，属预期，保留供跨平台接线一致。
#[allow(unused_imports)]
use audio as audio_engine;
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
))]
pub use audio::AudioOutputDevice;
#[cfg(not(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
)))]
#[allow(unused_imports)]
use audio_stub as audio_engine;
#[cfg(not(any(
    target_os = "windows",
    target_os = "android",
    all(target_os = "linux", feature = "linux-audio")
)))]
pub use audio_stub::AudioOutputDevice;
pub use controls::{Controls, Transport, VideoControls, video_controls};
pub use fit::fit_size;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use ruzora_linux::RuzoraPlayer;
/// 音视频同步时钟复用 `ruzora-playback`（不单独新建 crate）；本仓统一从根模块导出，
/// 供多视频 / 消费方直接使用同一套主时钟与校正口径。
pub use ruzora_playback::{
    DEFAULT_MAX_CORRECTION_SECS, DEFAULT_SYNC_DEADBAND_SECS, SyncClock, SyncConfig, SyncCorrector,
    SyncMaster,
};
#[cfg(target_os = "windows")]
pub use ruzora_source::RuzoraPlayer;
pub use transport_player::{Clock, TransportPlayer, av_sync_delta_secs, rebase_to_master};

use shortcuts::{
    SEEK_STEP, ShortcutAction, VOLUME_STEP, seek_target, shortcut_for, volume_after_delta,
};

/// 从 player 实体读一帧的闭包，连同该帧的归还闭包。
///
/// 归还闭包在 paint 期随帧一起取出，交给 `release_surface_after_present` 隔一帧执行；
/// 提取成别名，避免元素状态类型过于复杂。
type FrameReader =
    Box<dyn FnMut(&mut dyn Any, &mut App) -> Option<(SurfaceSource, Option<FrameRelease>)>>;

/// 已绑定播放器实体的键盘快捷键回调：元素只需在聚焦时把事件转交出去。
type ShortcutHandler = Box<dyn Fn(&KeyDownEvent, &mut Window, &mut App)>;

/// 视频的播放器一侧，适用于活在实体里的播放器。
///
/// [`Video::player`] 接受一个类型实现此 trait 的 [`Entity`]，于是视图对播放器
/// 是泛型的，而非绑定某个具体解码器：应用构建它平台所提供的播放器，放进实体，
/// 视图从中读当前帧。
///
/// 每个 [`SurfaceProducer`] 免费获得 `Player` 实现，下面的 transport 全是可选的——
/// 没有 transport 的生产者等于「一直在播」，没有位置可报、也没有 seek。真实播放器
/// 只需覆写它能回答的方法；surface seam 本身保持只谈 surface。
///
/// 这是解码后端的公共接缝：ruzora、可选 feature `ffmpeg` 的 FfmpegPlayer、可选 feature
/// `gstreamer` 的 GstPlayer 与将来的 VideoToolbox / VA-API 后端都实现它，再由
/// [`Video::player`] 接入；视图和控制条不依赖具体解码器。
/// 帧归还闭包：交给主仓 `Window::release_surface_after_present`，隔一个呈现周期执行。
type FrameRelease = Box<dyn FnOnce() + 'static>;

pub trait Player: 'static {
    /// 本帧要合成的 surface，或 `None` 表示继续显示上一帧。
    fn surface(&mut self) -> Option<SurfaceSource>;

    /// 绘制阶段能借到窗口渲染设备时的取帧入口。
    ///
    /// 默认退回 [`Self::surface`]；需要在宿主设备上建纹理的生产者覆写本方法，
    /// 避免自建设备带来的跨适配器共享限制。
    fn surface_with_device(&mut self, _device: &mut dyn Any) -> Option<SurfaceSource> {
        self.surface()
    }

    /// 取走本帧 surface 对应的归还闭包（若生产者用了帧池租约）。
    ///
    /// `BorrowedDeviceFrame::paint` 在 `paint_surface` 后调用它，把闭包挂到主仓的
    /// 呈现后归还队列——保证 GPU 不再采样该帧后槽位才被复用。默认 `None`：
    /// 不用帧池的生产者（如普通 `SurfaceProducer`）无需实现。
    fn take_release(&mut self) -> Option<FrameRelease> {
        None
    }

    /// 播放是否在进行。没有 transport 的播放器永远在播。
    fn is_playing(&self) -> bool {
        true
    }

    /// 开始播放。
    fn play(&mut self) {}

    /// 暂停，保留当前帧。
    fn pause(&mut self) {}

    /// 暂停则播，播放则停。
    fn toggle(&mut self) {
        if self.is_playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    /// 播放位置，由流自己报告。没有位置的播放器返回零。
    fn position(&self) -> Duration {
        Duration::ZERO
    }

    /// 当前时刻应显示的字幕文本；没有字幕时返回 `None`。
    ///
    /// 只读查询：实现者不得在此推进字幕游标，因为视图每帧都会调用。
    fn subtitle_text(&self) -> Option<String> {
        None
    }

    /// 流的总长（当它知道时）。直播或无法获知长度的循环流返回 `None`。
    fn duration(&self) -> Option<Duration> {
        None
    }

    /// [`seek`](Player::seek) 是否会生效。播放器必须显式开启。
    fn is_seekable(&self) -> bool {
        false
    }

    /// 移到 `to`。除非 [`is_seekable`](Player::is_seekable) 为真，否则是空操作。
    fn seek(&mut self, _to: Duration) {}

    /// 音量，`0.0..=1.0`。没有音频的播放器返回 1.0。
    fn volume(&self) -> f32 {
        1.0
    }

    /// 设置音量，由播放器钳制到 `0.0..=1.0`；没有音频的播放器可忽略。
    fn set_volume(&mut self, _volume: f32) {}

    /// 是否静音。
    fn is_muted(&self) -> bool {
        false
    }

    /// 设置静音。
    fn set_muted(&mut self, _muted: bool) {}

    /// 切换字幕显示（不支持字幕的播放器忽略）。
    fn toggle_subtitles(&mut self) {}

    /// 切到下一条字幕轨（不支持字幕的播放器忽略）。
    fn next_subtitle_track(&mut self) {}

    /// 切到下一条音轨（不支持多音轨的播放器忽略）。
    fn next_audio_track(&mut self) {}

    /// 播放倍率，`1.0` 为正常速度。
    fn playback_rate(&self) -> f32 {
        1.0
    }

    /// 设置播放倍率（正数）。不支持变速的播放器可忽略。
    fn set_playback_rate(&mut self, _rate: f32) {}

    /// 控制条滑轨上开始拖动。可暂停的播放器应在此停住，避免底层播放与拖动打架。
    fn scrub_started(&mut self) {}

    /// 拖动结束。在 [`scrub_started`](Player::scrub_started) 时暂停的播放器在此恢复。
    fn scrub_ended(&mut self) {}

    /// 是否正在拖动——介于 [`scrub_started`](Player::scrub_started) 与
    /// [`scrub_ended`](Player::scrub_ended) 之间。滑轨用它忽略自己未发起的拖拽。
    fn scrubbing(&self) -> bool {
        false
    }
}

impl<T: SurfaceProducer + 'static> Player for T {
    fn surface(&mut self) -> Option<SurfaceSource> {
        self.next_frame()
    }
}

/// 视频视图：播放器的当前帧，每帧合成。
///
/// 由 [`video`] 构造，用 [`player`](Video::player) 或 [`producer`](Video::producer) 喂帧。
pub struct Video {
    frames: Frames,
    identity: Option<EntityId>,
    /// 视图自有形状在元素状态里用的 key，默认是 `video()` 的调用点。
    id: rgpui::ElementId,
    /// 有 player 实体时用于构造默认控制条。
    default_controls: Option<Box<dyn Fn() -> AnyElement>>,
    /// 有 player 实体时每帧读取当前字幕文本。
    subtitle: Option<SubtitleReader>,
    /// 有 player 实体时处理键盘快捷键。
    shortcut: Option<ShortcutHandler>,
    /// 是否在画面聚焦时接管视频快捷键，默认开启。
    keyboard_shortcuts: bool,
    /// 自由放置的覆盖层，来自 [`Video::overlay`]。优先于 [`controls`](Video::controls)。
    overlay: Option<AnyElement>,
    /// 控制条模式，来自 [`Video::controls`]。
    controls: Option<Controls>,
    object_fit: ObjectFit,
    style: StyleRefinement,
}

/// 每帧从 player 实体读取当前字幕文本。
type SubtitleReader = Box<dyn Fn(&mut App) -> Option<String>>;

/// 交给帧元素的来源：普通 surface，或必须在 paint 期借设备取帧的播放器。
enum FrameSource {
    None,
    Surface(SurfaceSource),
    External(FrameReader),
}

/// 视频帧从哪来，因此状态也存哪。
enum Frames {
    /// 还没有帧：尚未告知读取来源的 `video()`。
    None,
    /// 帧来自外部 player 实体，每帧读取。实体持有解码器及其状态。
    External(FrameReader),
    /// 帧来自视图自有的生产者：首帧构造一次，之后存在元素状态里。
    Owned(Box<dyn FnOnce() -> Box<dyn SurfaceProducer>>),
    /// 帧来自平台解码器：路径在元素状态里惰性打开，之后复用同一个播放器实体。
    Source(PathBuf),
    /// 帧来自网络 HLS URI。
    SourceUri(String),
}

/// 开始一个视频。用 [`source`](Video::source)、[`player`](Video::player) 或
/// [`producer`](Video::producer) 喂帧，用 [`controls`](Video::controls) 加控制条。
///
/// 调用点为视图命名：视图自有的形状以调用点为 key 保存生产者，因此同一位置每帧
/// 渲染的 `video()` 能跨帧保住它的生产者。屏幕上每个视频都应各有调用点。
#[track_caller]
pub fn video() -> Video {
    Video {
        frames: Frames::None,
        identity: None,
        id: rgpui::ElementId::CodeLocation(*core::panic::Location::caller()),
        default_controls: None,
        subtitle: None,
        shortcut: None,
        keyboard_shortcuts: true,
        overlay: None,
        controls: None,
        object_fit: ObjectFit::Contain,
        style: StyleRefinement::default(),
    }
}

/// 把一个 player 实体拆成帧读取闭包与默认控制条构造器。
///
/// 读取发生在 paint 期（`BorrowedDeviceFrame`），因此 Windows 同设备纹理能拿到借出的
/// 渲染设备；默认控制条读的是同一个实体，play/pause/seek 立即反映到画面。
fn player_parts<P: Player>(
    player: Entity<P>,
) -> (FrameReader, Box<dyn Fn() -> AnyElement>, SubtitleReader) {
    let read: FrameReader = {
        let player = player.clone();
        Box::new(move |device: &mut dyn Any, cx: &mut App| {
            player.update(cx, |player, _| {
                let source = player.surface_with_device(device)?;
                // 归还闭包随帧一起取走；只有真正产出新帧时才有（沿用缓存时为 None）。
                let release = player.take_release();
                Some((source, release))
            })
        })
    };
    let controls: Box<dyn Fn() -> AnyElement> = {
        let player = player.clone();
        Box::new(move || video_controls(player.clone()).into_any_element())
    };
    let subtitle: SubtitleReader = Box::new(move |cx: &mut App| player.read(cx).subtitle_text());
    (read, controls, subtitle)
}

/// 把一个 transport 动作写到 player 上；全屏属于窗口动作，由调用方处理。
fn apply_transport_shortcut<P: Player>(player: &mut P, action: ShortcutAction) {
    match action {
        ShortcutAction::TogglePlay => player.toggle(),
        ShortcutAction::SeekBackward | ShortcutAction::SeekForward => {
            if !player.is_seekable() {
                return;
            }
            let delta = if action == ShortcutAction::SeekForward {
                SEEK_STEP.as_secs_f64()
            } else {
                -SEEK_STEP.as_secs_f64()
            };
            let target = seek_target(player.position(), player.duration(), delta);
            player.seek(target);
        }
        ShortcutAction::VolumeUp | ShortcutAction::VolumeDown => {
            let delta = if action == ShortcutAction::VolumeUp {
                VOLUME_STEP
            } else {
                -VOLUME_STEP
            };
            let volume = volume_after_delta(player.volume(), delta);
            player.set_volume(volume);
            if delta > 0.0 {
                player.set_muted(false);
            } else if volume <= 0.0 {
                player.set_muted(true);
            }
        }
        ShortcutAction::ToggleMute => {
            let muted = !player.is_muted();
            player.set_muted(muted);
        }
        ShortcutAction::ToggleSubtitles => player.toggle_subtitles(),
        ShortcutAction::NextSubtitleTrack => player.next_subtitle_track(),
        ShortcutAction::NextAudioTrack => player.next_audio_track(),
        ShortcutAction::ToggleFullscreen => {}
    }
}

/// 把 player 实体的 transport 动作绑成键盘回调。
///
/// 事件已由 `shortcut_for` 过滤；这里只做无头逻辑调用，最后停止冒泡，
/// 避免空格同时触发页面滚动或宿主的其他按键处理。
fn shortcut_handler<P: Player>(player: Entity<P>) -> ShortcutHandler {
    Box::new(move |event, window, cx| {
        let Some(action) = shortcut_for(event) else {
            return;
        };
        if action == ShortcutAction::ToggleFullscreen {
            window.toggle_fullscreen();
            window.refresh();
        } else {
            player.update(cx, |player, cx| {
                apply_transport_shortcut(player, action);
                cx.notify();
            });
        }
        cx.stop_propagation();
    })
}

impl Video {
    /// 从路径打开平台解码器，懒创建播放器实体。
    ///
    /// 这是 `video().player(RuzoraPlayer::open(...)...)` 的语法糖：播放器实体存在
    /// 调用点对应的元素状态里，同一位置每帧重建的 `video()` 会复用它；默认控制条
    /// 读同一个实体。打开失败时只显示空画面，不 panic。
    ///
    /// 本方法专指 ruzora 后端；其它解码后端实现 [`Player`] 后请显式传给
    /// [`Video::player`]，不要在这里按 feature 隐式切换。
    ///
    /// 未接通内建解码器的平台（macOS / Android 等）上本方法降级为空画面，
    /// 不会编译失败也不会 panic。先用 [`platform_support()`] 判断，再决定是否
    /// 改用 [`Video::player`] / [`Video::producer`] 自带帧来源。
    pub fn source(mut self, path: impl AsRef<Path>) -> Self {
        self.frames = Frames::Source(path.as_ref().to_path_buf());
        self
    }

    /// 从网络 URI（HLS）打开播放器，懒创建规则与 [`source`](Self::source) 相同。
    ///
    /// 需要 ruzora 启用 `http` feature。
    pub fn source_uri(mut self, uri: impl Into<String>) -> Self {
        self.frames = Frames::SourceUri(uri.into());
        self
    }

    /// 从外部 player 实体读帧。
    ///
    /// 实体持有播放器及其状态；视图携带实体 id，因此 notify 该实体会重绘视图，
    /// 默认控制条也读同一个实体。
    pub fn player<P: Player>(mut self, player: Entity<P>) -> Self {
        self.identity = Some(player.entity_id());
        let (read, controls, subtitle) = player_parts(player.clone());
        self.frames = Frames::External(read);
        self.default_controls = Some(controls);
        self.subtitle = Some(subtitle);
        self.shortcut = Some(shortcut_handler(player));
        self
    }

    /// 视图自有生产者：`open` 在首帧构造一次，之后存在调用点 key 的元素状态里。
    ///
    /// 元素树每帧重建，所以 `open` 每帧都被*调用*但只用一次：在这里打开的解码器
    /// 能跨帧存活。这个形状背后没有实体，默认控制条无可读对象；需要控制条时用
    /// [`player`](Video::player)。
    pub fn producer(mut self, open: impl FnOnce() -> Box<dyn SurfaceProducer> + 'static) -> Self {
        self.frames = Frames::Owned(Box::new(open));
        self
    }

    /// 在画面上画 `controls`，钉在底边——HTML5 的位置。
    ///
    /// `true` 画默认条，`false` 不画，任意 element（[`video_controls(player)`] 或你自己的）
    /// 顶替它。最后一种正是控制条可替换的含义：默认条只是众多 element 中的一个。
    pub fn controls(mut self, controls: impl Into<Controls>) -> Self {
        self.controls = Some(controls.into());
        self
    }

    /// 画面聚焦时是否接管视频快捷键，默认开启。
    ///
    /// 空格播放/暂停、左右 5 秒 seek、上下 10% 音量、`m` 静音、`c` 字幕开关、
    /// `Shift+C` 下一条字幕轨、`a` 下一条音轨、`f` 全屏。
    /// 应用自己占用这些键时传 `false`，控制条按钮仍可照常用。
    pub fn keyboard_shortcuts(mut self, enabled: bool) -> Self {
        self.keyboard_shortcuts = enabled;
        self
    }

    /// 在画面上画 `overlay`，填满其边界——自由放置，用于任何非底部条的覆盖物。
    /// 优先于 [`controls`](Video::controls)。
    pub fn overlay(mut self, overlay: impl IntoElement) -> Self {
        self.overlay = Some(overlay.into_any_element());
        self
    }

    /// 设置帧如何适配视图边界。与图片用同一套 [`ObjectFit`] 模式。
    /// 默认 [`ObjectFit::Contain`] 在保持宽高比的同时把帧装进边界。
    pub fn object_fit(mut self, object_fit: ObjectFit) -> Self {
        self.object_fit = object_fit;
        self
    }
}

impl Styled for Video {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl IntoElement for Video {
    type Element = ViewElement<Video>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

impl View for Video {
    fn entity_id(&self) -> Option<EntityId> {
        self.identity
    }

    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Video {
            frames,
            identity: _,
            id,
            default_controls,
            subtitle,
            shortcut,
            keyboard_shortcuts,
            overlay,
            controls,
            object_fit,
            style,
        } = self;

        let (source, default_bar, subtitle, shortcut) = match frames {
            Frames::None => (FrameSource::None, None, None, shortcut),
            Frames::External(read) => (
                FrameSource::External(read),
                default_controls.map(|build| build()),
                subtitle,
                shortcut,
            ),
            Frames::Owned(open) => match owned_source(window, id.clone(), open) {
                Some(source) => (FrameSource::Surface(source), None, None, None),
                None => (FrameSource::None, None, None, None),
            },
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
            Frames::Source(path) => {
                let key = format!("path:{}", path.display());
                match source_player(window, id.clone(), key, || RuzoraPlayer::open(&path), cx) {
                    Some(player) => player_source_parts(player),
                    None => (FrameSource::None, None, None, None),
                }
            }
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
            Frames::SourceUri(uri) => {
                let key = format!("uri:{uri}");
                match source_player(window, id.clone(), key, || RuzoraPlayer::open_uri(&uri), cx) {
                    Some(player) => player_source_parts(player),
                    None => (FrameSource::None, None, None, None),
                }
            }
            // 未接通内建解码器的平台（如 macOS）：source() 降级为空画面而非编译失败。
            // 调用方先用 platform_support() 预判，改用 player()/producer() 自带帧来源。
            #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
            Frames::Source(_) => (FrameSource::None, None, None, None),
            #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
            Frames::SourceUri(_) => (FrameSource::None, None, None, None),
        };

        let overlay = match overlay {
            Some(overlay) => Some(fill(overlay)),
            None => match controls {
                Some(Controls::None) | None => None,
                Some(Controls::Custom(element)) => Some(pin(element)),
                Some(Controls::Default) => default_bar.map(pin),
            },
        };

        // 字幕每帧从 player 实体只读查询；空文本不占覆盖层。
        let subtitle = subtitle
            .and_then(|read| read(cx))
            .filter(|text| !text.is_empty())
            .map(subtitle_layer);

        // 焦点句柄按调用点跨帧保存：同一位置每帧重建的 video() 共享一个可聚焦元素。
        let focus = if keyboard_shortcuts && shortcut.is_some() {
            Some(video_focus(window, cx, id.clone()))
        } else {
            None
        };

        if focus.is_none() && overlay.is_none() && subtitle.is_none() {
            return frame_element(source, object_fit, Some(style));
        }

        // 焦点绑在画面上而非整个容器：控制条按钮各自保留焦点，按 Space 不会
        // 同时触发按钮点击和视频快捷键。
        let frame = frame_element(source, object_fit, None);
        let frame = match focus {
            Some(focus) => {
                let click_focus = focus.clone();
                let mut focusable = div().size_full().id(id).track_focus(&focus).on_mouse_down(
                    MouseButton::Left,
                    move |_, window, cx| {
                        window.focus(&click_focus, cx);
                    },
                );
                if let Some(shortcut) = shortcut {
                    focusable = focusable.on_key_down(shortcut);
                }
                focusable.child(frame).into_any_element()
            }
            None => frame,
        };

        let mut container = div().relative();
        *container.style() = style;
        container = container.child(frame);
        if let Some(subtitle) = subtitle {
            container = container.child(subtitle);
        }
        if let Some(overlay) = overlay {
            container = container.child(overlay);
        }
        container.into_any_element()
    }
}

/// 视频元素的焦点句柄：存在调用点对应的元素状态里，跨帧复用。
///
/// 键盘事件只会派发给聚焦路径上的元素；把句柄绑到画面（而非控制条）后，
/// 点击画面或 Tab 到画面即可用快捷键，不会与控制条按钮抢按键。
fn video_focus(window: &mut Window, cx: &mut App, id: rgpui::ElementId) -> FocusHandle {
    window.with_global_id(id, |global_id, window| {
        window.with_element_state::<FocusHandle, _>(global_id, |state, _window| match state {
            Some(focus) => (focus.clone(), focus),
            None => {
                // 让画面本身成为 Tab 停靠点，键盘用户不点鼠标也能用快捷键。
                let focus = cx.focus_handle().tab_stop(true);
                (focus.clone(), focus)
            }
        })
    })
}

/// 填满容器的覆盖层：自由放置。
fn fill(overlay: AnyElement) -> AnyElement {
    div()
        .absolute()
        .size_full()
        .child(overlay)
        .into_any_element()
}

/// 字幕层：底边居中、抬到控制条上方，半透明底保证文字在画面上可读。
fn subtitle_layer(text: String) -> AnyElement {
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .w_full()
        .pb(px(56.0))
        .px_4()
        .flex()
        .justify_center()
        .child(
            div()
                .px_2()
                .py_1()
                .bg(rgba(0x00000080))
                .text_color(rgb(0xffffff))
                .text_lg()
                .child(text),
        )
        .into_any_element()
}

/// 钉在容器底边的覆盖层：HTML5 条所在处。条自身的半透明背景保证文字在画面上可读。
fn pin(overlay: AnyElement) -> AnyElement {
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .w_full()
        .child(overlay)
        .into_any_element()
}

/// 绘制阶段才取帧的 surface 元素。
///
/// Windows 上同设备纹理必须在 `Window::with_render_device` 回调里创建，
/// 因此不能像普通 `surface()` 那样在 render 阶段取帧。播放器自身缓存上一帧，
/// 这里拿到 `None` 时不画，画面自然沿用上一帧。
struct BorrowedDeviceFrame {
    reader: FrameReader,
    /// 与 `FrameSource::Surface` 分支一致：帧按物理像素采样，必须走同一套
    /// `ObjectFit` 几何才能保持宽高比（默认 `Contain` 留黑边而非拉伸）。
    object_fit: ObjectFit,
    style: StyleRefinement,
}

impl rgpui::Element for BorrowedDeviceFrame {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<rgpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&rgpui::GlobalElementId>,
        _: Option<&rgpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (rgpui::LayoutId, Self::RequestLayoutState) {
        let mut style = rgpui::Style::default();
        style.refine(&self.style);
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&rgpui::GlobalElementId>,
        _: Option<&rgpui::InspectorElementId>,
        _: rgpui::Bounds<rgpui::Pixels>,
        _: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _: Option<&rgpui::GlobalElementId>,
        _: Option<&rgpui::InspectorElementId>,
        bounds: rgpui::Bounds<rgpui::Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut framed = None;
        let _ = window.with_render_device(&mut |device| {
            framed = (self.reader)(device, cx);
        });
        if let Some((source, release)) = framed {
            // 与 `surface()` 元素一样用帧的物理尺寸算适配矩形。此前这里直接把
            // 帧铺满元素边界，source() 路径默认承诺的 Contain 被丢掉，横屏视频
            // 在竖屏（Android）上被拉扁。拿不到尺寸时退回原边界，保持旧行为。
            let fitted = fitted_surface_bounds(bounds, source.physical_size(), &self.object_fit);
            window.paint_surface(fitted, source);
            // 帧已提交给渲染器：把归还闭包挂到主仓的隔一帧归还队列，
            // 保证 GPU 不再采样该纹理后，帧池槽位才被复用。
            if let Some(release) = release {
                window.release_surface_after_present(release);
            }
        }
    }
}

impl IntoElement for BorrowedDeviceFrame {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

/// 按帧的物理尺寸把绘制矩形适配进元素边界；拿不到尺寸时退回原边界。
///
/// `FrameSource::External` 不能像 `FrameSource::Surface` 那样把 `ObjectFit` 交给
/// 主仓的 `surface()` 元素（帧必须在 paint 期借设备取），所以这里用与主仓同一套
/// `ObjectFit::get_bounds` 几何，保证两条路径的宽高比行为一致。
fn fitted_surface_bounds(
    bounds: rgpui::Bounds<rgpui::Pixels>,
    physical: Option<rgpui::Size<rgpui::DevicePixels>>,
    object_fit: &ObjectFit,
) -> rgpui::Bounds<rgpui::Pixels> {
    physical
        .map(|size| object_fit.get_bounds(bounds, size))
        .unwrap_or(bounds)
}

impl Styled for BorrowedDeviceFrame {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

/// 帧本身：有 surface 就画 surface，没有就画同款样式的空盒子，占住布局位置。
fn frame_element(
    source: FrameSource,
    object_fit: ObjectFit,
    style: Option<StyleRefinement>,
) -> AnyElement {
    match source {
        FrameSource::Surface(source) => sized(surface(source).object_fit(object_fit), style),
        FrameSource::External(reader) => {
            let mut element = BorrowedDeviceFrame {
                reader,
                object_fit,
                style: StyleRefinement::default(),
            };
            let element = if let Some(style) = style {
                *element.style() = style;
                element
            } else {
                element.size_full()
            };
            element.into_any_element()
        }
        FrameSource::None => sized(div(), style),
    }
}

/// 应用 `style` 到 `element`，没有样式时拉伸填满容器。
fn sized<E: Styled + IntoElement>(element: E, style: Option<StyleRefinement>) -> AnyElement {
    match style {
        Some(style) => {
            let mut element = element;
            *element.style() = style;
            element.into_any_element()
        }
        None => element.size_full().into_any_element(),
    }
}

/// 视图自有生产者的帧：首帧打开，之后留在元素状态里。
fn owned_source(
    window: &mut Window,
    id: rgpui::ElementId,
    open: Box<dyn FnOnce() -> Box<dyn SurfaceProducer>>,
) -> Option<SurfaceSource> {
    let mut open = Some(open);
    window.with_global_id(id, |global_id, window| {
        window.with_element_state::<Box<dyn SurfaceProducer>, _>(global_id, |state, _window| {
            let mut producer = match state {
                Some(producer) => producer,
                None => match open.take() {
                    Some(build) => build(),
                    None => return (None, Box::new(EmptyProducer) as Box<dyn SurfaceProducer>),
                },
            };
            let source = producer.next_frame();
            (source, producer)
        })
    })
}

/// `video().source(...)` / `source_uri(...)` 的元素状态：记住来源键与播放器实体。
///
/// 同一来源复用同一个实体（解码器、上传器、时钟都跨帧存活）；来源变化时重开。
/// 打开失败也记住键与 `None`，避免每帧重试 IO，画面保持空盒子。
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
struct SourceState {
    /// 来源键（`path:...` 或 `uri:...`）
    key: String,
    player: Option<Entity<RuzoraPlayer>>,
}

/// `video().source(...)` 的播放器实体：以调用点为 key 惰性打开一次，之后复用。
///
/// 播放器实体必须持有解码器、上传器和时钟，因此不能像 `producer()` 那样只存一个
/// `Box<dyn SurfaceProducer>`。这里把实体放进元素状态；默认控制条与帧读取共享它。
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
fn source_player(
    window: &mut Window,
    id: rgpui::ElementId,
    key: String,
    open: impl FnOnce() -> Result<RuzoraPlayer, String>,
    cx: &mut App,
) -> Option<Entity<RuzoraPlayer>> {
    window.with_global_id(id, move |global_id, window| {
        window.with_element_state::<SourceState, _>(global_id, move |state, _window| {
            let state = match state {
                Some(state) if state.key == key => state,
                _ => {
                    let player = open().ok().map(|mut player| {
                        // 语法糖没有调用点可以显式 play()：打开即播放，控制条随后可暂停。
                        player.play();
                        cx.new(|cx| {
                            player.start_heartbeat(cx);
                            player
                        })
                    });
                    SourceState { key, player }
                }
            };
            (state.player.clone(), state)
        })
    })
}

/// 由播放器实体构造帧来源、控制条、字幕读取器与快捷键处理。
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
type PlayerSourceParts = (
    FrameSource,
    Option<AnyElement>,
    Option<SubtitleReader>,
    Option<ShortcutHandler>,
);

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "android"))]
fn player_source_parts(player: Entity<RuzoraPlayer>) -> PlayerSourceParts {
    let (read, controls, subtitle) = player_parts(player.clone());
    (
        FrameSource::External(read),
        Some(controls()),
        Some(subtitle),
        Some(shortcut_handler(player)),
    )
}

/// 兜底生产者：`open` 已耗尽但仍被要求构造时的空帧来源。正常路径不会走到这里。
struct EmptyProducer;

impl SurfaceProducer for EmptyProducer {
    fn next_frame(&mut self) -> Option<SurfaceSource> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Player, ShortcutAction, SurfaceProducer, apply_transport_shortcut, fitted_surface_bounds,
        video,
    };
    use rgpui::{
        AnyWindowHandle, AppContext as _, Context, DevicePixels, Entity, InputEvent, IntoElement,
        KeyDownEvent, Keystroke, ObjectFit, ParentElement, Render, Size, Styled, SurfaceSource,
        TestAppContext, Window, div, point, px, size,
    };
    use std::time::Duration;

    struct Nothing;

    impl SurfaceProducer for Nothing {
        fn next_frame(&mut self) -> Option<SurfaceSource> {
            None
        }
    }

    /// 横屏帧在竖屏边界里必须按 Contain 等比缩放并居中，而不是拉扁铺满。
    /// 这是 source() 路径曾经丢失 object_fit 的直接回归。
    #[test]
    fn borrowed_frame_contains_landscape_video_in_portrait_bounds() {
        let bounds = rgpui::Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(400.0), px(800.0)),
        };
        let physical: Size<DevicePixels> = Size::new(DevicePixels(1920), DevicePixels(1080));

        let fitted = fitted_surface_bounds(bounds, Some(physical), &ObjectFit::Contain);
        // 16:9 装进 1:2：按宽度 400 缩放，高度 225，垂直居中。
        assert_eq!(fitted.size, size(px(400.0), px(225.0)));
        assert_eq!(fitted.origin.y, px(287.5));
    }

    /// 拿不到帧尺寸时退回原边界，保持旧行为不引入 NaN 或零尺寸。
    #[test]
    fn borrowed_frame_without_physical_size_falls_back_to_bounds() {
        let bounds = rgpui::Bounds {
            origin: point(px(10.0), px(20.0)),
            size: size(px(300.0), px(200.0)),
        };
        assert_eq!(
            fitted_surface_bounds(bounds, None, &ObjectFit::Contain),
            bounds
        );
    }

    #[test]
    fn every_producer_is_a_player_with_default_transport() {
        let mut producer = Nothing;
        assert!(producer.surface().is_none());
        assert!(producer.is_playing());
        assert_eq!(producer.position(), std::time::Duration::ZERO);
        assert!(producer.duration().is_none());
        assert!(!producer.is_seekable());
        assert!(!producer.scrubbing());
    }

    #[test]
    fn default_toggle_flips_playing_state() {
        // 一个自带 transport 的播放器：不实现 SurfaceProducer，避免与 blanket impl 冲突。
        struct Toggle {
            playing: bool,
        }
        impl Player for Toggle {
            fn surface(&mut self) -> Option<SurfaceSource> {
                None
            }
            fn is_playing(&self) -> bool {
                self.playing
            }
            fn play(&mut self) {
                self.playing = true;
            }
            fn pause(&mut self) {
                self.playing = false;
            }
        }
        let mut p = Toggle { playing: false };
        p.toggle();
        assert!(p.is_playing());
        p.toggle();
        assert!(!p.is_playing());
    }

    /// 快捷键动作在无头播放器上的效果：状态与边界都由纯逻辑负责。
    #[derive(Default)]
    struct FakePlayer {
        playing: bool,
        position: Duration,
        duration: Option<Duration>,
        volume: f32,
        muted: bool,
    }

    impl Player for FakePlayer {
        fn surface(&mut self) -> Option<SurfaceSource> {
            None
        }
        fn is_playing(&self) -> bool {
            self.playing
        }
        fn play(&mut self) {
            self.playing = true;
        }
        fn pause(&mut self) {
            self.playing = false;
        }
        fn position(&self) -> Duration {
            self.position
        }
        fn duration(&self) -> Option<Duration> {
            self.duration
        }
        fn is_seekable(&self) -> bool {
            self.duration.is_some()
        }
        fn seek(&mut self, to: Duration) {
            self.position = to;
        }
        fn volume(&self) -> f32 {
            self.volume
        }
        fn set_volume(&mut self, volume: f32) {
            self.volume = volume;
        }
        fn is_muted(&self) -> bool {
            self.muted
        }
        fn set_muted(&mut self, muted: bool) {
            self.muted = muted;
        }
    }

    #[test]
    fn shortcuts_toggle_play_and_seek_within_bounds() {
        let mut player = FakePlayer {
            position: Duration::from_secs(28),
            duration: Some(Duration::from_secs(30)),
            ..Default::default()
        };
        apply_transport_shortcut(&mut player, ShortcutAction::TogglePlay);
        assert!(player.is_playing());
        apply_transport_shortcut(&mut player, ShortcutAction::SeekForward);
        assert_eq!(player.position(), Duration::from_secs(30));
        apply_transport_shortcut(&mut player, ShortcutAction::SeekBackward);
        assert_eq!(player.position(), Duration::from_secs(25));
    }

    #[test]
    fn shortcuts_change_volume_and_mute() {
        let mut player = FakePlayer {
            volume: 0.05,
            muted: true,
            ..Default::default()
        };
        apply_transport_shortcut(&mut player, ShortcutAction::VolumeDown);
        assert_eq!(player.volume(), 0.0);
        assert!(player.is_muted());
        apply_transport_shortcut(&mut player, ShortcutAction::VolumeUp);
        assert_eq!(player.volume(), 0.1);
        assert!(!player.is_muted());
        apply_transport_shortcut(&mut player, ShortcutAction::ToggleMute);
        assert!(player.is_muted());
    }

    #[test]
    fn keyboard_shortcuts_can_be_turned_off() {
        assert!(video().keyboard_shortcuts);
        assert!(!video().keyboard_shortcuts(false).keyboard_shortcuts);
    }

    /// `source()` / `source_uri()` 只记录来源，播放器实体等到 render 期才惰性创建。
    #[test]
    fn source_records_location_for_lazy_player_creation() {
        let video = super::video().source("movie.mp4");
        assert!(matches!(
            video.frames,
            super::Frames::Source(ref path)
                if path == std::path::Path::new("movie.mp4")
        ));
        let video = super::video().source_uri("https://example.com/index.m3u8");
        assert!(matches!(
            video.frames,
            super::Frames::SourceUri(ref uri)
                if uri == "https://example.com/index.m3u8"
        ));
    }

    /// 事件派发回归：画面聚焦后，按键真的会改到 player 实体。
    struct VideoHost {
        player: Entity<FakePlayer>,
    }

    impl Render for VideoHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(video().player(self.player.clone()).controls(false))
        }
    }

    fn dispatch_key(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
        let Ok(keystroke) = Keystroke::parse(key) else {
            return;
        };
        let event = KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: false,
        };
        let _ = cx.update_window(window, |_, window, cx| {
            window.dispatch_event(event.to_platform_input(), cx);
        });
    }

    #[test]
    fn focused_video_dispatches_shortcuts_to_player() {
        let mut cx = TestAppContext::single();
        let player = cx.update(|cx| {
            cx.new(|_| FakePlayer {
                duration: Some(Duration::from_secs(30)),
                ..Default::default()
            })
        });
        let window = cx.add_window({
            let player = player.clone();
            move |_, _| VideoHost { player }
        });
        let window: AnyWindowHandle = window.into();

        // 先绘制注册焦点句柄/按键监听，再把焦点移到画面（Tab 停靠点），随后重绘生效。
        let _ = cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
        });
        let _ = cx.update_window(window, |_, window, cx| {
            window.focus_next(cx);
        });
        cx.run_until_parked();
        let _ = cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
        });

        dispatch_key(&mut cx, window, "space");
        let playing = cx.update(|cx| player.read(cx).is_playing());
        assert!(playing, "Space 应切换播放状态");

        dispatch_key(&mut cx, window, "right");
        let position = cx.update(|cx| player.read(cx).position());
        assert_eq!(position, Duration::from_secs(5));
    }
}
