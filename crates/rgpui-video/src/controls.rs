//! transport 条：画在 [`Player`] 之上的 HTML5 形状控制面。
//!
//! 这是默认的 transport 渲染，无头状态是 [`Transport`]；用户自定义的条读同一快照、
//! 画自己的像素即可。把它或 [`video_controls(player)`] 传给
//! [`Video::controls`](crate::Video::controls) 就能盖在画面上。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rgpui::{
    AnyElement, App, Bounds, Corners, Div, ElementId, Entity, EntityId, Icon, IconName,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Refineable, Sizable, Stateful, StatefulInteractiveElement, StyleRefinement,
    Styled, View, ViewElement, Window, canvas, div, fill, point, px, rgb, rgba, size, svg,
};

use crate::Player;

/// 音量按钮图标：有声（两道声波）。
const ICON_VOLUME_HIGH: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>"#;
/// 音量按钮图标：小音量（一道声波）。
const ICON_VOLUME_LOW: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/></svg>"#;
/// 音量按钮图标：静音（喇叭加叉）。
const ICON_VOLUME_MUTE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><line x1="22" x2="16" y1="9" y2="15"/><line x1="16" x2="22" y1="9" y2="15"/></svg>"#;

/// 控制条按钮里的图标颜色。
const ICON_COLOR: u32 = 0xe8e8ee;

/// 倍率档位，按从慢到快排列；倍率按钮点击后循环切到下一档。
const PLAYBACK_RATES: [f32; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

/// 下一档倍率；当前值不在档位表里时按 1.0 的位置往后切。
fn next_rate(current: f32) -> f32 {
    let index = PLAYBACK_RATES
        .iter()
        .position(|rate| (rate - current).abs() < 0.001)
        .unwrap_or(2);
    PLAYBACK_RATES[(index + 1) % PLAYBACK_RATES.len()]
}

/// 倍率按钮文字：整数倍不带小数（`1x`），小数保留原样（`1.25x`）。
fn rate_label(rate: f32) -> String {
    if (rate - rate.round()).abs() < 0.001 {
        format!("{}x", rate.round() as i32)
    } else {
        format!("{rate}x")
    }
}

/// 全屏按钮文字：已经全屏时给出退出入口。
fn fullscreen_label(is_fullscreen: bool) -> &'static str {
    if is_fullscreen {
        "退出全屏"
    } else {
        "全屏"
    }
}

/// [`Video::controls`](crate::Video::controls) 在画面上画什么。
///
/// `From` 实现让一个方法能接受 `true`、`false`、[`video_controls(player)`]（默认条），
/// 或任意 element——应用自建的控制实体，或一个裸 [`AnyElement`]。
pub enum Controls {
    /// 什么都不画。
    None,
    /// 默认 HTML5 条——有 player 实体可读时用 [`video_controls`]。
    Default,
    /// 调用方提供的 element，顶替默认条钉在底边。
    Custom(AnyElement),
}

impl From<bool> for Controls {
    fn from(show: bool) -> Self {
        if show {
            Controls::Default
        } else {
            Controls::None
        }
    }
}

impl From<AnyElement> for Controls {
    fn from(controls: AnyElement) -> Self {
        Controls::Custom(controls)
    }
}

impl<P: Player> From<VideoControls<P>> for Controls {
    fn from(controls: VideoControls<P>) -> Self {
        Controls::Custom(controls.into_any_element())
    }
}

impl<V: rgpui::Render> From<Entity<V>> for Controls {
    fn from(controls: Entity<V>) -> Self {
        Controls::Custom(controls.into_any_element())
    }
}

