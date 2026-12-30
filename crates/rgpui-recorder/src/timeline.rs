//! 录音混音时间线。
//!
//! 每路采集源按稳定设备键维护一个 FIFO（已重采样为输出格式的交错样本）。
//! 渲染时按输出帧数把各源相加；某一路暂时没数据就补静音，所以设备消失、
//! 默认设备切换、新设备接入都不会让时间轴错位或卡住。

use std::collections::{HashMap, VecDeque};

/// 多路音频源的输出时间线。
pub(crate) struct MixTimeline {
    channels: usize,
    sources: HashMap<String, VecDeque<f32>>,
}

impl MixTimeline {
    pub(crate) fn new(channels: usize) -> Self {
        Self {
            channels: channels.max(1),
            sources: HashMap::new(),
        }
    }

    /// 推入某一路已转换到输出格式的样本（交错，长度须是声道数的整数倍）。
    pub(crate) fn push(&mut self, key: &str, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let queue = self.sources.entry(key.to_string()).or_default();
        queue.extend(samples.iter().copied());
    }

    /// 移除一路来源（设备消失 / 默认设备切换后旧源退出）。
    pub(crate) fn remove(&mut self, key: &str) {
        self.sources.remove(key);
    }

    /// 生成 `frames` 帧输出：各源相加，缺数据的部分补静音。
    pub(crate) fn render(&mut self, frames: usize, out: &mut Vec<f32>) {
        out.clear();
        out.resize(frames * self.channels, 0.0);
        for queue in self.sources.values_mut() {
            let take = queue.len().min(out.len());
            for (dst, sample) in out.iter_mut().zip(queue.drain(..take)) {
                *dst += sample;
            }
        }
    }

    /// 当前各源缓存的总帧数（诊断用）。
    #[cfg(test)]
    pub(crate) fn buffered_frames(&self) -> usize {
        self.sources.values().map(VecDeque::len).sum::<usize>() / self.channels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(timeline: &mut MixTimeline, frames: usize) -> Vec<f32> {
        let mut out = Vec::new();
        timeline.render(frames, &mut out);
        out
    }

    #[test]
    fn single_source_passes_through() {
        let mut timeline = MixTimeline::new(2);
        timeline.push("a", &[0.1, 0.2, 0.3, 0.4]);
        assert_eq!(render(&mut timeline, 2), vec![0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn empty_timeline_renders_silence() {
        let mut timeline = MixTimeline::new(2);
        assert_eq!(render(&mut timeline, 2), vec![0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn sources_are_summed_and_short_sources_are_zero_filled() {
        let mut timeline = MixTimeline::new(1);
        timeline.push("a", &[0.25, 0.5, 0.75]);
        timeline.push("b", &[0.25]);
        let out = render(&mut timeline, 3);
        assert_eq!(out, vec![0.5, 0.5, 0.75]);
        assert_eq!(timeline.buffered_frames(), 0);
    }

    #[test]
    fn leftover_samples_wait_for_next_render() {
        let mut timeline = MixTimeline::new(1);
        timeline.push("a", &[1.0, 2.0, 3.0]);
        assert_eq!(render(&mut timeline, 2), vec![1.0, 2.0]);
        assert_eq!(timeline.buffered_frames(), 1);
        assert_eq!(render(&mut timeline, 2), vec![3.0, 0.0]);
    }

    #[test]
    fn removing_a_source_drops_its_buffered_samples() {
        let mut timeline = MixTimeline::new(1);
        timeline.push("old", &[0.5, 0.5]);
        timeline.remove("old");
        timeline.push("new", &[0.25]);
        assert_eq!(render(&mut timeline, 2), vec![0.25, 0.0]);
    }
}
