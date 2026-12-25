//! 混音总线：命名总线的音量、静音与感知音量曲线。

use std::collections::BTreeMap;

use crate::ids::BusId;

/// 命名混音总线：线性音量（`0..=1`）、静音开关与感知曲线。
///
/// 总线增益采用「音量平方」曲线：人耳对响度的感知接近对数，线性音量在低段变化
/// 过快；平方曲线在半程处约为 -12 dB，听感更自然（与 `rgpui-video` 的音频输出
/// 栈 `volume_gain()` 保持同一约定）。
#[derive(Clone, Debug, PartialEq)]
pub struct MixBus {
    id: BusId,
    volume: f32,
    muted: bool,
}

impl MixBus {
    /// 新建总线：默认线性音量 `1.0`、未静音。
    pub fn new(id: impl Into<BusId>) -> Self {
        Self {
            id: id.into(),
            volume: 1.0,
            muted: false,
        }
    }

    /// 总线标识。
    pub fn id(&self) -> &BusId {
        &self.id
    }

    /// 线性音量（`0.0..=1.0`）。
    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// 设置线性音量（越界钳制到 `0..=1`）。
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    /// 是否静音。
    pub fn is_muted(&self) -> bool {
        self.muted
    }

    /// 设置静音开关。
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// 总线实际输出的线性增益（音量平方曲线；静音时恒为 `0`）。
    pub fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume * self.volume
        }
    }
}

/// 总线组：按 [`BusId`] 管理多条 [`MixBus`]。
///
/// 未登记的总线按「默认满音量、未静音」处理（[`Self::gain_of`] 返回 `1.0`），
/// 新增总线名不需要预先注册。
#[derive(Clone, Debug, Default)]
pub struct Mixer {
    buses: BTreeMap<BusId, MixBus>,
}

impl Mixer {
    /// 新建空总线组。
    pub fn new() -> Self {
        Self::default()
    }

    /// 取得指定总线（不存在则创建，默认音量 1.0、未静音）。
    pub fn bus_mut(&mut self, id: impl Into<BusId>) -> &mut MixBus {
        let id = id.into();
        self.buses
            .entry(id.clone())
            .or_insert_with(|| MixBus::new(id))
    }

    /// 查询指定总线（未登记返回 `None`）。
    pub fn bus(&self, id: &BusId) -> Option<&MixBus> {
        self.buses.get(id)
    }

    /// 某总线的感知增益（未登记按满音量 `1.0`）。
    pub fn gain_of(&self, id: &BusId) -> f32 {
        self.buses.get(id).map_or(1.0, MixBus::gain)
    }

    /// 合成最终语音增益：总线增益 × 语音线性增益，并钳制到 `0..=1`。
    ///
    /// 供调用方在 [`crate::AudioBackend::play`] / `set_gain` 之前计算最终增益。
    pub fn mix_gain(&self, bus: &BusId, voice_gain: f32) -> f32 {
        (self.gain_of(bus) * voice_gain.clamp(0.0, 1.0)).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_defaults_to_full_volume_and_uses_square_curve() {
        let mut bus = MixBus::new("sfx");
        assert_eq!(bus.id().as_str(), "sfx");
        assert_eq!(bus.volume(), 1.0);
        assert!(!bus.is_muted());
        assert_eq!(bus.gain(), 1.0);

        // 半程线性音量经平方曲线 → 0.25。
        bus.set_volume(0.5);
        assert_eq!(bus.volume(), 0.5);
        assert_eq!(bus.gain(), 0.25);

        // 越界钳制。
        bus.set_volume(9.0);
        assert_eq!(bus.volume(), 1.0);
        bus.set_volume(-1.0);
        assert_eq!(bus.volume(), 0.0);
        assert_eq!(bus.gain(), 0.0);
    }

    #[test]
    fn muted_bus_has_zero_gain_regardless_of_volume() {
        let mut bus = MixBus::new("bgm");
        bus.set_muted(true);
        assert_eq!(bus.gain(), 0.0);
        bus.set_volume(0.8);
        assert_eq!(bus.gain(), 0.0);
        bus.set_muted(false);
        // 0.8 * 0.8 在 f32 下为 0.64000005，用容差断言。
        assert!((bus.gain() - 0.64).abs() < 1e-6);
    }

    #[test]
    fn mixer_creates_buses_on_demand_and_mixes_gain() {
        let mut mixer = Mixer::new();
        let sfx = BusId::from("sfx");

        // 未登记总线按满音量处理。
        assert!(mixer.bus(&sfx).is_none());
        assert_eq!(mixer.gain_of(&sfx), 1.0);

        mixer.bus_mut("sfx").set_volume(0.5);
        assert_eq!(mixer.gain_of(&sfx), 0.25);
        // 总线增益 0.25 × 语音增益 0.5 = 0.125。
        assert_eq!(mixer.mix_gain(&sfx, 0.5), 0.125);

        // 语音增益越界钳制。
        assert_eq!(mixer.mix_gain(&sfx, 10.0), 0.25);

        // 同一总线再次取得不重置配置。
        mixer.bus_mut("sfx").set_muted(true);
        assert_eq!(mixer.gain_of(&sfx), 0.0);
        assert!(mixer.bus(&sfx).is_some());
    }
}
