//! 音频解码层的客观验证（不需要声卡、不需要人耳）。
//!
//! 背景：「音轨能不能解」与「解出来的 PCM 对不对」是脱离声卡、用人耳之外手段
//! 可以断言的事实；即使输出层已接通（Android 走 cpal/AAudio），也需要这层先行的
//! 客观检查。本模块把这两件事收敛成一个 [`AudioDecodeReport`]：采样率、声道、
//! 样本数、解码时长、峰值、RMS、是否全为有限值。CI 用代码生成的 WAV 夹具验证
//! 解码管线；真机/本地可用 [`verify_file`] 跑真实 AAC 音轨，把报告写进日志做自动断言。
//!
//! 边界：本模块只证明「音轨可解且 PCM 合理」，不证明「有声音输出」——后者属于
//! 输出层（Android 真机由 `audio_flinger` 轨道记录背书）。见 `docs/android-device-report.md`。

use std::sync::Arc;

use ruzora_audio::AudioSource;

/// 一次完整解码的客观指标。所有字段都可机器断言，不依赖听感。
#[derive(Debug, Clone, PartialEq)]
pub struct AudioDecodeReport {
    /// 采样率（Hz）。
    pub sample_rate: u32,
    /// 声道数。
    pub channels: u32,
    /// 容器声明的音轨时长（秒）；容器未声明时为 `None`。
    pub declared_duration: Option<f64>,
    /// 解码得到的交错样本总数（= 帧数 × 声道数）。
    pub total_samples: usize,
    /// 解码得到的帧数（每声道一帧）。
    pub frames: usize,
    /// 由样本数反推的解码时长（秒）= 帧数 / 采样率。
    pub decoded_duration: f64,
    /// 峰值绝对值（0..=1 附近，取决于源）。
    pub peak: f32,
    /// 均方根（RMS），非零说明不是静音。
    pub rms: f64,
    /// 所有样本是否都是有限值（无 NaN/Inf）。
    pub all_finite: bool,
    /// 解码出的音频块数量。
    pub chunks: usize,
}

impl AudioDecodeReport {
    /// 从音频源完整解码一遍，汇总客观指标。
    pub fn from_source(source: &mut AudioSource) -> Result<Self, String> {
        let sample_rate = source.sample_rate();
        let channels = source.channels();
        let declared_duration = source.duration();

        let mut total_samples = 0usize;
        let mut sum_sq = 0.0f64;
        let mut peak = 0.0f32;
        let mut all_finite = true;
        let mut chunks = 0usize;

        while let Some(chunk) = source.next_chunk().map_err(|e| e.to_string())? {
            chunks += 1;
            total_samples += chunk.samples.len();
            for s in chunk.samples {
                if s.is_finite() {
                    let a = s.abs();
                    if a > peak {
                        peak = a;
                    }
                    sum_sq += f64::from(s) * f64::from(s);
                } else {
                    all_finite = false;
                }
            }
        }

        let frames = if channels == 0 {
            0
        } else {
            total_samples / channels as usize
        };
        let decoded_duration = if sample_rate == 0 {
            0.0
        } else {
            frames as f64 / f64::from(sample_rate)
        };
        let denominator = total_samples.max(1) as f64;
        let rms = (sum_sq / denominator).sqrt();

        Ok(Self {
            sample_rate,
            channels,
            declared_duration,
            total_samples,
            frames,
            decoded_duration,
            peak,
            rms,
            all_finite,
            chunks,
        })
    }

    /// 断言这份报告满足「解码层健康」的客观条件。
    ///
    /// 返回所有违反的条件（空表示通过），便于调用方一次性看到全部问题。
    pub fn violations(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.sample_rate == 0 {
            v.push("采样率为 0".into());
        }
        if self.channels == 0 {
            v.push("声道数为 0".into());
        }
        if self.chunks == 0 || self.total_samples == 0 {
            v.push("没有解出任何样本".into());
        }
        if !self.all_finite {
            v.push("解码结果含 NaN/Inf".into());
        }
        if self.rms <= 0.0 {
            v.push("RMS 为 0（解出的是静音）".into());
        }
        if let Some(declared) = self.declared_duration
            && declared > 0.0
        {
            // 解码时长与容器时长允许 ±10% 误差（尾部补齐/丢帧）。
            let tolerance = declared * 0.10;
            if (self.decoded_duration - declared).abs() > tolerance {
                v.push(format!(
                    "解码时长 {:.3}s 与容器声明 {:.3}s 偏差超过 10%",
                    self.decoded_duration, declared
                ));
            }
        }
        v
    }

    /// 是否通过全部客观检查。
    pub fn is_healthy(&self) -> bool {
        self.violations().is_empty()
    }

