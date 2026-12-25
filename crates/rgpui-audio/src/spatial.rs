//! 2D 声像：把 `pan` 映射为左右声道增益（equal-power 曲线）。

use std::f32::consts::FRAC_PI_4;

/// 等功率声像：把 `pan`（`-1.0` 全左 … `0.0` 居中 … `1.0` 全右）映射为
/// `[左声道增益, 右声道增益]`。
///
/// 曲线取四分之一周期（`cos` / `sin`）：居中时左右各约 `0.707`，扫到一侧时
/// 另一侧为 `0` 且左右增益平方和保持为 1，避免线性声像在中点响度塌陷（约 -3 dB）。
pub fn equal_power_gains(pan: f32) -> [f32; 2] {
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * FRAC_PI_4;
    [angle.cos(), angle.sin()]
}

/// 2D 声像器：保存归一化 `pan` 并提供等功率左右增益。
///
/// 纯数据、可复制；调用方在把声像写进 [`crate::AudioBackend::set_pan`] 或
/// [`crate::PlaybackParams::pan`] 时可随时用 [`Self::gains`] 计算左右增益。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spatial2D {
    pan: f32,
}

impl Spatial2D {
    /// 创建声像器（`pan` 会被钳制到 `-1..=1`）。
    pub fn new(pan: f32) -> Self {
        Self {
            pan: pan.clamp(-1.0, 1.0),
        }
    }

    /// 当前声像（`-1.0..=1.0`）。
    pub fn pan(&self) -> f32 {
        self.pan
    }

    /// 设置声像（越界钳制）。
    pub fn set_pan(&mut self, pan: f32) {
        self.pan = pan.clamp(-1.0, 1.0);
    }

    /// 当前声像对应的 `[左, 右]` 等功率增益。
    pub fn gains(&self) -> [f32; 2] {
        equal_power_gains(self.pan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 浮点接近断言。
    fn assert_near(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "期望 {expected}，实际 {actual}"
        );
    }

    #[test]
    fn center_pan_splits_equally_preserving_power() {
        let [left, right] = equal_power_gains(0.0);
        assert_near(left, std::f32::consts::FRAC_1_SQRT_2);
        assert_near(right, std::f32::consts::FRAC_1_SQRT_2);
        assert_near(left * left + right * right, 1.0);
    }

    #[test]
    fn hard_left_and_hard_right_favor_one_channel() {
        let [left, right] = equal_power_gains(-1.0);
        assert_near(left, 1.0);
        assert_near(right, 0.0);

        let [left, right] = equal_power_gains(1.0);
        assert_near(left, 0.0);
        assert_near(right, 1.0);
    }

    #[test]
    fn pan_out_of_range_is_clamped() {
        assert_eq!(equal_power_gains(-5.0), equal_power_gains(-1.0));
        assert_eq!(equal_power_gains(5.0), equal_power_gains(1.0));

        let spatial = Spatial2D::new(9.0);
        assert_eq!(spatial.pan(), 1.0);

        let mut spatial = Spatial2D::new(-9.0);
        assert_eq!(spatial.pan(), -1.0);
        spatial.set_pan(0.25);
        assert_eq!(spatial.pan(), 0.25);
    }

    #[test]
    fn mid_pan_keeps_power_constant_and_favors_one_side() {
        for pan in [-0.75_f32, -0.25, 0.25, 0.75] {
            let [left, right] = equal_power_gains(pan);
            assert_near(left * left + right * right, 1.0);
            if pan < 0.0 {
                assert!(left > right, "pan {pan} 应偏左");
            } else {
                assert!(right > left, "pan {pan} 应偏右");
            }
        }
    }
}
