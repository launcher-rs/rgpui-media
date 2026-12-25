//! ruzora 音频资源库：`AudioSourceId` → 解码后 PCM / 流式句柄的注册与卸载。
//!
//! 本模块在 `ruzora-resources` feature 下启用，封装 `ruzora_audio::AudioRegistry`：
//!
//! - 短音效：`register_pcm` **或** `preload_file` 把整段 PCM 常驻内存，触发延迟最低；
//! - 长 BGM：`register_file` / `register_bytes` 注册流式重开工厂，每个语音独立解码，
//!   不把整条音轨驻留内存；
//! - 卸载：`unregister` 遇到仍有活跃语音的资源会拒绝，`force_unregister` 立即摘除表项，
//!   已分配的语音仍可播完并在最后一个语音释放后自动回收解码状态。
//!
//! 本模块只负责资源侧；把注册表里的资源拉成语音并由声卡输出由
//! [`crate::CpalRuzoraBackend`]（`cpal-backend` feature）完成。

use std::path::Path;
use std::sync::Arc;

use ruzora_audio::AudioRegistry;

use crate::error::AudioError;
use crate::ids::AudioSourceId;

/// 已注册资源的只读元信息（加载校验与诊断用）。
#[derive(Clone, Debug, PartialEq)]
pub struct AudioSourceInfo {
    /// 源采样率（Hz）。
    pub sample_rate: u32,
    /// 源声道数。
    pub channels: u32,
    /// 时长（秒）；容器未声明时为 `None`。
    pub duration_secs: Option<f64>,
    /// 是否流式资源（`true` = 按需解码；`false` = 常驻 PCM）。
    pub streaming: bool,
    /// 当前仍活跃的语音数。
    pub active_voices: usize,
}

/// 音频资源库：管理 [`AudioSourceId`] 到解码 PCM / 流式源的映射。
///
/// 内部使用 `Mutex` 保护资源表，可在 UI 线程与音频线程之间共享；
/// 资源与语音解耦，卸载资源不会影响已经分配出去的语音（除非使用非强制 `unregister`）。
#[derive(Debug, Default)]
pub struct AudioLibrary {
    registry: AudioRegistry,
}

impl AudioLibrary {
    /// 新建空资源库。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册已经解码好的交错 f32 PCM（短音效 / 程序化合成音）。
    ///
    /// `samples.len()` 必须是 `channels` 的整数倍。
    pub fn register_pcm(
        &self,
        id: impl Into<AudioSourceId>,
        samples: Vec<f32>,
        sample_rate: u32,
        channels: u32,
    ) -> Result<(), AudioError> {
        let id = id.into();
        self.registry
            .register_pcm(to_ruzora_id(&id), samples, sample_rate, channels)
            .map_err(map_ruzora_error)
    }

    /// 注册文件流式资源：每个语音独立打开并解码，适合长 BGM 与多语音复用。
    pub fn register_file(
        &self,
        id: impl Into<AudioSourceId>,
        path: impl AsRef<Path>,
    ) -> Result<(), AudioError> {
        let id = id.into();
        self.registry
            .register_file(to_ruzora_id(&id), path)
            .map_err(map_ruzora_error)
    }

    /// 注册内存字节流式资源：行为与 [`Self::register_file`] 相同，不落盘。
    pub fn register_bytes(
        &self,
        id: impl Into<AudioSourceId>,
        bytes: Arc<[u8]>,
    ) -> Result<(), AudioError> {
        let id = id.into();
        self.registry
            .register_bytes(to_ruzora_id(&id), bytes)
            .map_err(map_ruzora_error)
    }

    /// 把整个媒体文件解码为常驻 PCM 并注册（适合短音效，触发不再解码）。
    ///
    /// 解码与注册由 ruzora 的 `register_file_as_pcm` 完成；长音轨请改用
    /// [`Self::register_file`] 流式播放，避免一次性占满内存。
    pub fn preload_file(
        &self,
        id: impl Into<AudioSourceId>,
        path: impl AsRef<Path>,
    ) -> Result<(), AudioError> {
        let id = id.into();
        self.registry
            .register_file_as_pcm(to_ruzora_id(&id), path)
            .map_err(map_ruzora_error)
    }

