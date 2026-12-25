//! 视频快捷键的纯逻辑：按键映射与 seek / 音量的边界计算。
//!
//! 事件绑定留在 `video()` 元素上；这里只做无头可测的判断与钳制，
//! 避免把 transport 语义散进渲染代码。

use std::time::Duration;

use rgpui::KeyDownEvent;

/// 左右方向键一次跳转的时长。
pub(crate) const SEEK_STEP: Duration = Duration::from_secs(5);

/// 上下方向键一次调整的音量。
pub(crate) const VOLUME_STEP: f32 = 0.1;

/// 视频元素支持的快捷键动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShortcutAction {
    /// 播放 / 暂停。
    TogglePlay,
    /// 后退一段。
    SeekBackward,
    /// 前进一段。
    SeekForward,
    /// 提高音量。
    VolumeUp,
    /// 降低音量。
    VolumeDown,
    /// 静音 / 取消静音。
    ToggleMute,
    /// 字幕开 / 关。
    ToggleSubtitles,
    /// 切到下一条字幕轨。
    NextSubtitleTrack,
    /// 切到下一条音轨。
    NextAudioTrack,
    /// 切换窗口全屏。
    ToggleFullscreen,
}

/// 把按键按下事件翻译成 transport 动作。
///
/// Ctrl / Alt / Win / 功能键组合让给宿主应用（例如 `Ctrl+F` 搜索），
/// 只有裸键（可带 Shift）才是视频快捷键。
pub(crate) fn shortcut_for(event: &KeyDownEvent) -> Option<ShortcutAction> {
    // 系统按键重复不当作多次快捷键，避免长按空格反复播放/暂停。
    if event.is_held {
        return None;
    }
    let keystroke = &event.keystroke;
    if keystroke.modifiers.control
        || keystroke.modifiers.alt
        || keystroke.modifiers.platform
        || keystroke.modifiers.function
    {
        return None;
    }
    match keystroke.key.as_str() {
        "space" => Some(ShortcutAction::TogglePlay),
        "left" => Some(ShortcutAction::SeekBackward),
        "right" => Some(ShortcutAction::SeekForward),
        "up" => Some(ShortcutAction::VolumeUp),
        "down" => Some(ShortcutAction::VolumeDown),
        "m" => Some(ShortcutAction::ToggleMute),
        // Shift+C 切下一条字幕轨，C 开关字幕
        "c" if keystroke.modifiers.shift => Some(ShortcutAction::NextSubtitleTrack),
        "c" => Some(ShortcutAction::ToggleSubtitles),
        "a" => Some(ShortcutAction::NextAudioTrack),
        "f" => Some(ShortcutAction::ToggleFullscreen),
        _ => None,
    }
}

/// 在当前位置上叠加 `delta_secs`，钳制到 `0..=duration`。
/// 无总长的流只钳制下界，避免把直播回退到负时间。
pub(crate) fn seek_target(
    position: Duration,
    duration: Option<Duration>,
    delta_secs: f64,
) -> Duration {
    let target = (position.as_secs_f64() + delta_secs).max(0.0);
    let target = match duration {
        Some(duration) => target.min(duration.as_secs_f64()),
        None => target,
    };
    Duration::from_secs_f64(target)
}

/// 在现有音量上叠加步长，钳制到 `0.0..=1.0`。
pub(crate) fn volume_after_delta(volume: f32, delta: f32) -> f32 {
    (volume + delta).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgpui::{KeyDownEvent, Keystroke, Modifiers};

    fn key_event(key: &str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::default(),
                key: key.to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        }
    }

    fn modified_event(key: &str, control: bool) -> KeyDownEvent {
        let mut event = key_event(key);
        event.keystroke.modifiers.control = control;
        event
    }

    fn shift_event(key: &str) -> KeyDownEvent {
        let mut event = key_event(key);
        event.keystroke.modifiers.shift = true;
        event
    }

    #[test]
    fn maps_transport_and_fullscreen_keys() {
        assert_eq!(
            shortcut_for(&key_event("space")),
            Some(ShortcutAction::TogglePlay)
        );
        assert_eq!(
            shortcut_for(&key_event("left")),
            Some(ShortcutAction::SeekBackward)
        );
        assert_eq!(
            shortcut_for(&key_event("right")),
            Some(ShortcutAction::SeekForward)
        );
        assert_eq!(
            shortcut_for(&key_event("up")),
            Some(ShortcutAction::VolumeUp)
        );
        assert_eq!(
            shortcut_for(&key_event("down")),
            Some(ShortcutAction::VolumeDown)
        );
        assert_eq!(
            shortcut_for(&key_event("m")),
            Some(ShortcutAction::ToggleMute)
        );
        assert_eq!(
            shortcut_for(&key_event("f")),
            Some(ShortcutAction::ToggleFullscreen)
        );
        assert_eq!(
            shortcut_for(&key_event("c")),
            Some(ShortcutAction::ToggleSubtitles)
        );
        assert_eq!(
            shortcut_for(&shift_event("c")),
            Some(ShortcutAction::NextSubtitleTrack)
        );
        assert_eq!(
            shortcut_for(&key_event("a")),
            Some(ShortcutAction::NextAudioTrack)
        );
    }

    #[test]
    fn leaves_modified_unknown_and_repeated_keys_alone() {
        assert_eq!(shortcut_for(&modified_event("space", true)), None);
        assert_eq!(shortcut_for(&key_event("enter")), None);
        let mut held = key_event("space");
        held.is_held = true;
        assert_eq!(shortcut_for(&held), None);
    }

    #[test]
    fn seek_clamps_to_stream_bounds() {
        let duration = Some(Duration::from_secs(30));
        assert_eq!(
            seek_target(Duration::from_secs(2), duration, -5.0),
            Duration::ZERO
        );
        assert_eq!(
            seek_target(Duration::from_secs(28), duration, 5.0),
            Duration::from_secs(30)
        );
        assert_eq!(
            seek_target(Duration::from_secs(4), duration, 5.0),
            Duration::from_secs(9)
        );
        // 没有总长的流不设上界，但仍不能退到负时间。
        assert_eq!(
            seek_target(Duration::from_secs(1), None, -5.0),
            Duration::ZERO
        );
        assert_eq!(
            seek_target(Duration::from_secs(1), None, 5.0),
            Duration::from_secs(6)
        );
    }

    #[test]
    fn volume_steps_are_clamped() {
        assert_eq!(volume_after_delta(0.95, VOLUME_STEP), 1.0);
        assert_eq!(volume_after_delta(0.05, -VOLUME_STEP), 0.0);
        assert_eq!(volume_after_delta(0.5, VOLUME_STEP), 0.6);
    }
}
