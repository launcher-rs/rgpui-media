//! ruplayer 主界面：参考主流桌面播放器（PotPlayer / VLC / mpv）的布局——
//! 顶部标题与文件操作、左侧播放列表、中间视频或音频封面、右侧媒体信息/章节/轨道、
//! 底部 transport 控制条；支持拖放文件、文件对话框与常用快捷键。

use std::path::{Path, PathBuf};
use std::time::Duration;

use rgpui::{
    AnyElement, App, AppContext, AsyncApp, ClickEvent, Context, Div, ElementId, Entity,
    ExternalPaths, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    Keystroke, MouseButton, MouseDownEvent, ObjectFit, ParentElement, PathPromptOptions, Render,
    Stateful, StatefulInteractiveElement, Styled, StyledImage, WeakEntity, Window, div, img, px,
    rgb,
};
use rgpui_video::{
    MediaMetadata, Player, Playlist, PlaylistAction, PlaylistItem, RepeatMode, RuzoraPlayer,
    probe_metadata, video, video_controls,
};

use crate::audio_player::AudioPlayer;

// 深色播放器配色：接近主流暗色媒体中心，减少画面干扰。
const BG: u32 = 0x0d0f14;
const PANEL: u32 = 0x151821;
const PANEL_ALT: u32 = 0x1b1f2a;
const BORDER: u32 = 0x262b38;
const TEXT: u32 = 0xe6e9ef;
const MUTED: u32 = 0x8b93a5;
const ACCENT: u32 = 0x5aa9ff;
const ACTIVE_ROW: u32 = 0x20334d;
const DANGER: u32 = 0xff8a80;

/// 当前正在播放的媒体形态。
enum MediaMode {
    Empty,
    Video(Entity<RuzoraPlayer>),
    Audio(Entity<AudioPlayer>),
}

/// 播放列表某一行渲染所需的数据快照。
struct PlaylistRow {
    index: usize,
    title: String,
    duration_secs: Option<f64>,
    active: bool,
}

pub struct PlayerApp {
    playlist: Playlist,
    /// 与 `playlist.items()` 平行的已知时长缓存（打开时才探测元数据，避免启动读全部文件）。
    durations: Vec<Option<f64>>,
    metadata: MediaMetadata,
    mode: MediaMode,
    volume: f32,
    muted: bool,
    rate: f32,
    show_playlist: bool,
    show_info: bool,
    error: Option<String>,
    cover_path: Option<PathBuf>,
    cover_seq: u64,
    end_handled: bool,
    heartbeat_started: bool,
    focus: FocusHandle,
}

impl PlayerApp {
    /// 从命令行路径构建应用；首个媒体自动打开，空参数进入欢迎页。
    pub fn new(paths: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let playlist = build_playlist(paths);
        let count = playlist.len();
        let mut app = Self {
            durations: vec![None; count],
            playlist,
            metadata: MediaMetadata::default(),
            mode: MediaMode::Empty,
            volume: 0.8,
            muted: false,
            rate: 1.0,
            show_playlist: true,
            show_info: true,
            error: None,
            cover_path: None,
            cover_seq: 0,
            end_handled: false,
            heartbeat_started: false,
            focus: cx.focus_handle(),
        };
        if count > 0 {
            app.open_index(0, cx);
        }
        app.start_heartbeat(cx);
        app
    }

