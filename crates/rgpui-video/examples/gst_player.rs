//! GStreamer 解码后端演示（可选 feature `gstreamer`）：打开视频，playbin 管线 + 控制条。
//!
//! 运行（需本机 GStreamer bin 在 PATH 中）：
//! `cargo run -p rgpui-video --features gstreamer --example gst_player -- [视频路径]`
//! 不传路径时使用 ruzora 仓库自带测试片。

use std::path::PathBuf;

use rgpui::{
    App, AppContext, Bounds, Context, Entity, IntoElement, ParentElement, Pixels, Render, Size,
    Styled, Window, WindowBounds, WindowOptions, div, px, size,
};
use rgpui_platform::application;
use rgpui_video::{GstPlayer, Player, fit_size, video};

/// 画面之外的固定空间：标题、控制条与边距。
const CHROME_WIDTH: f32 = 64.0;
const CHROME_HEIGHT: f32 = 180.0;
/// 可见区域内再留的余量，避免窗口贴满任务栏/Dock。
const SAFE_MARGIN: f32 = 48.0;

struct GstDemo {
    player: Entity<GstPlayer>,
    video_size: Size<Pixels>,
}

/// 按主显示器可见区域给画面与窗口定尺寸：4K 视频在小屏上等比缩小。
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

impl Render for GstDemo {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = {
            let player = self.player.read(cx);
            let mut status = "GStreamer playbin 管线".to_string();
            if let Some(error) = player.last_error() {
                status.push_str(&format!(" · 错误：{error}"));
            }
            status
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(div().text_lg().child("rgpui-video · GStreamer 解码后端"))
            .child(
                div()
                    .text_sm()
                    .child("点击画面聚焦：Space 播放/暂停，←/→ 5 秒，↑/↓ 音量，M 静音，F 全屏"),
            )
            .child(div().text_sm().child(status))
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
    let path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/sample.mp4")
        });
    application().run(move |cx: &mut App| {
        let player = cx.new(|cx| {
            let mut player = match GstPlayer::open(&path) {
                Ok(player) => player,
                Err(error) => {
                    eprintln!("无法用 GStreamer 后端打开视频: {error}");
                    std::process::exit(1);
                }
            };
            player.start_heartbeat(cx);
            player
        });
        player.update(cx, |player, cx| {
            player.play();
            cx.notify();
        });
        let raw = player.read(cx).size();
        let fallback = size(px(960.0), px(540.0));
        let video_size = if raw.width.0 > 0 && raw.height.0 > 0 {
            size(px(raw.width.0 as f32), px(raw.height.0 as f32))
        } else {
            fallback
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
                window_cx.new(|_| GstDemo {
                    player: player.clone(),
                    video_size,
                })
            },
        )
        .expect("无法创建演示窗口");
        cx.activate(true);
    });
}
