//! 录制配置、结果与错误类型。

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// 音频采集来源。
///
/// 设备变化是动态的：`SystemDefault` 与 `AllOutputs` 会在录制过程中持续重查设备列表，
/// 新出现的默认设备/输出设备会自动接入，消失的设备会从混音中移除。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioSource {
    /// 跟随系统默认输出设备（默认；默认设备切换时自动重绑到新设备）。
    SystemDefault,
    /// 录制所有输出设备的回环并混音（送到耳机/显示器都录得到）。
    AllOutputs,
    /// 录制系统默认麦克风（输入设备）。
    Microphone,
    /// 指定设备稳定 ID（输出设备走回环，输入设备走麦克风）。
    Device(String),
    /// 所有输出回环 + 所有输入设备一起混音。
    AllDevices,
}

impl AudioSource {
    /// 人类可读的来源说明（日志 / 错误信息用）。
    pub fn describe(&self) -> &'static str {
        match self {
            Self::SystemDefault => "跟随系统默认输出",
            Self::AllOutputs => "所有输出设备",
            Self::Microphone => "默认麦克风",
            Self::Device(_) => "指定设备",
            Self::AllDevices => "所有设备（含麦克风）",
        }
    }
}

/// 录音输出格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    /// 16-bit PCM WAV（无损，默认兜底）。
    Wav,
    /// ADTS AAC 裸流（`.aac`）。
    Aac,
    /// MP4 单音轨（`.m4a`）。
    M4a,
    /// MP3（`.mp3`）。
    Mp3,
}

impl AudioFormat {
    /// 文件扩展名（不含点）。
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Aac => "aac",
            Self::M4a => "m4a",
            Self::Mp3 => "mp3",
        }
    }

    /// 按输出路径扩展名推断格式；未知扩展名回退 WAV。
    pub fn from_path(path: &std::path::Path) -> Self {
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("aac") => Self::Aac,
            Some("m4a") | Some("mp4") => Self::M4a,
            Some("mp3") => Self::Mp3,
            _ => Self::Wav,
        }
    }
}

/// 一次音频录制的配置。
#[derive(Clone, Debug)]
pub struct AudioRecordConfig {
    /// 输出文件路径。
    pub output: PathBuf,
    /// 输出格式；`new` 会按路径扩展名自动推断。
    pub format: AudioFormat,
    /// 采集来源；默认跟随系统默认输出。
    pub source: AudioSource,
    /// 输出采样率（Hz）；默认 48 kHz。
    pub sample_rate: u32,
    /// 输出声道数；默认 2。
    pub channels: u16,
}

impl AudioRecordConfig {
    /// 以默认参数创建配置（48 kHz 立体声、跟随系统默认输出、格式按扩展名推断）。
    pub fn new(output: impl Into<PathBuf>) -> Self {
        let output = output.into();
        let format = AudioFormat::from_path(&output);
        Self {
            output,
            format,
            source: AudioSource::SystemDefault,
            sample_rate: 48_000,
            channels: 2,
        }
    }

    /// 设置输出格式（覆盖按扩展名推断的结果）。
    pub fn format(mut self, format: AudioFormat) -> Self {
        self.format = format;
        self
    }

    /// 设置采集来源。
    pub fn source(mut self, source: AudioSource) -> Self {
        self.source = source;
        self
    }

    /// 设置输出采样率。
    pub fn sample_rate(mut self, sample_rate: u32) -> Self {
        self.sample_rate = sample_rate;
        self
    }

    /// 设置输出声道数。
    pub fn channels(mut self, channels: u16) -> Self {
        self.channels = channels;
        self
    }

    /// 校验参数合法性。
    pub fn validate(&self) -> Result<(), RecorderError> {
        if self.sample_rate == 0 || self.sample_rate > 192_000 {
            return Err(RecorderError::Config(format!(
                "采样率非法: {}（应在 1..=192000）",
                self.sample_rate
            )));
        }
        if self.channels == 0 || self.channels > 8 {
            return Err(RecorderError::Config(format!(
                "声道数非法: {}（应在 1..=8）",
                self.channels
            )));
        }
        Ok(())
    }
}

/// 录制结束后返回的摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingSummary {
    /// 写入的文件路径。
    pub path: PathBuf,
    /// 实际写入时长。
    pub duration: Duration,
    /// 输出采样率。
    pub sample_rate: u32,
    /// 输出声道数。
    pub channels: u16,
    /// 录制过程中发生过的设备变更次数（新设备接入 / 旧设备移除）。
    pub device_switches: u32,
}

/// 录制错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecorderError {
    /// 配置非法。
    Config(String),
    /// 文件读写失败。
    Io(String),
    /// 音频后端（设备 / 采样流 / 重采样）失败。
    Backend(String),
    /// 当前平台未启用该能力。
    Unsupported(String),
}

impl fmt::Display for RecorderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "录制配置错误：{message}"),
            Self::Io(message) => write!(f, "录制 IO 错误：{message}"),
            Self::Backend(message) => write!(f, "录制后端错误：{message}"),
            Self::Unsupported(message) => write!(f, "录制不可用：{message}"),
        }
    }
}

impl std::error::Error for RecorderError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_48k_stereo_following_system_output() {
        let config = AudioRecordConfig::new("out.wav");
        assert_eq!(config.sample_rate, 48_000);
        assert_eq!(config.channels, 2);
        assert_eq!(config.source, AudioSource::SystemDefault);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validate_rejects_zero_or_extreme_format() {
        let mut config = AudioRecordConfig::new("out.wav");
        config.sample_rate = 0;
        assert!(matches!(config.validate(), Err(RecorderError::Config(_))));
        let mut config = AudioRecordConfig::new("out.wav");
        config.channels = 0;
        assert!(matches!(config.validate(), Err(RecorderError::Config(_))));
        let mut config = AudioRecordConfig::new("out.wav");
        config.sample_rate = 999_999;
        assert!(matches!(config.validate(), Err(RecorderError::Config(_))));
    }

    #[test]
    fn source_describe_is_human_readable() {
        assert_eq!(AudioSource::SystemDefault.describe(), "跟随系统默认输出");
        assert_eq!(AudioSource::Microphone.describe(), "默认麦克风");
        assert_eq!(
            AudioSource::Device("wasapi:abc".into()).describe(),
            "指定设备"
        );
    }

    #[test]
    fn audio_format_is_inferred_from_extension() {
        assert_eq!(
            AudioFormat::from_path(std::path::Path::new("out.m4a")),
            AudioFormat::M4a
        );
        assert_eq!(
            AudioFormat::from_path(std::path::Path::new("OUT.AAC")),
            AudioFormat::Aac
        );
        assert_eq!(
            AudioFormat::from_path(std::path::Path::new("out.mp3")),
            AudioFormat::Mp3
        );
        assert_eq!(
            AudioFormat::from_path(std::path::Path::new("out.txt")),
            AudioFormat::Wav
        );
        assert_eq!(
            AudioFormat::from_path(std::path::Path::new("out")),
            AudioFormat::Wav
        );
    }
}