    /// 100ms 心跳：驱动音频位置刷新、自然结束检测与列表自动切歌。
    fn start_heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.heartbeat_started {
            return;
        }
        self.heartbeat_started = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if this.update(cx, |app, cx| app.tick(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// 心跳回调：轮询音频实体与视频播放是否到达结尾，并同步错误状态。
    fn tick(&mut self, cx: &mut Context<Self>) {
        match &self.mode {
            MediaMode::Audio(player) => {
                let finished = player.update(cx, |player, cx| {
                    player.poll();
                    let finished = player.is_finished();
                    cx.notify();
                    finished
                });
                // 音频模式没有 RuzoraPlayer 心跳，靠这里通知外层重绘进度与时间码。
                cx.notify();
                if finished && !self.end_handled {
                    self.end_handled = true;
                    self.advance_after_end(cx);
                }
            }
            MediaMode::Video(player) => {
                let ended = {
                    let player = player.read(cx);
                    let position = player.position();
                    let duration = player.duration();
                    duration
                        .is_some_and(|duration| duration > Duration::ZERO && position >= duration)
                        && !player.is_playing()
                };
                if ended && !self.end_handled {
                    self.end_handled = true;
                    self.advance_after_end(cx);
                }
            }
            MediaMode::Empty => {}
        }
        if let MediaMode::Audio(player) = &self.mode
            && let Some(error) = player.read(cx).last_error()
            && self.error.as_deref() != Some(error.as_str())
        {
            self.error = Some(error);
            cx.notify();
        }
    }

    /// 片尾按播放列表状态机自动切歌 / 单曲重播 / 停止。
    fn advance_after_end(&mut self, cx: &mut Context<Self>) {
        let action = self.playlist.next_action();
        self.apply_action(action, cx);
    }

    /// 执行播放列表动作（Play / Replay / Stop）。
    fn apply_action(&mut self, action: PlaylistAction, cx: &mut Context<Self>) {
        match action {
            PlaylistAction::Play(index) => self.open_index(index, cx),
            PlaylistAction::Replay => {
                self.end_handled = false;
                self.replay_current(cx);
            }
            PlaylistAction::Stop => self.pause_current(cx),
        }
    }

    /// 单曲循环：回到起点并继续播放。
    fn replay_current(&mut self, cx: &mut Context<Self>) {
        match &self.mode {
            MediaMode::Video(player) => {
                player.update(cx, |player, cx| {
                    player.seek(Duration::ZERO);
                    player.play();
                    cx.notify();
                });
                cx.notify();
            }
            MediaMode::Audio(player) => {
                player.update(cx, |player, cx| {
                    player.seek(Duration::ZERO);
                    player.play();
                    cx.notify();
                });
                cx.notify();
            }
            MediaMode::Empty => {}
        }
    }

    /// 暂停当前媒体（若存在）。
    fn pause_current(&mut self, cx: &mut Context<Self>) {
        match &self.mode {
            MediaMode::Video(player) => {
                player.update(cx, |player, cx| {
                    player.pause();
                    cx.notify();
                });
                cx.notify();
            }
            MediaMode::Audio(player) => {
                player.update(cx, |player, cx| {
                    player.pause();
                    cx.notify();
                });
                cx.notify();
            }
            MediaMode::Empty => {}
        }
    }

    /// 选中并打开播放列表第 `index` 项。
    fn open_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.playlist.len() {
            return;
        }
        self.playlist.select(index);
        let Some(item) = self.playlist.items().get(index).cloned() else {
            return;
        };
        self.load_item(index, item, cx);
    }

    /// 打开一个播放列表条目：更新元数据 / 封面，按类型加载视频或音频播放器。
    fn load_item(&mut self, index: usize, item: PlaylistItem, cx: &mut Context<Self>) {
        self.pause_current(cx);
        self.mode = MediaMode::Empty;
        if let Some(old) = self.cover_path.take() {
            let _ = std::fs::remove_file(old);
        }

        let path = PathBuf::from(&item.location);
        let metadata = probe_metadata(&item.location).unwrap_or_default();
        let duration = metadata
            .duration_secs
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
            .or_else(|| {
                item.duration_secs()
                    .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
            });
        if index < self.durations.len() {
            self.durations[index] = duration.map(|duration| duration.as_secs_f64());
        }
        self.metadata = metadata;
        self.cover_path = write_cover(&self.metadata, &mut self.cover_seq);
        self.end_handled = false;
        self.error = None;

        let audio_only = is_audio_extension(&path);
        let mut opened = None;
        let mut errors = Vec::new();
        if !audio_only {
            match RuzoraPlayer::open(&item.location) {
                Ok(mut player) => {
                    player.set_volume(self.volume);
                    player.set_muted(self.muted);
                    player.set_playback_rate(self.rate);
                    let entity = cx.new(|cx| {
                        player.start_heartbeat(cx);
                        player
                    });
                    entity.update(cx, |player, cx| {
                        player.play();
                        cx.notify();
                    });
                    opened = Some(MediaMode::Video(entity));
                }
                Err(error) => errors.push(format!("视频打开失败: {error}")),
            }
        }
        if opened.is_none() {
            match AudioPlayer::open(&path, duration, self.volume, self.muted) {
                Ok(player) => opened = Some(MediaMode::Audio(cx.new(|_| player))),
                Err(error) => errors.push(format!("音频打开失败: {error}")),
            }
        }
        match opened {
            Some(mode) => self.mode = mode,
            None => self.error = Some(errors.join("；")),
        }
        cx.notify();
    }

    /// 切换播放/暂停；若当前处于片尾则同时重置结束标记。
    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        self.end_handled = false;
        match &self.mode {
            MediaMode::Video(player) => {
                player.update(cx, |player, cx| {
                    player.toggle();
                    cx.notify();
                });
                cx.notify();
            }
            MediaMode::Audio(player) => {
                player.update(cx, |player, cx| {
                    player.toggle();
                    cx.notify();
                });
                cx.notify();
            }
            MediaMode::Empty => {}
        }
    }

