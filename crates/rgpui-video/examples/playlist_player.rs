//! 播放列表演示：媒体元数据（标题/封面/章节/时长）+ 列表循环 + 多音轨/字幕轨清单。
//!
//! 运行：`cargo run -p rgpui-video --example playlist_player -- [文件...]`
//! 不传文件时使用 ruzora 自带的 sample.mp4 与 mp4_h264_aac.mp4。

use std::path::PathBuf;
use std::time::Duration;

use rgpui::{
    App, AppContext, Bounds, Context, ElementId, Entity, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, Size, Stateful, StatefulInteractiveElement, Styled, Window,
    WindowBounds, WindowOptions, div, px, rgb, size,
};
use rgpui_platform::application;
use rgpui_video::{
    Player, Playlist, PlaylistAction, RepeatMode, RuzoraPlayer, fit_size, playlist_from_paths,
    video,
};

/// 视频画面之外的固定空间：标题、元数据、按钮行、控制条与边距。
const CHROME_WIDTH: f32 = 96.0;
const CHROME_HEIGHT: f32 = 300.0;
/// 可见区域内再留的余量，避免窗口贴满任务栏/Dock。
const SAFE_MARGIN: f32 = 48.0;

/// 带播放列表与元数据面板的窗口。
struct PlaylistDemo {
    playlist: Playlist,
    player: Entity<RuzoraPlayer>,
    video_size: Size<Pixels>,
    error: Option<String>,
}

impl PlaylistDemo {
    /// 执行播放列表状态机给出的动作：切条目 / 重播当前项 / 停止。
    fn apply_action(&mut self, action: PlaylistAction, cx: &mut Context<Self>) {
        match action {
            PlaylistAction::Play(index) => {
                let Some(item) = self.playlist.items().get(index).cloned() else {
                    return;
                };
                let start = item.start_secs;
                match RuzoraPlayer::open(&item.location) {
                    Ok(mut player) => {
                        let next = cx.new(|cx| {
                            player.start_heartbeat(cx);
                            player
                        });
                        next.update(cx, |player, cx| {
                            if start > 0.0 {
                                player.seek(Duration::from_secs_f64(start));
                            }
                            player.play();
                            cx.notify();
                        });
                        self.player.update(cx, |player, cx| {
                            player.pause();
                            cx.notify();
                        });
                        self.player = next;
                        self.error = None;
                    }
                    Err(error) => {
                        self.error = Some(format!("打开「{}」失败: {error}", item.display_title()));
                    }
                }
            }
            PlaylistAction::Replay => {
                self.player.update(cx, |player, cx| {
                    player.seek(Duration::ZERO);
                    player.play();
                    cx.notify();
                });
                self.error = None;
            }
            PlaylistAction::Stop => {
                self.player.update(cx, |player, cx| {
                    player.pause();
                    cx.notify();
                });
            }
        }
        cx.notify();
    }
}

/// 按主显示器可见区域给画面与窗口定尺寸：小屏等比缩小，屏幕够大则用原始尺寸。
fn window_size_for(cx: &App, video: Size<Pixels>) -> (Size<Pixels>, Size<Pixels>) {
    let available = cx
        .primary_display()
        .map(|display| display.visible_bounds().size)
        .unwrap_or_else(|| size(px(1280.0), px(800.0)));
    let inner = size(
        px((available.width.as_f32() - CHROME_WIDTH - SAFE_MARGIN).max(320.0)),
        px((available.height.as_f32() - CHROME_HEIGHT - SAFE_MARGIN).max(240.0)),
    );
    let fitted = fit_size(video, inner);
    let window = size(
        fitted.width + px(CHROME_WIDTH),
        fitted.height + px(CHROME_HEIGHT),
    );
    (fitted, window)
}

/// 极简按钮，避免 demo 依赖具体按钮主题；点击后刷新演示视图。
fn action_button(
    id: ElementId,
    label: &'static str,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<rgpui::Div> {
    div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(0x2b2b36))
        .text_color(rgb(0xe8e8f0))
        .cursor_pointer()
        .child(label)
        .on_click(move |_event, window, cx| on_click(window, cx))
}

/// 循环模式按「关 → 列表 → 单曲 → 关」轮换。
fn next_repeat_mode(mode: RepeatMode) -> RepeatMode {
    match mode {
        RepeatMode::Off => RepeatMode::All,
        RepeatMode::All => RepeatMode::One,
        RepeatMode::One => RepeatMode::Off,
    }
}