    /// 单行摘要，便于写进 logcat / CI 日志。
    pub fn summary(&self) -> String {
        format!(
            "音频解码验证: {}Hz/{}ch, {} 样本/{} 帧, {:.3}s, RMS={:.4}, peak={:.4}, chunks={}, finite={}, healthy={}",
            self.sample_rate,
            self.channels,
            self.total_samples,
            self.frames,
            self.decoded_duration,
            self.rms,
            self.peak,
            self.chunks,
            self.all_finite,
            self.is_healthy()
        )
    }
}

/// 从内存字节（WAV/AAC/MP3 等 symphonia 支持的容器）解码并汇总客观指标。
pub fn verify_bytes(bytes: Arc<[u8]>) -> Result<AudioDecodeReport, String> {
    let mut source = AudioSource::from_bytes(bytes).map_err(|e| e.to_string())?;
    AudioDecodeReport::from_source(&mut source)
}

/// 从文件解码并汇总客观指标（真机/本地跑真实音轨用）。
pub fn verify_file(path: impl AsRef<std::path::Path>) -> Result<AudioDecodeReport, String> {
    let mut source = AudioSource::open(path).map_err(|e| e.to_string())?;
    AudioDecodeReport::from_source(&mut source)
}

/// 生成一段 16-bit PCM WAV 字节：正弦波，用于零外部依赖的解码管线验证。
///
/// 参数决定可断言的客观指标：采样率、声道、每秒帧数 × 秒数 = 总帧数。
#[cfg(test)]
pub(crate) fn sine_wav_bytes(
    sample_rate: u32,
    channels: u16,
    frames: usize,
    freq_hz: f64,
) -> Vec<u8> {
    let bits_per_sample = 16u16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_len = (frames * usize::from(block_align)) as u32;

    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());

    for i in 0..frames {
        let t = i as f64 / f64::from(sample_rate);
        let sample = (f64::sin(std::f64::consts::TAU * freq_hz * t) * 0.5) as f32;
        for _ in 0..channels {
            let pcm = (sample * 32767.0).clamp(-32768.0, 32767.0) as i16;
            wav.extend_from_slice(&pcm.to_le_bytes());
        }
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 解码管线客观验证：48kHz/立体声正弦波，解出的采样率、声道、样本数、
    /// 时长、RMS 必须可断言。零外部依赖，CI 可跑。
    #[test]
    fn decodes_sine_wav_with_objective_metrics() {
        let sample_rate = 48_000u32;
        let channels = 2u16;
        let frames = 48_000usize; // 1 秒
        let wav = sine_wav_bytes(sample_rate, channels, frames, 440.0);
        let result = verify_bytes(Arc::from(wav));
        assert!(result.is_ok(), "解码 WAV 失败: {result:?}");
        let Ok(report) = result else { return };

        assert_eq!(report.sample_rate, sample_rate);
        assert_eq!(report.channels, u32::from(channels));
        assert_eq!(report.total_samples, frames * usize::from(channels));
        assert!(report.decoded_duration > 0.99 && report.decoded_duration < 1.01);
        assert!(report.rms > 0.0, "正弦波不应解出静音");
        assert!(report.peak > 0.0 && report.peak <= 1.0);
        assert!(report.all_finite);
        assert!(report.is_healthy(), "violations={:?}", report.violations());
    }

    /// 静音 WAV 应被 violations 抓出（RMS=0），证明验证能区分「有数据」和「有声音」。
    #[test]
    fn silence_is_detected_as_unhealthy() {
        let wav = sine_wav_bytes(48_000, 1, 8_000, 0.0); // freq=0 → 全 0 样本
        let result = verify_bytes(Arc::from(wav));
        assert!(result.is_ok(), "解码静音 WAV 失败: {result:?}");
        let Ok(report) = result else { return };
        assert!(!report.is_healthy());
        assert!(
            report.violations().iter().any(|v| v.contains("RMS")),
            "应报告 RMS 为 0: {:?}",
            report.violations()
        );
    }

    /// 单声道 WAV 也能正确反映声道数（验证不是硬编码立体声）。
    #[test]
    fn mono_wav_reports_one_channel() {
        let wav = sine_wav_bytes(44_100, 1, 4_410, 440.0);
        let result = verify_bytes(Arc::from(wav));
        assert!(result.is_ok(), "解码单声道 WAV 失败: {result:?}");
        let Ok(report) = result else { return };
        assert_eq!(report.channels, 1);
        assert_eq!(report.sample_rate, 44_100);
        assert!(report.is_healthy(), "violations={:?}", report.violations());
    }
}