    /// 定位到绝对秒数。
    fn seek_to(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if !seconds.is_finite() {
            return;
        }
        self.end_handled = false;
        let target = Duration::from_secs_f64(seconds.max(0.0));
        match &self.mode {
            MediaMode::Video(player) => {
                player.update(cx, |player, cx| {
                    player.seek(target);
                    cx.notify();
                });
                cx.notify();
            }
            MediaMode::Audio(player) => {
                player.update(cx, |player, cx| {
                    player.seek(target);
                    cx.notify();
                });
                cx.notify();
            }
            MediaMode::Empty => {}
        }
    }

    /// 读取当前位置与总长（供键盘快进/快退使用）。
    fn transport_snapshot(&self, cx: &mut Context<Self>) -> (Duration, Option<Duration>) {
        match &self.mode {
            MediaMode::Video(player) => {
                let player = player.read(cx);
                (player.position(), player.duration())
            }
            MediaMode::Audio(player) => {
                let player = player.read(cx);
                (player.position(), player.duration())
            }
            MediaMode::Empty => (Duration::ZERO, None),
        }
    }

    /// 相对当前位置跳转 `delta_secs` 秒（自动钳到 `[0, duration]`）。
    fn seek_relative(&mut self, delta_secs: f64, cx: &mut Context<Self>) {
        let (position, duration) = self.transport_snapshot(cx);
        let mut target = position.as_secs_f64() + delta_secs;
        if let Some(duration) = duration {
            target = target.min(duration.as_secs_f64());
        }
        self.seek_to(target.max(0.0), cx);
    }

    /// 应用音量 / 静音变化到当前播放实体。
    fn apply_volume(&mut self, cx: &mut Context<Self>) {
        let (volume, muted) = (self.volume, self.muted);
        match &self.mode {
            MediaMode::Video(player) => {
                player.update(cx, |player, cx| {
                    player.set_volume(volume);
                    player.set_muted(muted);
                    cx.notify();
                });
            }
            MediaMode::Audio(player) => {
                player.update(cx, |player, cx| {
                    player.set_volume(volume);
                    player.set_muted(muted);
                    cx.notify();
                });
            }
            MediaMode::Empty => {}
        }
        cx.notify();
    }

    /// 键盘或按钮调整音量（`delta` 为滑块增量）。
    fn adjust_volume(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.volume = (self.volume + delta).clamp(0.0, 1.0);
        if delta != 0.0 {
            self.muted = false;
        }
        self.apply_volume(cx);
    }

