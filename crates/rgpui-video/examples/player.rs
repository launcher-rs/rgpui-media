//! video() 元素端到端演示：彩条画面 + 可交互控制条（播放/暂停/拖动进度）。
//!
//! 运行（Windows）：cargo run -p rgpui-video --example player
//! 其他平台目前给文字占位——平台解码器尚未接入，见仓库 README。

// 以下导入只被 Windows 的彩条演示路径使用；非 Windows 分支是文字占位。
#[cfg(target_os = "windows")]
use std::time::Duration;

#[cfg(target_os = "windows")]
use rgpui::Entity;
use rgpui::{
    App, AppContext, Bounds, Context, IntoElement, ParentElement, Render, Styled, Window,
    WindowBounds, WindowOptions, div, px, size,
};
use rgpui_platform::application;
#[cfg(target_os = "windows")]
use rgpui_video::{TransportPlayer, video};

/// 彩条流的总长。生产者本身是无限循环的彩条，这里给控制条一个可拖动的有限时间轴。
#[cfg(target_os = "windows")]
const CLIP_DURATION: Duration = Duration::from_secs(30);

struct VideoDemo {
    /// 播放器实体：持有生产者 + transport 状态，`video().player()` 从中读帧，
    /// 控制条也读写同一个实体，所以按钮与进度轨真正生效。
    #[cfg(target_os = "windows")]
    player: Entity<TransportPlayer<rgpui_windows::SharedTextureVideoProducer>>,
}

impl Render for VideoDemo {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .child(div().text_lg().child("rgpui-video · 彩条 + 可交互控制条"))
            .child(platform_video(self))
    }
}

#[cfg(target_os = "windows")]
fn platform_video(demo: &VideoDemo) -> impl IntoElement {
    video()
        .player(demo.player.clone())
        .controls(true)
        .w(px(640.0))
        .h(px(360.0))
}

#[cfg(not(target_os = "windows"))]
fn platform_video(_demo: &VideoDemo) -> impl IntoElement {
    div()
        .w(px(640.0))
        .h(px(360.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgpui::rgb(0x1e1e24))
        .text_color(rgpui::rgb(0x9090a0))
        .child("当前平台尚未接入视频生产者（Windows 可用）")
}

#[cfg(target_os = "windows")]
fn make_player(cx: &mut App) -> Entity<TransportPlayer<rgpui_windows::SharedTextureVideoProducer>> {
    use rgpui_windows::SharedTextureVideoProducer;

    cx.new(|cx| {
        // 建生产者失败时无法出画面，直接暴露错误比静默黑屏更有用。
        let producer = match SharedTextureVideoProducer::new(640, 360, 30.0) {
            Ok(producer) => producer,
            Err(err) => panic!("rgpui-video: 无法创建彩条生产者: {err}"),
        };
        let mut player = TransportPlayer::new(producer, Some(CLIP_DURATION), true, None);
        player.start_heartbeat(cx);
        player
    })
}

fn main() {
    application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(800.0), px(560.0)), cx);
        // 演示程序：建窗失败就无法运行，直接暴露错误比静默退出更有用。
        #[cfg(target_os = "windows")]
        let player = make_player(cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: true,
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| VideoDemo {
                    #[cfg(target_os = "windows")]
                    player: player.clone(),
                })
            },
        )
        .expect("无法创建演示窗口");
        cx.activate(true);
    });
}