/// 播放器 transport 的快照——控制条的无头一半。
///
/// [`video_controls`] 读一个快照来画；用户自定义的条读同样的东西，画自己喜欢的样子，
/// 两者只在绘制上不同。用 [`Transport::read`] 取快照，再调用 [`Player`] 的 transport
/// 方法驱动回去。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transport {
    /// 播放是否在进行。
    pub playing: bool,
    /// 播放位置。
    pub position: Duration,
    /// 流的总长；不知道长度的流为 `None`。
    pub duration: Option<Duration>,
    /// 播放器是否接受 seek。
    pub seekable: bool,
    /// 音量，`0.0..=1.0`。
    pub volume: f32,
    /// 是否静音。
    pub muted: bool,
    /// 播放倍率，`1.0` 为正常速度。
    pub playback_rate: f32,
    /// `position / duration`，钳制在 `0.0..=1.0`；无总长时为 `0.0`。
    pub progress: f32,
}

impl Transport {
    /// 读 `player` 的 transport 快照。
    pub fn read<P: Player>(player: &Entity<P>, cx: &App) -> Self {
        let player = player.read(cx);
        let position = player.position();
        let duration = player.duration();
        let progress = duration
            .filter(|duration| !duration.is_zero())
            .map(|duration| (position.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        Self {
            playing: player.is_playing(),
            position,
            duration,
            seekable: player.is_seekable(),
            volume: player.volume(),
            muted: player.is_muted(),
            playback_rate: player.playback_rate(),
            progress,
        }
    }
}

/// transport 条，由 [`video_controls`] 构造。
pub struct VideoControls<P: Player> {
    player: Entity<P>,
    style: StyleRefinement,
}

/// 为 `player` 造一条 transport 条：播放/暂停、拖动轨、时间码。
///
/// 它读的实体 notify 时会重绘，因为 render 期间读取就把外层视图标记为访问者。
/// 传给 [`Video::controls`](crate::Video::controls) 画在画面上，或用
/// [`Video::overlay`](crate::Video::overlay) 自由放置；也可以自己从 [`Transport`] 造一条。
pub fn video_controls<P: Player>(player: Entity<P>) -> VideoControls<P> {
    VideoControls {
        player,
        style: StyleRefinement::default(),
    }
}

impl<P: Player> Styled for VideoControls<P> {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl<P: Player> IntoElement for VideoControls<P> {
    type Element = ViewElement<VideoControls<P>>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

impl<P: Player> View for VideoControls<P> {
    fn entity_id(&self) -> Option<EntityId> {
        // 刻意无状态：画面已持有实体 id，两个以同一实体为 key 的视图不能是兄弟。
        None
    }

    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let VideoControls { player, style } = self;
        let id = player.entity_id().as_u64();
        let transport = Transport::read(&player, cx);
        let icon_color = rgb(ICON_COLOR);

        let toggle = player.clone();
        let mute = player.clone();
        let rate_player = player.clone();
        let timecode = format!(
            "{} / {}",
            timecode(transport.position),
            transport
                .duration
                .map(timecode)
                .unwrap_or_else(|| "--:--".to_owned()),
        );

        let mut bar = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            // 半透明，让画面透过条读出来——HTML5 条压在画面上的那层薄幕。
            .bg(rgba(0x101014a6))
            .text_color(rgb(0xd8d8e0))
            .text_sm()
            .child(
                control_button(ElementId::NamedInteger("video-controls-play".into(), id))
                    .w(px(34.0))
                    .child(
                        Icon::new(if transport.playing {
                            IconName::Pause
                        } else {
                            IconName::Play
                        })
                        .with_size(px(14.0))
                        .text_color(icon_color),
                    )
                    .on_click(move |_, _window, cx| {
                        toggle.update(cx, |player, cx| {
                            player.toggle();
                            cx.notify();
                        });
                    }),
            );

        // 轨按总长量进度。没有总长的源（未结束前无界的裸基本流）给个占位，
        // 让条保持布局，也不至于报一个流给不出的位置。
        if transport.duration.is_some() {
            bar = bar.child(rail(
                player.clone(),
                id,
                transport.progress,
                transport.seekable,
            ));
        } else {
            bar = bar.child(div().flex_1());
        }
        bar = bar.child(div().min_w(px(104.0)).text_right().child(timecode));

        // 声音：喇叭图标按钮（点击静音/取消静音）+ 音量滑轨（点击或拖动写回音量）。
        let silent = transport.muted || transport.volume <= 0.0;
        let volume_icon = if silent {
            ICON_VOLUME_MUTE
        } else if transport.volume < 0.5 {
            ICON_VOLUME_LOW
        } else {
            ICON_VOLUME_HIGH
        };
        bar = bar
            .child(
                control_button(ElementId::NamedInteger("video-controls-mute".into(), id))
                    .child(
                        svg()
                            .data(volume_icon)
                            .size(px(14.0))
                            .text_color(icon_color),
                    )
                    .on_click(move |_, _window, cx| {
                        mute.update(cx, |player, cx| {
                            let muted = !player.is_muted();
                            player.set_muted(muted);
                            cx.notify();
                        });
                    }),
            )
            .child(volume_slider(player, id, transport.volume))
            .child(
                control_button(ElementId::NamedInteger("video-controls-rate".into(), id))
                    .min_w(px(38.0))
                    .child(rate_label(transport.playback_rate))
                    .on_click(move |_, _window, cx| {
                        rate_player.update(cx, |player, cx| {
                            player.set_playback_rate(next_rate(player.playback_rate()));
                            cx.notify();
                        });
                    }),
            )
            .child(
                control_button(ElementId::NamedInteger(
                    "video-controls-fullscreen".into(),
                    id,
                ))
                .min_w(px(48.0))
                .child(fullscreen_label(window.is_fullscreen()))
                .on_click(move |_, window, _cx| {
                    window.toggle_fullscreen();
                    // 按钮文字要跟随窗口状态，不能等下一次播放器心跳。
                    window.refresh();
                }),
            );

        bar.style().refine(&style);
        bar
    }
}

/// 控制条上的小按钮底样式：圆角深底、悬停提亮，图标/文字居中。
fn control_button(id: ElementId) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(24.0))
        .min_w(px(30.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(rgb(0x2e2e38))
        .hover(|style| style.bg(rgb(0x44444f)))
        .cursor_pointer()
        .text_color(rgb(ICON_COLOR))
}

/// 音量滑轨：点击或拖动把 `0.0..=1.0` 写回播放器，并取消静音（拖到 0 视为静音）。
///
/// 与进度轨一样用 canvas 画轨道/填充/滑块，拖动期间由绘制期注册的整窗口鼠标监听追踪。
fn volume_slider<P: Player>(player: Entity<P>, id: u64, volume: f32) -> impl IntoElement {
    let bounds: Rc<Cell<(f32, f32)>> = Rc::new(Cell::new((0.0, 1.0)));
    let dragging = Rc::new(Cell::new(false));
    let recorded = bounds.clone();
    let grabbed_bounds = bounds.clone();
    let grabbed_drag = dragging.clone();
    let grabbed_player = player.clone();

    let paint_bounds = bounds;
    let paint_drag = dragging;
    let paint_player = player;

    div()
        .id(ElementId::NamedInteger("video-controls-volume".into(), id))
        .relative()
        .w(px(64.0))
        .h(px(20.0))
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, _window, cx| {
                grabbed_drag.set(true);
                set_volume_at(
                    &grabbed_player,
                    &grabbed_bounds,
                    f32::from(event.position.x),
                    cx,
                );
            },
        )
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _cx| {
                    recorded.set((f32::from(bounds.origin.x), f32::from(bounds.size.width)));
                    let center_y = bounds.origin.y + bounds.size.height / 2.0;
                    let bar_h = 4.0;
                    let bar_y = center_y - px(bar_h / 2.0);
                    let radius = Corners::all(px(bar_h / 2.0));

                    window.paint_quad(
                        fill(
                            Bounds {
                                origin: point(bounds.origin.x, bar_y),
                                size: size(bounds.size.width, px(bar_h)),
                            },
                            rgb(0x2c2c34),
                        )
                        .corner_radii(radius),
                    );

                    let filled = f32::from(bounds.size.width) * volume.clamp(0.0, 1.0);
                    if filled > 0.0 {
                        window.paint_quad(
                            fill(
                                Bounds {
                                    origin: point(bounds.origin.x, bar_y),
                                    size: size(px(filled), px(bar_h)),
                                },
                                rgb(0x4a9eff),
                            )
                            .corner_radii(radius),
                        );
                    }

                    let thumb_r = 4.0;
                    let thumb_x = bounds.origin.x + px(filled);
                    window.paint_quad(
                        fill(
                            Bounds {
                                origin: point(thumb_x - px(thumb_r), center_y - px(thumb_r)),
                                size: size(px(thumb_r * 2.0), px(thumb_r * 2.0)),
                            },
                            rgb(0xf0f0f5),
                        )
                        .corner_radii(Corners::all(px(thumb_r))),
                    );

                    let moving_drag = paint_drag.clone();
                    let moving_bounds = paint_bounds.clone();
                    let moving_player = paint_player.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, _phase, _window, cx| {
                        if event.pressed_button == Some(MouseButton::Left) && moving_drag.get() {
                            set_volume_at(
                                &moving_player,
                                &moving_bounds,
                                f32::from(event.position.x),
                                cx,
                            );
                        }
                    });

                    let released = paint_drag;
                    window.on_mouse_event(move |event: &MouseUpEvent, _phase, _window, _cx| {
                        if event.button == MouseButton::Left {
                            released.set(false);
                        }
                    });
                },
            )
            .size_full(),
        )
}