    /// 切换静音（记住原音量）。
    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        self.apply_volume(cx);
    }

    /// 手动切下一项；播放列表已到末尾且非循环时不暂停当前播放。
    fn play_next(&mut self, cx: &mut Context<Self>) {
        let action = self.playlist.next_action();
        if matches!(action, PlaylistAction::Stop) {
            return;
        }
        self.apply_action(action, cx);
    }

    /// 手动切上一项；列表开头且非循环时不暂停当前播放。
    fn play_previous(&mut self, cx: &mut Context<Self>) {
        let action = self.playlist.previous_action();
        if matches!(action, PlaylistAction::Stop) {
            return;
        }
        self.apply_action(action, cx);
    }

    /// 循环模式轮换：关 → 列表 → 单曲 → 关。
    fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        let next = match self.playlist.repeat_mode() {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        };
        self.playlist.set_repeat_mode(next);
        cx.notify();
    }

    /// 开关随机播放。
    fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.playlist.is_shuffle();
        self.playlist.set_shuffle(enabled);
        cx.notify();
    }

    /// 字幕开关（仅视频模式有效）。
    fn toggle_subtitles(&mut self, cx: &mut Context<Self>) {
        if let MediaMode::Video(player) = &self.mode {
            player.update(cx, |player, cx| {
                player.toggle_subtitles();
                cx.notify();
            });
            cx.notify();
        }
    }

    /// 切换下一条字幕轨（仅视频模式有效）。
    fn next_subtitle_track(&mut self, cx: &mut Context<Self>) {
        if let MediaMode::Video(player) = &self.mode {
            player.update(cx, |player, cx| {
                player.next_subtitle_track();
                cx.notify();
            });
            cx.notify();
        }
    }

    /// 切换下一条音轨（仅视频模式有效）。
    fn next_audio_track(&mut self, cx: &mut Context<Self>) {
        if let MediaMode::Video(player) = &self.mode {
            player.update(cx, |player, cx| {
                player.next_audio_track();
                cx.notify();
            });
            cx.notify();
        }
    }

    /// 打开平台文件对话框；`append` 为 true 时追加到列表而不是替换。
    fn pick_files(&mut self, append: bool, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择媒体文件".into()),
        });
        let view = cx.entity();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(picked))) = receiver.await {
                let paths: Vec<PathBuf> = picked.into_iter().map(|path| path.into_path()).collect();
                view.update(cx, |app, cx| app.add_paths(paths, append, cx));
            }
        })
        .detach();
    }

    /// 接收命令行 / 文件对话框 / 拖放路径；无当前媒体时自动开始播放新内容。
    fn add_paths(&mut self, paths: Vec<PathBuf>, append: bool, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|path| path.is_file()).collect();
        if paths.is_empty() {
            return;
        }
        if append {
            let mut first_added = None;
            for path in paths {
                let location = path.to_string_lossy().into_owned();
                if self
                    .playlist
                    .items()
                    .iter()
                    .any(|item| item.location == location)
                {
                    continue;
                }
                let index = self.playlist.push(PlaylistItem::new(location));
                if self.durations.len() <= index {
                    self.durations.resize(index + 1, None);
                }
                if first_added.is_none() {
                    first_added = Some(index);
                }
            }
            if matches!(&self.mode, MediaMode::Empty)
                && let Some(index) = first_added
            {
                self.open_index(index, cx);
                return;
            }
            cx.notify();
        } else {
            self.pause_current(cx);
            self.playlist = build_playlist(paths);
            self.durations = vec![None; self.playlist.len()];
            if !self.playlist.items().is_empty() {
                self.open_index(0, cx);
            }
        }
    }

    /// 全局快捷键（窗口根元素持有焦点时生效）。
    fn handle_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let name = key.key.to_ascii_lowercase();
        if key.modifiers.control {
            if name == "o" {
                self.pick_files(false, cx);
            }
            return;
        }
        if key.modifiers.alt {
            return;
        }
        match name.as_str() {
            "space" => self.toggle_play(cx),
            "left" => self.seek_relative(-5.0, cx),
            "right" => self.seek_relative(5.0, cx),
            "up" => self.adjust_volume(0.05, cx),
            "down" => self.adjust_volume(-0.05, cx),
            "m" => self.toggle_mute(cx),
            "f" => window.toggle_fullscreen(),
            "n" | "pagedown" => self.play_next(cx),
            "p" | "pageup" => self.play_previous(cx),
            "l" => {
                self.show_playlist = !self.show_playlist;
                cx.notify();
            }
            "i" => {
                self.show_info = !self.show_info;
                cx.notify();
            }
            "c" => {
                if key.modifiers.shift {
                    self.next_subtitle_track(cx);
                } else {
                    self.toggle_subtitles(cx);
                }
            }
            "a" => self.next_audio_track(cx),
            "r" => self.cycle_repeat(cx),
            "s" => self.toggle_shuffle(cx),
            _ => {}
        }
    }

    /// 当前条目展示标题：优先容器元数据标题，其次文件名。
    fn current_title(&self) -> String {
        self.playlist
            .current()
            .map(|item| item.display_title().to_string())
            .unwrap_or_else(|| "未选择媒体".to_string())
    }

    /// 顶栏：品牌、当前标题与文件 / 面板操作。
    fn top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let title = self.current_title();
        let mut bar = div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(div().text_xl().text_color(rgb(ACCENT)).child("▶ ruplayer"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_xs().text_color(rgb(MUTED)).child("正在播放"))
                    .child(div().text_sm().child(title)),
            );

        bar = bar.child(bar_button(
            ElementId::NamedInteger("ruplayer-open".into(), 0),
            "打开文件",
            false,
            cx.listener(|app, _: &ClickEvent, _window, cx| app.pick_files(false, cx)),
        ));
        bar = bar.child(bar_button(
            ElementId::NamedInteger("ruplayer-add".into(), 0),
            "添加文件",
            false,
            cx.listener(|app, _: &ClickEvent, _window, cx| app.pick_files(true, cx)),
        ));
        bar = bar.child(bar_button(
            ElementId::NamedInteger("ruplayer-toggle-list".into(), 0),
            "列表",
            self.show_playlist,
            cx.listener(|app, _: &ClickEvent, _window, cx| {
                app.show_playlist = !app.show_playlist;
                cx.notify();
            }),
        ));
        bar = bar.child(bar_button(
            ElementId::NamedInteger("ruplayer-toggle-info".into(), 0),
            "信息",
            self.show_info,
            cx.listener(|app, _: &ClickEvent, _window, cx| {
                app.show_info = !app.show_info;
                cx.notify();
            }),
        ));
        bar.into_any_element()
    }

    /// 左侧播放列表栏：条目点击切换、底部循环 / 随机控制。
    fn playlist_panel(&self, rows: Vec<PlaylistRow>, cx: &mut Context<Self>) -> AnyElement {
        let row_count = rows.len();
        let mut panel = div()
            .w(px(268.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().text_sm().text_color(rgb(ACCENT)).child("播放列表"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(format!("{row_count} 项")),
                    ),
            );

        if rows.is_empty() {
            panel = panel.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_4()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("播放列表为空\n点击「打开文件」或拖入媒体"),
            );
        } else {
            let mut list = div()
                .id("ruplayer-playlist")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .py_1();
            for row in rows {
                let index = row.index;
                let duration = row
                    .duration_secs
                    .map(format_time)
                    .unwrap_or_else(|| "--:--".to_string());
                let background = if row.active {
                    rgb(ACTIVE_ROW)
                } else {
                    rgb(PANEL)
                };
                list = list.child(
                    div()
                        .id(ElementId::NamedInteger("ruplayer-row".into(), index as u64))
                        .flex()
                        .items_center()
                        .gap_2()
                        .mx_1()
                        .px_2()
                        .py_2()
                        .rounded_md()
                        .bg(background)
                        .hover(|style| style.bg(rgb(PANEL_ALT)))
                        .cursor_pointer()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_sm().child(row.title)),
                        )
                        .child(div().text_xs().text_color(rgb(MUTED)).child(duration))
                        .on_click(cx.listener(move |app, _: &ClickEvent, _window, cx| {
                            app.open_index(index, cx);
                        })),
                );
            }
            panel = panel.child(list);
        }

        let repeat_label = match self.playlist.repeat_mode() {
            RepeatMode::Off => "循环：关",
            RepeatMode::All => "循环：列表",
            RepeatMode::One => "循环：单曲",
        };
        let shuffle_label = if self.playlist.is_shuffle() {
            "随机：开"
        } else {
            "随机：关"
        };
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(rgb(BORDER))
                .child(bar_button(
                    ElementId::NamedInteger("ruplayer-repeat".into(), 0),
                    repeat_label,
                    self.playlist.repeat_mode() != RepeatMode::Off,
                    cx.listener(|app, _: &ClickEvent, _window, cx| app.cycle_repeat(cx)),
                ))
                .child(bar_button(
                    ElementId::NamedInteger("ruplayer-shuffle".into(), 0),
                    shuffle_label,
                    self.playlist.is_shuffle(),
                    cx.listener(|app, _: &ClickEvent, _window, cx| app.toggle_shuffle(cx)),
                )),
        );
        panel.into_any_element()
    }

    /// 中间区域：视频画面 / 音频封面 / 空状态欢迎页。
    fn center_area(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut center = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(BG));
        match &self.mode {
            MediaMode::Video(player) => {
                center = center.child(
                    div().flex_1().min_h_0().child(
                        video()
                            .player(player.clone())
                            .controls(false)
                            .keyboard_shortcuts(false)
                            .size_full(),
                    ),
                );
            }
            MediaMode::Audio(_) => {
                let title = self
                    .metadata
                    .title()
                    .map(str::to_string)
                    .unwrap_or_else(|| self.current_title());
                let artist = self
                    .metadata
                    .tag("artist")
                    .map(str::to_string)
                    .unwrap_or_else(|| "未知艺人".to_string());
                let album = self.metadata.tag("album").map(str::to_string);
                let mut art = div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .px_6();
                if let Some(cover) = &self.cover_path {
                    art = art.child(
                        img(cover.as_path())
                            .w(px(260.0))
                            .h(px(260.0))
                            .object_fit(ObjectFit::Contain)
                            .rounded_md(),
                    );
                } else {
                    art = art.child(
                        div()
                            .w(px(240.0))
                            .h(px(240.0))
                            .rounded_md()
                            .bg(rgb(PANEL_ALT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().text_3xl().text_color(rgb(0x5d6b88)).child("♪")),
                    );
                }
                art = art
                    .child(div().text_2xl().child(title))
                    .child(div().text_sm().text_color(rgb(MUTED)).child(artist));
                if let Some(album) = album {
                    art = art.child(div().text_xs().text_color(rgb(MUTED)).child(album));
                }
                center = center.child(art);
            }
            MediaMode::Empty => {
                center = center.child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_4()
                        .child(div().text_3xl().text_color(rgb(0x3a4358)).child("▶"))
                        .child(div().text_lg().child("拖入视频或音频文件开始播放"))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child("或点击下方按钮 / 按 Ctrl+O 选择文件"),
                        )
                        .child(bar_button(
                            ElementId::NamedInteger("ruplayer-empty-open".into(), 0),
                            "打开文件",
                            true,
                            cx.listener(|app, _: &ClickEvent, _window, cx| {
                                app.pick_files(false, cx);
                            }),
                        )),
                );
            }
        }
        if let Some(error) = &self.error {
            center = center.child(
                div()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(rgb(DANGER))
                    .child(error.as_str().to_string()),
            );
        }
        center.into_any_element()
    }

    /// 右侧信息栏：标签 / 封面 / 章节 / 轨道状态 / 快捷键提示。
    fn info_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut panel = div()
            .w(px(288.0))
            .h_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .bg(rgb(PANEL))
            .border_l_1()
            .border_color(rgb(BORDER))
            .child(div().text_sm().text_color(rgb(ACCENT)).child("媒体信息"));

        let title = self
            .metadata
            .title()
            .map(str::to_string)
            .unwrap_or_else(|| self.current_title());
        let artist = self
            .metadata
            .tag("artist")
            .map(str::to_string)
            .unwrap_or_else(|| "—".to_string());
        let album = self
            .metadata
            .tag("album")
            .map(str::to_string)
            .unwrap_or_else(|| "—".to_string());
        let duration = self
            .metadata
            .duration_secs
            .map(format_time)
            .unwrap_or_else(|| "—".to_string());
        let location = self
            .playlist
            .current()
            .map(|item| item.location.as_str())
            .unwrap_or("—")
            .to_string();

        panel = panel
            .child(info_line("标题", title))
            .child(info_line("艺人", artist))
            .child(info_line("专辑", album))
            .child(info_line("时长", duration))
            .child(info_line("文件", location));
        if let Some(cover) = &self.cover_path {
            panel = panel.child(
                img(cover.as_path())
                    .w(px(120.0))
                    .h(px(120.0))
                    .object_fit(ObjectFit::Contain)
                    .rounded_md(),
            );
        }

        if !self.metadata.chapters.is_empty() {
            panel = panel.child(div().text_sm().text_color(rgb(ACCENT)).child("章节"));
            for (chapter_index, chapter) in self.metadata.chapters.iter().enumerate() {
                let start_secs = chapter.start_secs;
                let label = format!("{}  {}", format_time(start_secs), chapter.title);
                panel = panel.child(
                    div()
                        .id(ElementId::NamedInteger(
                            "ruplayer-chapter".into(),
                            chapter_index as u64,
                        ))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_sm()
                        .hover(|style| style.bg(rgb(PANEL_ALT)))
                        .cursor_pointer()
                        .child(label)
                        .on_click(cx.listener(move |app, _: &ClickEvent, _window, cx| {
                            app.seek_to(start_secs, cx);
                        })),
                );
            }
        }

        match &self.mode {
            MediaMode::Video(player) => {
                let (audio_info, subtitle_info) = {
                    let player = player.read(cx);
                    let audio_info = match player
                        .audio_tracks()
                        .get(player.current_audio_track_index().unwrap_or_default())
                    {
                        Some(track) => format!(
                            "{}/{} · {}",
                            player.current_audio_track_index().unwrap_or_default() + 1,
                            player.audio_tracks().len(),
                            track.describe()
                        ),
                        None => "无音轨".to_string(),
                    };
                    let subtitle_info = format!(
                        "{} 条 · {}",
                        player.subtitle_tracks().len(),
                        if player.subtitles_enabled() {
                            "已开启"
                        } else {
                            "已关闭"
                        }
                    );
                    (audio_info, subtitle_info)
                };
                panel = panel
                    .child(div().text_sm().text_color(rgb(ACCENT)).child("轨道"))
                    .child(info_line("音轨", audio_info))
                    .child(info_line("字幕", subtitle_info))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(bar_button(
                                ElementId::NamedInteger("ruplayer-sub-toggle".into(), 0),
                                "字幕开关",
                                false,
                                cx.listener(|app, _: &ClickEvent, _window, cx| {
                                    app.toggle_subtitles(cx);
                                }),
                            ))
                            .child(bar_button(
                                ElementId::NamedInteger("ruplayer-sub-next".into(), 0),
                                "切字幕轨",
                                false,
                                cx.listener(|app, _: &ClickEvent, _window, cx| {
                                    app.next_subtitle_track(cx);
                                }),
                            ))
                            .child(bar_button(
                                ElementId::NamedInteger("ruplayer-audio-next".into(), 0),
                                "切音轨",
                                false,
                                cx.listener(|app, _: &ClickEvent, _window, cx| {
                                    app.next_audio_track(cx);
                                }),
                            )),
                    );
            }
            MediaMode::Audio(_) => {
                panel = panel
                    .child(div().text_sm().text_color(rgb(ACCENT)).child("轨道"))
                    .child(info_line("模式", "音频播放（cpal 真实输出）".to_string()))
                    .child(info_line("倍速", "1x（音频模式暂不支持变速）".to_string()));
            }
            MediaMode::Empty => {}
        }

        panel = panel.child(
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .child("快捷键\n空格 播放/暂停 · ←/→ 5 秒\n↑/↓ 音量 · M 静音 · F 全屏\nN/P 下一项/上一项 · L 列表 · I 信息\nC/Shift+C 字幕 · A 音轨 · R 循环 · S 随机"),
        );
        panel.into_any_element()
    }

    /// 底部 transport 条：上一项 + 复用 `video_controls` 的统一控制 + 下一项。
    fn bottom_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let controls: Option<AnyElement> = match &self.mode {
            MediaMode::Video(player) => Some(video_controls(player.clone()).into_any_element()),
            MediaMode::Audio(player) => Some(video_controls(player.clone()).into_any_element()),
            MediaMode::Empty => None,
        };
        let mut bar = div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(BORDER));
        if let Some(controls) = controls {
            bar = bar
                .child(bar_button(
                    ElementId::NamedInteger("ruplayer-prev".into(), 0),
                    "⏮ 上一项",
                    false,
                    cx.listener(|app, _: &ClickEvent, _window, cx| app.play_previous(cx)),
                ))
                .child(div().flex_1().min_w_0().child(controls))
                .child(bar_button(
                    ElementId::NamedInteger("ruplayer-next".into(), 0),
                    "下一项 ⏭",
                    false,
                    cx.listener(|app, _: &ClickEvent, _window, cx| app.play_next(cx)),
                ));
        } else {
            bar = bar.child(
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("未加载媒体 · 打开或拖入音视频文件开始播放"),
            );
        }
        bar.into_any_element()
    }
}

