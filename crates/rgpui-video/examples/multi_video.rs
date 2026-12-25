//! 一窗多视频 + 外部统一控制的集成演示。
//!
//! 两个 `video()` 元素各自持有独立的 `RuzoraPlayer` 实体（解码器 / 上传器 / 时钟互不共享），
//! 顶部一排外部按钮同时操作两个实体，用来验证：控制条与实体状态同步、实体之间互不串扰。
//!
//! 运行：`cargo run -p rgpui-video --example multi_video -- [视频A] [视频B]`
//! 不传参数时两路都用仓库自带的 ruzora 测试片（1280x720，约 7.5 秒）。

use std::path::PathBuf;
use std::time::Duration;

use rgpui::{
    App, AppContext, Bounds, Context, ElementId, Entity, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, Size, Stateful, StatefulInteractiveElement, Styled, Window,
    WindowBounds, WindowOptions, div, px, rgb, size,
};
use rgpui_platform::application;
use rgpui_video::{Player, RuzoraPlayer, fit_size, video};

/// 顶部按钮与标签的固定高度、两路之间的间距与边距。
const CHROME_HEIGHT: f32 = 180.0;
const CHROME_PER_LANE: f32 = 80.0;
const SAFE_MARGIN: f32 = 48.0;

/// 一路视频的实体与展示尺寸。
struct Lane {
    player: Entity<RuzoraPlayer>,
}

impl Lane {
    fn open(cx: &mut App, path: &PathBuf) -> Self {
        let player = cx.new(|cx| {
            let mut player = RuzoraPlayer::open(path).expect("无法打开视频");
            player.start_heartbeat(cx);
            player
        });
        player.update(cx, |player, cx| {
            player.play();
            cx.notify();
        });
        Lane { player }
    }
}

/// 同时持有两路视频的窗口。
struct MultiVideoDemo {
    left: Lane,
    right: Lane,
    /// 各自按屏幕缩放后的画面尺寸，开窗与 render 共用。
    left_size: Size<Pixels>,
    right_size: Size<Pixels>,
}

/// 按主显示器可见区域缩放两路画面：可用宽度先分给两列，再各自等比缩放。
fn lane_sizes_for(
    cx: &App,
    left: Size<Pixels>,
    right: Size<Pixels>,
) -> (Size<Pixels>, Size<Pixels>) {
    let available = cx
        .primary_display()
        .map(|display| display.visible_bounds().size)
        .unwrap_or_else(|| size(px(1280.0), px(800.0)));
    let lane_width = (available.width.as_f32() - CHROME_PER_LANE * 2.0 - SAFE_MARGIN) / 2.0;
    let lane_height = available.height.as_f32() - CHROME_HEIGHT - SAFE_MARGIN;
    let inner = size(px(lane_width.max(320.0)), px(lane_height.max(240.0)));
    (fit_size(left, inner), fit_size(right, inner))
}

impl Render for MultiVideoDemo {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // 三个外部按钮：闭包各自 clone 一份实体句柄，点击时通过 cx 更新。
        let play_all = self.left.player.clone();
        let play_all_r = self.right.player.clone();
        let pause_all = self.left.player.clone();
        let pause_all_r = self.right.player.clone();
        let seek_all = self.left.player.clone();
        let seek_all_r = self.right.player.clone();

        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .px_3()
            .py_3()
            .child(div().text_lg().child("rgpui-video · 一窗多视频统一控制"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .child(action_button(
                        ElementId::NamedInteger("multi-play".into(), 0),
                        "全部播放",
                        move |_, cx: &mut App| {
                            for p in [&play_all, &play_all_r] {
                                p.update(cx, |player, cx| {
                                    player.play();
                                    cx.notify();
                                });
                            }
                        },
                    ))
                    .child(action_button(
                        ElementId::NamedInteger("multi-pause".into(), 0),
                        "全部暂停",
                        move |_, cx: &mut App| {
                            for p in [&pause_all, &pause_all_r] {
                                p.update(cx, |player, cx| {
                                    player.pause();
                                    cx.notify();
                                });
                            }
                        },
                    ))
                    .child(action_button(
                        ElementId::NamedInteger("multi-seek".into(), 0),
                        "全部跳到 3 秒",
                        move |_, cx: &mut App| {
                            for p in [&seek_all, &seek_all_r] {
                                p.update(cx, |player, cx| {
                                    player.seek(Duration::from_secs(3));
                                    cx.notify();
                                });
                            }
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_4()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(div().text_sm().child("视频 A"))
                            .child(
                                video()
                                    .player(self.left.player.clone())
                                    .controls(true)
                                    .w(self.left_size.width)
                                    .h(self.left_size.height),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(div().text_sm().child("视频 B"))
                            .child(
                                video()
                                    .player(self.right.player.clone())
                                    .controls(true)
                                    .w(self.right_size.width)
                                    .h(self.right_size.height),
                            ),
                    ),
            )
    }
}

/// 简单的可点击按钮，避免在 demo 里依赖具体 button 组件的主题 API。
/// 必须先 `.id()` 把 Div 变成 Stateful 才有 on_click。
fn action_button<F>(id: ElementId, label: &'static str, on_click: F) -> Stateful<rgpui::Div>
where
    F: Fn(&mut Window, &mut App) + 'static,
{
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

fn main() {
    let mut args = std::env::args().skip(1);
    let default =
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/sample.mp4");
    let left_path = args.next().map(PathBuf::from).unwrap_or_else(&default);
    let right_path = args.next().map(PathBuf::from).unwrap_or_else(&default);

    application().run(move |cx: &mut App| {
        let left = Lane::open(cx, &left_path);
        let right = Lane::open(cx, &right_path);

        let raw_left = {
            let raw = left.player.read(cx).size();
            size(px(raw.width.0 as f32), px(raw.height.0 as f32))
        };
        let raw_right = {
            let raw = right.player.read(cx).size();
            size(px(raw.width.0 as f32), px(raw.height.0 as f32))
        };
        let (left_size, right_size) = lane_sizes_for(cx, raw_left, raw_right);
        let window = size(
            left_size.width + right_size.width + px(CHROME_PER_LANE * 2.0),
            left_size.height.max(right_size.height) + px(CHROME_HEIGHT),
        );
        let bounds = Bounds::centered(None, window, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: true,
                ..Default::default()
            },
            |_, window_cx| {
                window_cx.new(|_| MultiVideoDemo {
                    left: Lane {
                        player: left.player.clone(),
                    },
                    right: Lane {
                        player: right.player.clone(),
                    },
                    left_size,
                    right_size,
                })
            },
        )
        .expect("无法创建演示窗口");
        cx.activate(true);
    });
}
