//! 音频运行时的基础标识类型。
//!
//! 全部使用 newtype 而不是裸 `String` / `u64`：调用点读得出「这是资源键、总线名还是
//! 语音句柄」，避免 `f(id, handle)` 这类相邻类型混传。

use std::fmt;

/// 音频资源标识（应用层自定义键，例如文件路径或资源表名）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AudioSourceId(String);

impl AudioSourceId {
    /// 由字符串构造资源标识。
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 返回底层字符串（用于日志与后端查找）。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for AudioSourceId {
    /// 由字符串切片构造资源标识。
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for AudioSourceId {
    /// 由 `String` 构造资源标识。
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl fmt::Display for AudioSourceId {
    /// 按原样输出资源键。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 混音总线标识（如 `bgm` / `sfx` / `voice`）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BusId(String);

impl BusId {
    /// 由字符串构造总线标识。
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 返回底层字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for BusId {
    /// 由字符串切片构造总线标识。
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for BusId {
    /// 由 `String` 构造总线标识。
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl fmt::Display for BusId {
    /// 按原样输出总线名。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 后端语音句柄：每次 [`crate::AudioBackend::play`] 由后端分配，
/// 用于停止语音或更新增益 / 声像。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VoiceId(u64);

impl VoiceId {
    /// 由后端编号构造句柄。
    pub fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 返回底层编号。
    pub fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for VoiceId {
    /// 以纯数字输出编号。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newtype_ids_round_trip_and_display() {
        let source = AudioSourceId::from("bgm/battle.ogg");
        assert_eq!(source.as_str(), "bgm/battle.ogg");
        assert_eq!(source.to_string(), "bgm/battle.ogg");

        let bus = BusId::new("sfx");
        assert_eq!(bus.as_str(), "sfx");
        assert_eq!(bus.to_string(), "sfx");

        let voice = VoiceId::new(42);
        assert_eq!(voice.raw(), 42);
        assert_eq!(voice.to_string(), "42");
    }

    #[test]
    fn ids_with_same_text_are_equal_and_distinct_types_are_not_confused() {
        let a: AudioSourceId = "x".into();
        let b: AudioSourceId = String::from("x").into();
        assert_eq!(a, b);
        // 类型不同无法直接比较，这本身由编译器保证；这里只固定相等语义。
        assert!(VoiceId::new(1) < VoiceId::new(2));
    }
}