impl Focusable for PlayerApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PlayerApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.playlist.current_index();
        let rows: Vec<PlaylistRow> = self
            .playlist
            .items()
            .iter()
            .enumerate()
            .map(|(index, item)| PlaylistRow {
                index,
                title: item.display_title().to_string(),
                duration_secs: self.durations.get(index).copied().flatten(),
                active: current == Some(index),
            })
            .collect();

        let top = self.top_bar(cx);
        let content = {
            let mut area = div().flex().flex_row().flex_1().min_h_0().w_full();
            if self.show_playlist {
                area = area.child(self.playlist_panel(rows, cx));
            }
            area = area.child(self.center_area(cx));
            if self.show_info {
                area = area.child(self.info_panel(cx));
            }
            area
        };
        let bottom = self.bottom_bar(cx);

        div()
            .size_full()
            .id("ruplayer-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, window, cx| {
                app.handle_key(&event.keystroke, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _: &MouseDownEvent, window, cx| {
                    app.focus.focus(window, cx);
                }),
            )
            .on_drop::<ExternalPaths>(cx.listener(|app, paths: &ExternalPaths, _window, cx| {
                let dropped: Vec<PathBuf> = paths.paths().to_vec();
                app.add_paths(dropped, true, cx);
            }))
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_sm()
            .child(top)
            .child(content)
            .child(bottom)
    }
}