    /// 把整段内存音频解码为常驻 PCM 并注册（行为与 [`Self::preload_file`] 相同，不落盘）。
    pub fn preload_bytes(
        &self,
        id: impl Into<AudioSourceId>,
        bytes: Arc<[u8]>,
    ) -> Result<(), AudioError> {
        let id = id.into();
        self.registry
            .register_bytes_as_pcm(to_ruzora_id(&id), bytes)
            .map_err(map_ruzora_error)
    }

    /// 卸载资源；仍有活跃语音时报错，避免正在播放的声音被悬空。
    pub fn unregister(&self, id: &AudioSourceId) -> Result<(), AudioError> {
        self.registry
            .unregister(&to_ruzora_id(id))
            .map_err(map_ruzora_error)
    }

    /// 强制卸载资源，返回卸载时仍在播放的语音数。
    ///
    /// 已分配的语音继续播完，并在最后一个语音释放后自动回收解码状态。
    pub fn force_unregister(&self, id: &AudioSourceId) -> Result<usize, AudioError> {
        self.registry
            .unregister_force(&to_ruzora_id(id))
            .map_err(map_ruzora_error)
    }

    /// 是否已注册指定资源。
    pub fn contains(&self, id: &AudioSourceId) -> bool {
        self.registry.contains(&to_ruzora_id(id))
    }

    /// 已注册资源数量。
    pub fn len(&self) -> usize {
        self.registry.len()
    }

    /// 资源库是否为空。
    pub fn is_empty(&self) -> bool {
        self.registry.is_empty()
    }

    /// 所有已注册资源标识。
    pub fn ids(&self) -> Vec<AudioSourceId> {
        self.registry
            .ids()
            .into_iter()
            .map(|id| AudioSourceId::new(id.as_str()))
            .collect()
    }

    /// 查询资源只读元信息；未注册返回 `None`。
    pub fn source_info(&self, id: &AudioSourceId) -> Option<AudioSourceInfo> {
        let info = self.registry.info(&to_ruzora_id(id))?;
        Some(AudioSourceInfo {
            sample_rate: info.sample_rate,
            channels: info.channels,
            duration_secs: info.duration,
            streaming: info.kind == "stream",
            active_voices: info.active_voices,
        })
    }

    /// 为指定资源分配一份 ruzora 流式语音（供 `CpalRuzoraBackend` 内部使用）。
    #[cfg(any(feature = "cpal-backend", test))]
    pub(crate) fn spawn_voice(
        &self,
        id: &AudioSourceId,
        params: ruzora_audio::VoiceParams,
    ) -> Result<ruzora_audio::AudioVoice, AudioError> {
        self.registry
            .spawn_voice(&to_ruzora_id(id), params)
            .map_err(map_ruzora_error)
    }

    /// 消费 ruzora 资源库积累的自然结束事件（后端用于避免内部事件队列无限增长）。
    #[cfg(feature = "cpal-backend")]
    pub(crate) fn take_finished(&self) -> Vec<ruzora_audio::VoiceId> {
        self.registry.take_finished()
    }
}

/// 把本 crate 的资源标识转换为 ruzora 的同名标识（两者刻意独立定义）。
fn to_ruzora_id(id: &AudioSourceId) -> ruzora_audio::AudioSourceId {
    ruzora_audio::AudioSourceId::new(id.as_str())
}

