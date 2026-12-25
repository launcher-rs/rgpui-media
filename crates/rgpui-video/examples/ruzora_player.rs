//! ruzora 真实视频播放演示：打开 MP4，纯 Rust 解码，控制条可播放/暂停/拖动。
//!
//! 运行：`cargo run -p rgpui-video --example ruzora_player -- [视频路径]`
//! 不传路径时使用仓库自带的 ruzora 测试片（1280x720，约 7.5 秒）。

use std::path::PathBuf;

use rgpui::{
    App, AppContext, Bounds, Context, ElementId, Entity, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, Size, Stateful, StatefulInteractiveElement, Styled, Window,
    WindowBounds, WindowOptions, div, px, rgb, size,
};
use rgpui_platform::application;
use rgpui_video::{AudioOutputDevice, Player, RuzoraPlayer, fit_size, video};

/// 视频画面之外的固定空间：标题、快捷键提示、设备行、控制条与边距。
const CHROME_WIDTH: f32 = 96.0;
const CHROME_HEIGHT: f32 = 220.0;
/// 可见区域内再留的余量，避免窗口贴满任务栏/Dock。
const SAFE_MARGIN: f32 = 48.0;

/// 渲染真实视频的窗口。
struct RuzoraDemo {
    player: Entity<RuzoraPlayer>,
    /// 已按屏幕缩放的画面尺寸，开窗与 render 共用，避免 view 仍按原始 4K 撑开窗口。
    video_size: Size<Pixels>,
}

/// 按主显示器可见区域给画面与窗口定尺寸：4K 视频在小屏上等比缩小，屏幕够大则用原始尺寸。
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

/// 按稳定 ID 在「默认 → 列表各项 → 默认」之间循环；列表为空时只能留在默认。
fn next_output_device(current: Option<&str>, devices: &[AudioOutputDevice]) -> Option<String> {
    if devices.is_empty() {
        return None;
    }
    match current {
        None => devices.first().map(|device| device.id.clone()),
        Some(id) => devices
            .iter()
            .position(|device| device.id == id)
            .and_then(|position| devices.get(position + 1))
            .map(|device| device.id.clone()),
    }
}

/// 示例里的设备标签：默认项不占枚举列表，已选设备不再列表时给出明确提示。
fn output_device_label(devices: &[AudioOutputDevice], current: Option<&str>) -> String {
    if devices.is_empty() {
        return "音频输出：默认（未枚举到设备）".to_string();
    }
    match current {
        None => format!("音频输出：默认（{} 个设备）", devices.len()),
        Some(id) => devices
            .iter()
            .find(|device| device.id == id)
            .map(|device| format!("音频输出：{}", device.name))
            .unwrap_or_else(|| "音频输出：已选设备不可用".to_string()),
    }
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

impl Render for RuzoraDemo {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .child(div().text_lg().child("rgpui-video · ruzora 真实视频播放"))
            .child(div().text_sm().child(
                "点击画面聚焦：Space 播放/暂停，←/→ 快退/快进 5 秒，↑/↓ 音量，M 静音，C 字幕 / Shift+C 切字幕轨，A 切音轨，F 全屏",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(div().text_sm().child(output_device_label(
                        &RuzoraPlayer::audio_output_devices(),
                        self.player.read(cx).audio_output_device_id().as_deref(),
                    )))
                    .child({
                        let player = self.player.clone();
                        action_button(
                            ElementId::NamedInteger("ruzora-audio-output".into(), 0),
                            "切换输出设备",
                            move |window, cx: &mut App| {
                                let devices = RuzoraPlayer::audio_output_devices();
                                let current = player.read(cx).audio_output_device_id();
                                let next = next_output_device(current.as_deref(), &devices);
                                player.update(cx, |player, cx| {
                                    match &next {
                                        Some(id) => player.set_audio_output_device_id(id),
                                        None => player.set_default_audio_output_device(),
                                    }
                                    cx.notify();
                                });
                                // 标签要立刻跟着按钮变化，不等播放器下一次心跳。
                                window.refresh();
                            },
                        )
                    }),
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
    let path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/sample.mp4")
        });
    application().run(move |cx: &mut App| {
        let player = cx.new(|cx| {
            let mut player = RuzoraPlayer::open(&path).expect("无法打开视频");
            player.start_heartbeat(cx);
            player
        });
        // 打开即播放；控制条随后可暂停 / 拖动。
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
                window_cx.new(|_| RuzoraDemo {
                    player: player.clone(),
                    video_size,
                })
            },
        )
        .expect("无法创建演示窗口");
        cx.activate(true);
    });
}