impl Render for PlaylistDemo {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let item = self.playlist.current().cloned();
        let title = item
            .as_ref()
            .map(|item| item.display_title().to_string())
            .unwrap_or_else(|| "（空列表）".to_string());
        let position = self
            .playlist
            .current_index()
            .map(|index| index + 1)
            .unwrap_or(0);
        let duration_label = item
            .as_ref()
            .and_then(|item| item.duration_secs())
            .map(|secs| format!("{secs:.1} 秒"))
            .unwrap_or_else(|| "未知".to_string());
        let cover_label = item
            .as_ref()
            .and_then(|item| item.metadata.cover.as_ref())
            .map(|cover| format!("{}（{} 字节）", cover.mime, cover.bytes().len()))
            .unwrap_or_else(|| "无".to_string());
        let chapters_label = item
            .as_ref()
            .map(|item| {
                item.chapters()
                    .iter()
                    .map(|chapter| format!("{:.1}s {}", chapter.start_secs, chapter.title))
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "无".to_string());
        let repeat_label = match self.playlist.repeat_mode() {
            RepeatMode::Off => "循环：关",
            RepeatMode::All => "循环：列表",
            RepeatMode::One => "循环：单曲",
        };
        let (audio_label, subtitle_label) = {
            let player = self.player.read(cx);
            let audio = match player
                .audio_tracks()
                .get(player.current_audio_track_index().unwrap_or_default())
            {
                Some(track) => format!(
                    "音轨 {}/{} · {}（A 切换）",
                    player.current_audio_track_index().unwrap_or_default() + 1,
                    player.audio_tracks().len(),
                    track.describe()
                ),
                None => "音轨：无".to_string(),
            };
            let subtitle = format!(
                "字幕轨 {} 条（C 开关 / Shift+C 切换）",
                player.subtitle_tracks().len()
            );
            (audio, subtitle)
        };

        let nav_view = view.clone();
        let next_view = view.clone();
        let repeat_view = view;

        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(div().text_lg().child("rgpui-video · 播放列表 / 元数据演示"))
            .child(div().text_sm().child(format!(
                "播放列表 {position}/{} · {title}",
                self.playlist.len()
            )))
            .child(div().text_sm().child(format!(
                "时长：{duration_label} · 封面：{cover_label} · 章节：{chapters_label}"
            )))
            .child(div().text_sm().child(audio_label))
            .child(div().text_sm().child(subtitle_label))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(action_button(
                        ElementId::NamedInteger("playlist-prev".into(), 0),
                        "上一项",
                        move |window, cx: &mut App| {
                            nav_view.update(cx, |demo, cx| {
                                let action = demo.playlist.previous_action();
                                demo.apply_action(action, cx);
                            });
                            window.refresh();
                        },
                    ))
                    .child(action_button(
                        ElementId::NamedInteger("playlist-next".into(), 0),
                        "下一项",
                        move |window, cx: &mut App| {
                            next_view.update(cx, |demo, cx| {
                                let action = demo.playlist.next_action();
                                demo.apply_action(action, cx);
                            });
                            window.refresh();
                        },
                    ))
                    .child(action_button(
                        ElementId::NamedInteger("playlist-repeat".into(), 0),
                        repeat_label,
                        move |window, cx: &mut App| {
                            repeat_view.update(cx, |demo, cx| {
                                let mode = next_repeat_mode(demo.playlist.repeat_mode());
                                demo.playlist.set_repeat_mode(mode);
                                cx.notify();
                            });
                            window.refresh();
                        },
                    )),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0xff8a80))
                    .child(self.error.clone().unwrap_or_default()),
            )
            .child(
                video()
                    .player(self.player.clone())
                    .controls(true)
                    .w(self.video_size.width)
                    .h(self.video_size.height),
            )
    }
}

fn main() {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets");
    let args: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let paths: Vec<PathBuf> = if args.is_empty() {
        [
            assets.join("sample.mp4"),
            assets.join("formats/mp4_h264_aac.mp4"),
        ]
        .into_iter()
        .filter(|path| path.exists())
        .collect()
    } else {
        args
    };
    let playlist = playlist_from_paths(&paths);
    if playlist.is_empty() {
        eprintln!("没有可用的媒体文件，请传入至少一个视频路径");
        return;
    }

    application().run(move |cx: &mut App| {
        let first = playlist
            .items()
            .first()
            .map(|item| item.location.clone())
            .unwrap_or_default();
        let mut player = RuzoraPlayer::open(&first).expect("无法打开播放列表第一项");
        let player = cx.new(|cx| {
            player.start_heartbeat(cx);
            player
        });
        player.update(cx, |player, cx| {
            player.play();
            cx.notify();
        });

        let video_size = {
            let raw = player.read(cx).size();
            size(px(raw.width.0 as f32), px(raw.height.0 as f32))
        };
        let (video_size, window) = window_size_for(cx, video_size);
        let bounds = Bounds::centered(None, window, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: true,
                ..Default::default()
            },
            |_, window_cx| {
                window_cx.new(|_| PlaylistDemo {
                    playlist,
                    player: player.clone(),
                    video_size,
                    error: None,
                })
            },
        )
        .expect("无法创建演示窗口");
        cx.activate(true);
    });
}