/// 把 ruzora 的错误统一映射为后端错误（调度层只认识 [`AudioError`]）。
fn map_ruzora_error(error: ruzora_audio::AudioError) -> AudioError {
    AudioError::Backend(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一段 16-bit 单声道 PCM WAV 字节（供无设备解码测试）。
    fn wav_mono(sample_rate: u32, samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    /// 生成带进程号与名称的临时文件路径，避免并行测试互相覆盖。
    fn temp_wav_path(tag: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("rgpui_audio_{}_{}.wav", std::process::id(), tag));
        path
    }

    #[test]
    fn pcm_lifecycle_and_unregister_guards_active_voice() {
        let library = AudioLibrary::new();
        let id = AudioSourceId::from("sfx/coin");
        let registered = library.register_pcm(id.clone(), vec![0.25; 480], 48_000, 1);
        assert!(registered.is_ok(), "注册 PCM 失败: {registered:?}");
        assert!(library.contains(&id));
        assert_eq!(library.len(), 1);
        assert_eq!(library.ids(), vec![id.clone()]);

        let info = library.source_info(&id);
        assert!(info.is_some());
        if let Some(info) = info {
            assert_eq!(info.sample_rate, 48_000);
            assert_eq!(info.channels, 1);
            assert!(!info.streaming);
            assert_eq!(info.active_voices, 0);
            // 480 个单声道样本 / 48 kHz = 0.01 秒。
            assert!((info.duration_secs.unwrap_or_default() - 0.01).abs() < 1e-6);
        }

        // 占用一个语音后，非强制卸载必须被拒绝。
        let spawned = library.spawn_voice(&id, ruzora_audio::VoiceParams::default());
        assert!(spawned.is_ok(), "分配语音失败: {spawned:?}");
        let Ok(voice) = spawned else { return };
        let blocked = library.unregister(&id);
        assert!(matches!(blocked, Err(AudioError::Backend(_))));
        assert_eq!(
            library.source_info(&id).map(|info| info.active_voices),
            Some(1)
        );

        drop(voice);
        let removed = library.unregister(&id);
        assert!(removed.is_ok(), "释放语音后卸载失败: {removed:?}");
        assert!(!library.contains(&id));
        assert!(library.is_empty());
    }

    #[test]
    fn preload_file_decodes_whole_file_to_pcm() {
        let path = temp_wav_path("preload");
        let wav = wav_mono(48_000, &[1_000, -1_000, 2_000, -2_000, 500, -500, 0, 0]);
        assert!(std::fs::write(&path, &wav).is_ok());

        let library = AudioLibrary::new();
        let id = AudioSourceId::from("sfx/preloaded");
        let result = library.preload_file(id.clone(), &path);
        let _ = std::fs::remove_file(&path);
        assert!(result.is_ok(), "预加载 WAV 失败: {result:?}");

        let info = library.source_info(&id);
        assert!(info.is_some());
        if let Some(info) = info {
            assert_eq!(info.sample_rate, 48_000);
            assert_eq!(info.channels, 1);
            assert!(!info.streaming);
            let duration = info.duration_secs.unwrap_or_default();
            // 8 帧 / 48 kHz ≈ 0.0001667 秒。
            assert!((duration - 8.0 / 48_000.0).abs() < 1e-6);
        }
    }

    #[test]
    fn preload_bytes_decodes_into_resident_pcm() {
        let wav = wav_mono(48_000, &[100; 960]);
        let library = AudioLibrary::new();
        let id = AudioSourceId::from("sfx/preloaded-bytes");
        let bytes: Arc<[u8]> = wav.into();
        let result = library.preload_bytes(id.clone(), bytes);
        assert!(result.is_ok(), "预加载内存 WAV 失败: {result:?}");

        let info = library.source_info(&id);
        assert!(info.is_some());
        if let Some(info) = info {
            assert_eq!(info.sample_rate, 48_000);
            assert_eq!(info.channels, 1);
            assert!(!info.streaming);
            let duration = info.duration_secs.unwrap_or_default();
            // 960 帧 / 48 kHz = 0.02 秒。
            assert!((duration - 0.02).abs() < 1e-6);
        }
    }

    #[test]
    fn register_file_and_bytes_are_streaming_resources() {
        let path = temp_wav_path("stream");
        let wav = wav_mono(44_100, &[100; 441]);
        assert!(std::fs::write(&path, &wav).is_ok());

        let library = AudioLibrary::new();
        let file_id = AudioSourceId::from("bgm/file");
        let file_result = library.register_file(file_id.clone(), &path);
        let _ = std::fs::remove_file(&path);
        assert!(file_result.is_ok(), "注册流式文件失败: {file_result:?}");
        assert_eq!(
            library.source_info(&file_id).map(|info| info.streaming),
            Some(true)
        );

        let bytes_id = AudioSourceId::from("bgm/bytes");
        let bytes: Arc<[u8]> = wav.into();
        let bytes_result = library.register_bytes(bytes_id.clone(), bytes);
        assert!(bytes_result.is_ok(), "注册字节流失败: {bytes_result:?}");
        assert_eq!(
            library.source_info(&bytes_id).map(|info| info.streaming),
            Some(true)
        );
        assert_eq!(library.len(), 2);

        // 强制卸载未知资源报错；强制卸载已有资源成功。
        let missing = library.force_unregister(&AudioSourceId::from("nope"));
        assert!(matches!(missing, Err(AudioError::Backend(_))));
        let forced = library.force_unregister(&file_id);
        assert!(forced.is_ok());
        assert!(!library.contains(&file_id));
        assert!(library.contains(&bytes_id));
    }
}
