//! 未启用 cpal 采集的平台存根：API 形状与真实实现一致，`record_audio` 返回明确错误。

use std::time::Duration;

use crate::config::{AudioRecordConfig, RecorderError, RecordingSummary};

/// 存根录音句柄：不会真正录制。
pub struct Recording;

impl Recording {
    /// 存根没有可停止的录音。
    pub fn stop(self) -> Result<RecordingSummary, RecorderError> {
        Err(RecorderError::Unsupported(
            "当前平台未启用音频采集".to_string(),
        ))
    }

    /// 存根时长为零。
    pub fn elapsed(&self) -> Duration {
        Duration::ZERO
    }

    /// 存根没有活跃设备。
    pub fn active_devices(&self) -> Vec<String> {
        Vec::new()
    }

    /// 存根永远不在录制。
    pub fn is_recording(&self) -> bool {
        false
    }
}

/// 当前平台未启用音频采集时，如实返回错误。
pub fn record_audio(_config: AudioRecordConfig) -> Result<Recording, RecorderError> {
    Err(RecorderError::Unsupported(
        "当前平台未启用音频采集（Linux 需 feature linux-audio 与 libasound2-dev）".to_string(),
    ))
}
