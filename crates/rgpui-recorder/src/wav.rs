//! 流式 WAV（16-bit PCM）写入：逐块落盘，结束时回填 RIFF/data 长度。

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

use crate::config::RecorderError;

/// WAV 头长度（44 字节）。
const HEADER_LEN: u32 = 44;

/// 流式 WAV 写入器。
pub(crate) struct WavWriter {
    file: File,
    sample_rate: u32,
    channels: u16,
    data_bytes: u32,
}

impl WavWriter {
    /// 创建文件并写入占位头；数据块大小在 [`finish`](Self::finish) 时回填。
    pub(crate) fn create(
        path: &Path,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self, RecorderError> {
        let mut file = File::create(path)
            .map_err(|error| RecorderError::Io(format!("创建录音文件失败: {error}")))?;
        write_header(&mut file, sample_rate, channels, 0)?;
        Ok(Self {
            file,
            sample_rate,
            channels,
            data_bytes: 0,
        })
    }

    /// 写入交错 f32 样本（还会钳制并转成 16-bit PCM）。
    pub(crate) fn write_f32(&mut self, samples: &[f32]) -> Result<(), RecorderError> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for &sample in samples {
            let value = if sample.is_finite() {
                (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
            } else {
                0
            };
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        self.file
            .write_all(&bytes)
            .map_err(|error| RecorderError::Io(format!("写入录音数据失败: {error}")))?;
        self.data_bytes = self.data_bytes.saturating_add(bytes.len() as u32);
        Ok(())
    }

    /// 回填文件头并结束写入。
    pub(crate) fn finish(&mut self) -> Result<(), RecorderError> {
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|error| RecorderError::Io(format!("回填 WAV 头失败: {error}")))?;
        write_header(
            &mut self.file,
            self.sample_rate,
            self.channels,
            self.data_bytes,
        )?;
        self.file
            .flush()
            .map_err(|error| RecorderError::Io(format!("刷新录音文件失败: {error}")))?;
        Ok(())
    }
}

/// 写一个完整的 44 字节 WAV 头（`data_bytes` 为数据块大小）。
fn write_header<W: Write>(
    writer: &mut W,
    sample_rate: u32,
    channels: u16,
    data_bytes: u32,
) -> Result<(), RecorderError> {
    let byte_rate = sample_rate
        .saturating_mul(u32::from(channels))
        .saturating_mul(2);
    let block_align = channels.saturating_mul(2);
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut header = Vec::with_capacity(HEADER_LEN as usize);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&riff_size.to_le_bytes());
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes()); // PCM
    header.extend_from_slice(&channels.to_le_bytes());
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&byte_rate.to_le_bytes());
    header.extend_from_slice(&block_align.to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_bytes.to_le_bytes());
    writer
        .write_all(&header)
        .map_err(|error| RecorderError::Io(format!("写入 WAV 头失败: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn writes_valid_wav_header_and_pcm_data() {
        let path = std::env::temp_dir().join("rgpui-recorder-wav-test.wav");
        let created = WavWriter::create(&path, 48_000, 2);
        assert!(created.is_ok());
        let Ok(mut writer) = created else { return };
        assert!(writer.write_f32(&[0.0, 0.5, -0.5, 1.0]).is_ok());
        assert!(writer.finish().is_ok());

        let read = fs::read(&path);
        let _ = fs::remove_file(&path);
        assert!(read.is_ok());
        let Ok(bytes) = read else { return };

        // 44 字节头 + 4 个 16-bit 样本。
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
            8
        );
        // 第 1 个样本 0.0 → 0，第 4 个样本 1.0 → 32767。
        let first = i16::from_le_bytes([bytes[44], bytes[45]]);
        let last = i16::from_le_bytes([bytes[50], bytes[51]]);
        assert_eq!(first, 0);
        assert_eq!(last, 32767);
    }

    #[test]
    fn non_finite_samples_become_silence() {
        let path = std::env::temp_dir().join("rgpui-recorder-wav-test-nan.wav");
        let created = WavWriter::create(&path, 48_000, 1);
        assert!(created.is_ok());
        let Ok(mut writer) = created else { return };
        assert!(writer.write_f32(&[f32::NAN, f32::INFINITY, 2.0]).is_ok());
        assert!(writer.finish().is_ok());
        let read = fs::read(&path);
        let _ = fs::remove_file(&path);
        assert!(read.is_ok());
        let Ok(bytes) = read else { return };
        let samples: Vec<i16> = bytes[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| i16::from_le_bytes(*chunk))
            .collect();
        assert_eq!(samples, vec![0, 0, 32767]);
    }
}
