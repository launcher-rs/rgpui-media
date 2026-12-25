//! `video().source(path)` / `source_uri(uri)` 语法糖的真实播放演示。
//!
//! 运行：`cargo run -p rgpui-video --example ruzora_source -- [视频路径或 HLS URL]`
//! 不传参数时使用仓库自带的 ruzora 测试片（1280x720，约 7.5 秒）。

use std::path::PathBuf;

use rgpui::{
    App, AppContext, Bounds, Context, IntoElement, ParentElement, Render, Styled, Window,
    WindowBounds, WindowOptions, div, px, size,
};
use rgpui_platform::application;
use rgpui_video::video;

/// 用 source 语法糖播放视频的窗口。
struct RuzoraSourceDemo {
    /// 本地路径或 http(s) HLS URL
    location: String,
}

impl Render for RuzoraSourceDemo {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .child(div().text_lg().child("rgpui-video · source 语法糖真实播放"))
            .child(div().text_sm().child(
                "点击画面聚焦：Space 播放/暂停，←/→ 快退/快进 5 秒，↑/↓ 音量，M 静音，C 字幕 / Shift+C 切字幕轨，A 切音轨，F 全屏",
            ))
            .child({
                let is_url =
                    self.location.starts_with("http://") || self.location.starts_with("https://");
                let player = if is_url {
                    video().source_uri(self.location.clone())
                } else {
                    video().source(self.location.clone())
                };
                player.controls(true).w(px(1280.0)).h(px(720.0))
            })
    }
}

fn main() {
    let location = std::env::args().nth(1).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ruzora/assets/sample.mp4")
            .to_string_lossy()
            .into_owned()
    });
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1360.0), px(840.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: true,
                ..Default::default()
            },
            |_, window_cx| {
                window_cx.new(|_| RuzoraSourceDemo {
                    location: location.clone(),
                })
            },
        )
        .expect("无法创建演示窗口");
        cx.activate(true);
    });
}
