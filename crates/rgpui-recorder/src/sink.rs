//! 录音落盘目标：WAV（16-bit PCM）与 ruzora 流式编码器（AAC / M4A / MP3）。

use std::fs::File;
use std::io::Write;
use std::path::Path;

use ruzora_transcode::{AudioEncoderConfig, create_audio_encoder};

use crate::config::{AudioFormat, RecorderError};
use crate::wav::WavWriter;

/// 录音落盘目标：按块写入 PCM，结束时冲刷编码器余量并封口。
pub(crate) trait AudioSink: Send {
    fn write(&mut self, samples: &[f32]) -> Result<(), RecorderError>;
    fn finish(&mut self) -> Result<(), RecorderError>;
}

/// WAV 落盘。
struct WavSink {
    writer: WavWriter,
}

impl AudioSink for WavSink {
    fn write(&mut self, samples: &[f32]) -> Result<(), RecorderError> {
        self.writer.write_f32(samples)
    }

    fn finish(&mut self) -> Result<(), RecorderError> {
        self.writer.finish()
    }
}

/// ruzora 流式编码器落盘（ADTS AAC / M4A / MP3）。
struct EncodedSink {
    encoder: Box<dyn ruzora_transcode::AudioEncoder>,
    file: File,
}

impl EncodedSink {
    fn write_packets(&mut self) -> Result<(), RecorderError> {
        for packet in self.encoder.drain() {
            self.file
                .write_all(&packet)
                .map_err(|error| RecorderError::Io(format!("写入编码数据失败: {error}")))?;
        }
        Ok(())
    }
}

impl AudioSink for EncodedSink {
    fn write(&mut self, samples: &[f32]) -> Result<(), RecorderError> {
        self.encoder
            .push_pcm(samples)
            .map_err(|error| RecorderError::Backend(format!("音频编码失败: {error}")))?;
        self.write_packets()
    }

    fn finish(&mut self) -> Result<(), RecorderError> {
        self.encoder
            .finish()
            .map_err(|error| RecorderError::Backend(format!("结束音频编码失败: {error}")))?;
        self.write_packets()?;
        self.file
            .flush()
            .map_err(|error| RecorderError::Io(format!("刷新录音文件失败: {error}")))
    }
}

/// 按输出格式创建落盘目标。
pub(crate) fn create_sink(
    path: &Path,
    format: AudioFormat,
    sample_rate: u32,
    channels: u16,
) -> Result<Box<dyn AudioSink>, RecorderError> {
    let codec = match format {
        AudioFormat::Wav => None,
        AudioFormat::Aac => Some("aac"),
        AudioFormat::M4a => Some("m4a"),
        AudioFormat::Mp3 => Some("mp3"),
    };
    let Some(codec) = codec else {
        return Ok(Box::new(WavSink {
            writer: WavWriter::create(path, sample_rate, channels)?,
        }));
    };
    let encoder = create_audio_encoder(&AudioEncoderConfig::new(
        codec,
        sample_rate,
        u32::from(channels),
    ))
    .map_err(|error| RecorderError::Backend(format!("创建音频编码器失败: {error}")))?;
    let file = File::create(path)
        .map_err(|error| RecorderError::Io(format!("创建录音文件失败: {error}")))?;
    Ok(Box::new(EncodedSink { encoder, file }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(sample_rate: u32, channels: u16, seconds: f32) -> Vec<f32> {
        let frames = (sample_rate as f32 * seconds) as usize;
        let mut out = Vec::with_capacity(frames * usize::from(channels));
        for frame in 0..frames {
            let t = frame as f32 / sample_rate as f32;
            let value = (t * 440.0 * std::f32::consts::TAU).sin() * 0.3;
            for _ in 0..channels {
                out.push(value);
            }
        }
        out
    }

    #[test]
    fn encoded_sinks_write_non_empty_files() {
        for (format, ext) in [
            (AudioFormat::Aac, "aac"),
            (AudioFormat::M4a, "m4a"),
            (AudioFormat::Mp3, "mp3"),
        ] {
            let path = std::env::temp_dir().join(format!("rgpui-recorder-sink-test.{ext}"));
            let created = create_sink(&path, format, 48_000, 2);
            assert!(created.is_ok(), "{format:?} 创建 sink 失败");
            let Ok(mut sink) = created else { continue };
            assert!(sink.write(&sine(48_000, 2, 0.2)).is_ok());
            assert!(sink.finish().is_ok());
            let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            assert!(size > 100, "{format:?} 输出过小: {size} 字节");
            let _ = std::fs::remove_file(&path);
        }
    }
}
