//! 把内容尺寸等比缩放进可用区域，供示例与宿主按屏幕大小开窗。
//!
//! 视频原始尺寸可能远超显示器（4K 在 1080p 屏上会显示不全）。这里只做纯几何
//! 计算：保持宽高比、只缩小不放大，并把结果限制在可用区域内。不读平台状态，
//! 便于无头单测；窗口 chrome（标题、控制条、边距）由调用方从可用区域里先扣掉。

use rgpui::{Pixels, Size, size};

/// 把 `content` 等比缩放进 `available`，只缩小不放大。
///
/// - 两者宽高都为正有限值时生效；否则原样返回 `content`，避免产生 NaN 尺寸。
/// - 缩放后仍可能因浮点误差略超边界，故再逐维 `min` 一次保证严格不溢出。
pub fn fit_size(content: Size<Pixels>, available: Size<Pixels>) -> Size<Pixels> {
    let content_w = content.width.as_f32();
    let content_h = content.height.as_f32();
    let available_w = available.width.as_f32();
    let available_h = available.height.as_f32();

    let valid = [content_w, content_h, available_w, available_h]
        .iter()
        .all(|value| value.is_finite() && *value > 0.0);
    if !valid {
        return content;
    }

    let scale = (available_w / content_w)
        .min(available_h / content_h)
        .min(1.0);
    let fitted = size(content.width * scale, content.height * scale);
    fitted.min(&available)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgpui::px;

    #[test]
    fn four_k_shrinks_to_hd_and_keeps_aspect() {
        let fitted = fit_size(size(px(3840.0), px(2160.0)), size(px(1600.0), px(900.0)));
        assert_eq!(fitted, size(px(1600.0), px(900.0)));
    }

    #[test]
    fn scales_by_the_tighter_dimension() {
        // 超宽内容在窄窗口里按宽度缩放，高度按比例留白。
        let fitted = fit_size(size(px(3840.0), px(1080.0)), size(px(1600.0), px(900.0)));
        assert_eq!(fitted, size(px(1600.0), px(450.0)));
        // 竖屏内容按高度缩放。
        let fitted = fit_size(size(px(1080.0), px(3840.0)), size(px(1600.0), px(900.0)));
        assert_eq!(fitted, size(px(253.125), px(900.0)));
    }

    #[test]
    fn never_enlarges_small_content() {
        let fitted = fit_size(size(px(640.0), px(360.0)), size(px(1920.0), px(1080.0)));
        assert_eq!(fitted, size(px(640.0), px(360.0)));
    }

    #[test]
    fn invalid_dimensions_pass_through() {
        for available in [
            size(px(0.0), px(900.0)),
            size(px(1600.0), px(-1.0)),
            size(px(f32::NAN), px(900.0)),
        ] {
            let content = size(px(3840.0), px(2160.0));
            assert_eq!(fit_size(content, available), content);
        }
    }
}