/// 把路径列表变成轻量播放列表条目（不立即读整文件；打开某条时才探测元数据）。
fn build_playlist(paths: Vec<PathBuf>) -> Playlist {
    Playlist::from_items(
        paths
            .into_iter()
            .map(|path| PlaylistItem::new(path.to_string_lossy().into_owned())),
    )
}

/// 仅依赖扩展名判断音频-only，避免对常见音频容器先尝试视频打开产生无谓错误日志。
fn is_audio_extension(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| extension.to_ascii_lowercase())
            .as_deref(),
        Some(
            "mp3"
                | "flac"
                | "wav"
                | "ogg"
                | "oga"
                | "opus"
                | "m4a"
                | "aac"
                | "wma"
                | "ape"
                | "aiff"
                | "aif"
        )
    )
}

/// 把封面字节写到临时文件并返回路径（供 `img()` 加载）；无封面或未知格式返回 `None`。
fn write_cover(metadata: &MediaMetadata, sequence: &mut u64) -> Option<PathBuf> {
    let cover = metadata.cover.as_ref()?;
    let extension = match cover.mime.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    };
    *sequence = sequence.wrapping_add(1);
    let path = std::env::temp_dir().join(format!(
        "ruplayer-cover-{}-{}.{}",
        std::process::id(),
        *sequence,
        extension
    ));
    std::fs::write(&path, cover.bytes()).ok()?;
    Some(path)
}

