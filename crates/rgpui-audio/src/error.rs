//! `rgpui-audio` 的错误类型。

use std::fmt;

/// 音频运行时的错误（纯数据结构，不依赖 `thiserror` 等外部库）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioError {
    /// 非法的参数值（音量、声像、时长等越界且无法钳制）。
    InvalidValue(String),
    /// 音频后端不可用或调用失败（设备缺失、解码错误等）。
    Backend(String),
}

impl fmt::Display for AudioError {
    /// 中文错误描述，含具体原因。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidValue(reason) => write!(f, "音频参数非法：{reason}"),
            Self::Backend(reason) => write!(f, "音频后端错误：{reason}"),
        }
    }
}

impl std::error::Error for AudioError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_display_with_category_and_reason() {
        let invalid = AudioError::InvalidValue("gain".into());
        assert_eq!(invalid.to_string(), "音频参数非法：gain");

        let backend = AudioError::Backend("无音频设备".into());
        assert_eq!(backend.to_string(), "音频后端错误：无音频设备");

        // 实现 std::error::Error，可直接 `?` 进入 anyhow / Box<dyn Error>。
        let boxed: Box<dyn std::error::Error> = Box::new(backend);
        assert!(boxed.to_string().contains("无音频设备"));
    }
}