/// 把 `x` 落在的分数位置写回音量；拖到零同时静音，否则取消静音。
fn set_volume_at<P: Player>(
    player: &Entity<P>,
    bounds: &Rc<Cell<(f32, f32)>>,
    x: f32,
    cx: &mut App,
) {
    let (origin, width) = bounds.get();
    let fraction = ((x - origin) / width.max(1.0)).clamp(0.0, 1.0);
    player.update(cx, |player, cx| {
        player.set_volume(fraction);
        player.set_muted(fraction <= 0.0);
        cx.notify();
    });
}

/// 拖动轨：一个 canvas 画轨道、已播填充和滑块，覆盖一个把按下/拖动/抬起转成 seek
/// 的抓取区。
///
/// 按下开始拖动并暂停；按住时移动是**整窗口**追踪，而非只在细条上——拖到条上方
/// 很远仍继续，抬起时在哪里都结束。两者都来自绘制期注册的 [`Window::on_mouse_event`]
/// 监听，按构造就是整窗口的，无需指针捕获；轨的 x 从 canvas 记录的边界读取。
fn rail<P: Player>(player: Entity<P>, id: u64, progress: f32, seekable: bool) -> impl IntoElement {
    let bounds: Rc<Cell<(f32, f32)>> = Rc::new(Cell::new((0.0, 1.0)));
    let recorded = bounds.clone();
    let grabbed = bounds.clone();
    let tracked = bounds;

    let grab_player = player.clone();
    let paint_player = player;

    let mut rail = div()
        .id(ElementId::NamedInteger("video-controls-rail".into(), id))
        .relative()
        .flex_1()
        .h(px(20.0));

    if seekable {
        rail = rail.cursor_pointer().on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, _window, cx| {
                let x = f32::from(event.position.x);
                let (origin, width) = grabbed.get();
                let fraction = ((x - origin) / width.max(1.0)).clamp(0.0, 1.0);
                grab_player.update(cx, |player, cx| {
                    player.scrub_started();
                    if let Some(duration) = player.duration() {
                        player.seek(duration.mul_f32(fraction));
                    }
                    cx.notify();
                });
            },
        );
    }

    rail.child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _cx| {
                recorded.set((f32::from(bounds.origin.x), f32::from(bounds.size.width)));

                let center_y = bounds.origin.y + bounds.size.height / 2.0;
                let bar_h = 4.0;
                let bar_y = center_y - px(bar_h / 2.0);
                let radius = Corners::all(px(bar_h / 2.0));

                window.paint_quad(
                    fill(
                        Bounds {
                            origin: point(bounds.origin.x, bar_y),
                            size: size(bounds.size.width, px(bar_h)),
                        },
                        rgb(0x2c2c34),
                    )
                    .corner_radii(radius),
                );

                let filled = f32::from(bounds.size.width) * progress.clamp(0.0, 1.0);
                if filled > 0.0 {
                    window.paint_quad(
                        fill(
                            Bounds {
                                origin: point(bounds.origin.x, bar_y),
                                size: size(px(filled), px(bar_h)),
                            },
                            rgb(0x4a9eff),
                        )
                        .corner_radii(radius),
                    );
                }

                let thumb_r = 5.0;
                let thumb_x = bounds.origin.x + px(filled);
                window.paint_quad(
                    fill(
                        Bounds {
                            origin: point(thumb_x - px(thumb_r), center_y - px(thumb_r)),
                            size: size(px(thumb_r * 2.0), px(thumb_r * 2.0)),
                        },
                        rgb(0xf0f0f5),
                    )
                    .corner_radii(Corners::all(px(thumb_r))),
                );

                if !seekable {
                    return;
                }

                let dragging = paint_player.clone();
                let dragging_bounds = tracked.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, _phase, _window, cx| {
                    if event.pressed_button == Some(MouseButton::Left)
                        && dragging.read(cx).scrubbing()
                    {
                        seek(&dragging, &dragging_bounds, f32::from(event.position.x), cx);
                    }
                });

                let released = paint_player;
                window.on_mouse_event(move |event: &MouseUpEvent, _phase, _window, cx| {
                    if event.button == MouseButton::Left {
                        released.update(cx, |player, cx| {
                            if player.scrubbing() {
                                player.scrub_ended();
                                cx.notify();
                            }
                        });
                    }
                });
            },
        )
        .size_full(),
    )
}