/// 时间码：不足 1 小时用 `mm:ss`，否则 `h:mm:ss`。
fn format_time(seconds: f64) -> String {
    let total = if seconds.is_finite() {
        seconds.max(0.0).floor() as u64
    } else {
        0
    };
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

/// 信息面板的一行：小号标签 + 值。
fn info_line(label: &'static str, value: String) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().text_color(rgb(MUTED)).child(label))
        .child(div().text_sm().child(value))
}

/// 通用暗色按钮；`active` 用于切换类按钮高亮。
fn bar_button(
    id: ElementId,
    label: &'static str,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let background = if active {
        rgb(ACTIVE_ROW)
    } else {
        rgb(PANEL_ALT)
    };
    div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .bg(background)
        .text_color(rgb(TEXT))
        .text_sm()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(0x2a3244)))
        .child(label)
        .on_click(on_click)
}

impl Drop for PlayerApp {
    /// 退出或重建时清理临时封面文件。
    fn drop(&mut self) {
        if let Some(cover) = self.cover_path.take() {
            let _ = std::fs::remove_file(cover);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_short_and_long_durations() {
        assert_eq!(format_time(0.0), "00:00");
        assert_eq!(format_time(65.9), "01:05");
        assert_eq!(format_time(3661.0), "1:01:01");
        assert_eq!(format_time(-3.0), "00:00");
        assert_eq!(format_time(f64::NAN), "00:00");
    }

    #[test]
    fn detects_audio_extensions_case_insensitively() {
        assert!(is_audio_extension(Path::new("song.FLAC")));
        assert!(is_audio_extension(Path::new("voice.m4a")));
        assert!(!is_audio_extension(Path::new("movie.mp4")));
        assert!(!is_audio_extension(Path::new("no_extension")));
    }
}
