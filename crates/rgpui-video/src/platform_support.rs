//! 平台支持等级：让调用方在编译/运行期都能查询本组件在当前目标的能力。
//!
//! 与 `Cargo.toml` 的 `[package.metadata.rgpui.platforms]` 是同一份声明的两面：
//! metadata 给机器读（CI / 未来的 `rgpui doctor`），本模块给调用方在代码里读。
//! 两者必须一致，改动时同步更新。

/// 支持等级，与 `docs/plugin-platform-spec.md` 的四级定义一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportLevel {
    /// 功能完整，有真机/真环境验证记录。
    Full,
    /// 保证编译链接，不承诺功能。
    CompileOnly,
    /// API 存在，但明确降级为 no-op 或错误。
    Stub,
    /// 不支持。
    None,
}

/// 当前平台上本组件的支持摘要。
#[derive(Debug, Clone, Copy)]
pub struct PlatformSupport {
    /// 整体等级：核心功能（视频）的等级；局部缺口用 `capabilities` 细分。
    /// 例如未开 `linux-audio` 的 Linux 视频 full、音频 stub，整体仍记 full。
    pub level: SupportLevel,
    /// 该平台采用的解码/上传后端名。
    pub backend: &'static str,
    /// 视频帧来源能力。
    pub video: SupportLevel,
    /// 音频输出能力。
    pub audio: SupportLevel,
}

impl PlatformSupport {
    /// 本平台能否用内建的 `video().source(path)` 打开真实视频（而非降级空画面）。
    ///
    /// `compile-only` 也算——它表示解码路径已接通，只是尚未真机验证。
    pub fn has_native_source(self) -> bool {
        !matches!(self.video, SupportLevel::None | SupportLevel::Stub)
    }

    /// 本平台能否从内建播放器输出音频。
    pub fn has_audio(self) -> bool {
        self.audio == SupportLevel::Full
    }
}

/// 当前编译目标的支持情况，由 `cfg` 在编译期决定。
///
/// 调用方据此在构造视图前决定用 `source()` 还是自带 `player()` / `producer()`，
/// 避免「编译过了但黑屏」的猜测。
pub fn platform_support() -> PlatformSupport {
    #[cfg(target_os = "windows")]
    {
        PlatformSupport {
            level: SupportLevel::Full,
            backend: "ruzora-d3d11",
            video: SupportLevel::Full,
            audio: SupportLevel::Full,
        }
    }
    #[cfg(target_os = "linux")]
    {
        let audio = if cfg!(feature = "linux-audio") {
            SupportLevel::Full
        } else {
            SupportLevel::Stub
        };
        PlatformSupport {
            level: SupportLevel::Full,
            backend: "ruzora-wgpu-cpu",
            video: SupportLevel::Full,
            audio,
        }
    }
    #[cfg(target_os = "android")]
    {
        // 视频走与 Linux 相同的 ruzora + wgpu 同设备上传路径；音频走 cpal/AAudio。
        // 两项均已真机验证（见 docs/android-device-report.md）。
        PlatformSupport {
            level: SupportLevel::Full,
            backend: "ruzora-wgpu-cpu",
            video: SupportLevel::Full,
            audio: SupportLevel::Full,
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
    {
        PlatformSupport {
            level: SupportLevel::CompileOnly,
            backend: "none",
            video: SupportLevel::Stub,
            audio: SupportLevel::Stub,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SupportLevel, platform_support};

    #[test]
    fn support_matches_declared_metadata() {
        let support = platform_support();
        #[cfg(target_os = "windows")]
        {
            assert_eq!(support.level, SupportLevel::Full);
            assert_eq!(support.backend, "ruzora-d3d11");
            assert!(support.has_native_source());
            assert!(support.has_audio());
        }
        #[cfg(target_os = "linux")]
        {
            assert_eq!(support.level, SupportLevel::Full);
            assert_eq!(support.backend, "ruzora-wgpu-cpu");
            assert!(support.has_native_source());
            // 默认构建音频是 stub；linux-audio feature 打开后才是 full。
            assert_eq!(
                support.has_audio(),
                cfg!(feature = "linux-audio"),
                "音频等级必须随 linux-audio feature 变化"
            );
        }
        #[cfg(target_os = "android")]
        {
            // 视频走 Linux 同款 wgpu 路径，音频走 cpal/AAudio；两项均真机验证。
            assert_eq!(support.level, SupportLevel::Full);
            assert_eq!(support.video, SupportLevel::Full);
            assert_eq!(support.audio, SupportLevel::Full);
            assert!(support.has_native_source());
            assert!(support.has_audio());
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
        {
            assert_eq!(support.level, SupportLevel::CompileOnly);
            assert_eq!(support.video, SupportLevel::Stub);
            assert!(!support.has_native_source());
        }
    }
}