/// 把 `x` 落在的分数位置 seek 过去，用绘制期记录的轨边界。
fn seek<P: Player>(player: &Entity<P>, bounds: &Rc<Cell<(f32, f32)>>, x: f32, cx: &mut App) {
    let (origin, width) = bounds.get();
    let fraction = ((x - origin) / width.max(1.0)).clamp(0.0, 1.0);
    player.update(cx, |player, cx| {
        if let Some(duration) = player.duration() {
            player.seek(duration.mul_f32(fraction));
            cx.notify();
        }
    });
}

/// `M:SS`，一眼能读懂的时间码。
fn timecode(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::{fullscreen_label, next_rate, rate_label, timecode};
    use std::time::Duration;

    #[test]
    fn timecode_formats_minutes_and_seconds() {
        assert_eq!(timecode(Duration::ZERO), "0:00");
        assert_eq!(timecode(Duration::from_secs(65)), "1:05");
        assert_eq!(timecode(Duration::from_secs(600)), "10:00");
    }

    #[test]
    fn rates_cycle_through_supported_steps() {
        assert_eq!(next_rate(1.0), 1.25);
        assert_eq!(next_rate(2.0), 0.5);
        assert_eq!(next_rate(0.5), 0.75);
        // 不在档位表里：按 1.0 的下一档开始。
        assert_eq!(next_rate(9.0), 1.25);
    }

    #[test]
    fn rate_label_formats_integer_and_fractional() {
        assert_eq!(rate_label(1.0), "1x");
        assert_eq!(rate_label(1.5), "1.5x");
        assert_eq!(rate_label(0.75), "0.75x");
    }

    #[test]
    fn fullscreen_button_offers_the_reverse_action() {
        assert_eq!(fullscreen_label(false), "全屏");
        assert_eq!(fullscreen_label(true), "退出全屏");
    }
}
