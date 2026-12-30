//! 屏幕录制：RGBA 帧（可由 `rgpui::ScreenCaptureSource` 回调推入）→ H.264 → MP4；
//! 可选把音频采集（复用 [`crate::capture::AudioCapture`]）一起封装。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bytes::Bytes;
use rusty_aac::{AacEncoder, AacEncoderConfig};
use ruzora_codec::encoders::h264::{H264Encoder, H264EncoderConfig};
use ruzora_container::{
    Mp4Muxer, PassthroughMedia, annexb_to_avcc, build_h264_sample_entry, build_mp4a_sample_entry,
    is_idr_frame,
};
use ruzora_core::frame::{PixelFormat as CorePixelFormat, VideoFrame as CoreVideoFrame};
use ruzora_video::PixelFormat as RgbaPixelFormat;
use ruzora_video::VideoFrame as RgbaVideoFrame;

use crate::capture::{AudioCapture, Shared};
use crate::clock::RecordingClock;
use crate::config::{AudioSource, RecorderError, RecordingSummary};
use crate::frame::RgbaFrame;

/// 视频轨道时间基（90 kHz，MP4 常用）。
const VIDEO_TIMEBASE: u32 = 90_000;
/// 音画同录时音频轨固定 48 kHz 立体声。
const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_CHANNELS: u16 = 2;
/// 音频每块输出帧数（10 ms）。
const AUDIO_BLOCK_FRAMES: usize = 480;

/// 屏幕录制配置。
#[derive(Clone, Debug)]
pub struct ScreenRecordConfig {
    /// 输出 MP4 路径。
    pub output: PathBuf,
    /// 视频帧率（GOP 长度也按它计算）。
    pub fps: u32,
    /// 是否同时录制音频；`None` 为仅画面。
    pub audio: Option<AudioSource>,
}

impl ScreenRecordConfig {
    /// 以默认参数创建配置（30 fps、仅画面）。
    pub fn new(output: impl Into<PathBuf>) -> Self {
        Self {
            output: output.into(),
            fps: 30,
            audio: None,
        }
    }

    /// 设置帧率。
    pub fn fps(mut self, fps: u32) -> Self {
        self.fps = fps;
        self
    }

    /// 同时录制音频（来源与纯录音一致，支持热切换）。
    pub fn audio(mut self, source: AudioSource) -> Self {
        self.audio = Some(source);
        self
    }
}

/// 可移进屏幕采集回调的推帧句柄（`Clone + Send`）。
#[derive(Clone)]
pub struct FrameSink {
    tx: mpsc::Sender<RgbaFrame>,
}

impl FrameSink {
    /// 推入一帧；录制已停止时静默丢弃。
    pub fn push(&self, frame: RgbaFrame) {
        let _ = self.tx.send(frame);
    }
}

/// 一次正在进行的屏幕录制。
pub struct ScreenRecording {
    shared: Arc<Shared>,
    frame_tx: mpsc::Sender<RgbaFrame>,
    thread: Option<JoinHandle<Result<RecordingSummary, RecorderError>>>,
    started: Instant,
}

impl ScreenRecording {
    /// 开始录屏：视频经后台线程编码封装；`audio` 非空时同时采集声音。
    pub fn start(config: ScreenRecordConfig) -> Result<Self, RecorderError> {
        if config.fps == 0 || config.fps > 120 {
            return Err(RecorderError::Config(format!(
                "录屏帧率非法: {}（应在 1..=120）",
                config.fps
            )));
        }
        let (frame_tx, frame_rx) = mpsc::channel::<RgbaFrame>();
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            active: Mutex::new(Vec::new()),
            switches: AtomicU32::new(0),
        });
        let (init_tx, init_rx) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("rgpui-screen-recorder".to_string())
            .spawn(move || run_screen_recorder(config, frame_rx, thread_shared, init_tx))
            .map_err(|error| RecorderError::Backend(format!("启动录屏线程失败: {error}")))?;

        match init_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                let _ = thread.join();
                return Err(error);
            }
            Err(_) => {
                let _ = thread.join();
                return Err(RecorderError::Backend("录屏线程在初始化前退出".to_string()));
            }
        }

        Ok(Self {
            shared,
            frame_tx,
            thread: Some(thread),
            started: Instant::now(),
        })
    }

    /// 获取可移进 `rgpui::ScreenCaptureSource::stream` 回调的推帧句柄。
    pub fn frame_sink(&self) -> FrameSink {
        FrameSink {
            tx: self.frame_tx.clone(),
        }
    }

    /// 直接推入一帧（等价于 `frame_sink().push(...)`）。
    pub fn push_frame(&self, frame: RgbaFrame) {
        let _ = self.frame_tx.send(frame);
    }

    /// 停止录制并等待封口，返回录制摘要。
    pub fn stop(mut self) -> Result<RecordingSummary, RecorderError> {
        self.shared.stop.store(true, Ordering::Release);
        let Some(handle) = self.thread.take() else {
            return Err(RecorderError::Backend("录屏已停止".to_string()));
        };
        handle
            .join()
            .map_err(|_| RecorderError::Backend("录屏线程异常退出".to_string()))?
    }

    /// 已录制时长。
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// 是否仍在录制。
    pub fn is_recording(&self) -> bool {
        !self.shared.stop.load(Ordering::Relaxed)
    }

    /// 当前绑定的音频设备名（音画同录时随热插拔变化）。
    pub fn active_audio_devices(&self) -> Vec<String> {
        match self.shared.active.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

impl Drop for ScreenRecording {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// 录屏线程：收帧 → 编码 → 可选音频混音 → 写 MP4。
fn run_screen_recorder(
    config: ScreenRecordConfig,
    frame_rx: mpsc::Receiver<RgbaFrame>,
    shared: Arc<Shared>,
    init_tx: mpsc::Sender<Result<(), RecorderError>>,
) -> Result<RecordingSummary, RecorderError> {
    let clock = RecordingClock::new(AUDIO_SAMPLE_RATE);
    let mut audio = match &config.audio {
        Some(source) => match AudioCapture::open(
            source.clone(),
            AUDIO_SAMPLE_RATE,
            usize::from(AUDIO_CHANNELS),
            &shared,
        ) {
            Ok(capture) => Some(capture),
            Err(error) => {
                let _ = init_tx.send(Err(error.clone()));
                return Err(error);
            }
        },
        None => None,
    };
    let _ = init_tx.send(Ok(()));

    let mut pipeline: Option<VideoPipeline> = None;
    let mut audio_encoder: Option<AacTrackEncoder> = None;
    let mut rendered_audio: u64 = 0;
    let mut block: Vec<f32> = Vec::new();

    loop {
        let stopping = shared.stop.load(Ordering::Acquire);

        // 视频帧：从 channel 取出并编码。
        while let Ok(frame) = frame_rx.try_recv() {
            if pipeline.is_none() {
                pipeline = Some(VideoPipeline::new(&frame, config.fps)?);
            }
            if let Some(pipe) = pipeline.as_mut() {
                pipe.push_frame(&frame, clock.video_ticks(VIDEO_TIMEBASE))?;
            }
        }

        // 音频：采集 + 混音 + AAC 编码写进同一个 muxer。
        if let (Some(capture), Some(pipe)) = (audio.as_mut(), pipeline.as_mut()) {
            capture.poll();
            if audio_encoder.is_none() {
                audio_encoder = Some(AacTrackEncoder::new(
                    &mut pipe.muxer,
                    AUDIO_SAMPLE_RATE,
                    AUDIO_CHANNELS,
                )?);
            }
            if let Some(encoder) = audio_encoder.as_mut() {
                let due = clock.audio_frames();
                while rendered_audio + AUDIO_BLOCK_FRAMES as u64 <= due {
                    capture.render(AUDIO_BLOCK_FRAMES, &mut block);
                    encoder.push(&mut pipe.muxer, &block)?;
                    rendered_audio += AUDIO_BLOCK_FRAMES as u64;
                }
            }
        }

        if stopping {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    // 收尾：补齐音频尾块、冲刷音频/视频编码器。
    if let (Some(capture), Some(pipe)) = (audio.as_mut(), pipeline.as_mut()) {
        capture.poll();
        if audio_encoder.is_none() {
            audio_encoder = Some(AacTrackEncoder::new(
                &mut pipe.muxer,
                AUDIO_SAMPLE_RATE,
                AUDIO_CHANNELS,
            )?);
        }
        if let Some(encoder) = audio_encoder.as_mut() {
            let due = clock.audio_frames();
            let remaining = due.saturating_sub(rendered_audio);
            if remaining > 0 {
                capture.render(remaining as usize, &mut block);
                encoder.push(&mut pipe.muxer, &block)?;
            }
            encoder.finish(&mut pipe.muxer)?;
        }
    }
    let Some(mut pipe) = pipeline else {
        return Err(RecorderError::Backend(
            "未收到任何画面帧，无法生成视频".to_string(),
        ));
    };
    pipe.finish()?;
    let bytes = pipe
        .muxer
        .to_bytes()
        .map_err(|error| RecorderError::Backend(format!("封装 MP4 失败: {error}")))?;
    std::fs::write(&config.output, &bytes)
        .map_err(|error| RecorderError::Io(format!("写入录屏文件失败: {error}")))?;

    Ok(RecordingSummary {
        path: config.output,
        duration: clock.elapsed(),
        sample_rate: AUDIO_SAMPLE_RATE,
        channels: AUDIO_CHANNELS,
        device_switches: audio.as_ref().map(AudioCapture::switches).unwrap_or(0),
    })
}

/// 视频编码 + MP4 写入：RGBA 帧按 GOP 批量编码为 H.264，再以 AVCC 样本写入透传轨。
struct VideoPipeline {
    muxer: Mp4Muxer,
    width: u32,
    height: u32,
    fps: u32,
    encoder: H264Encoder,
    video_track: Option<usize>,
    pending: Vec<CoreVideoFrame>,
    pending_ticks: Vec<u64>,
}

impl VideoPipeline {
    fn new(frame: &RgbaFrame, fps: u32) -> Result<Self, RecorderError> {
        if !frame.width.is_multiple_of(2) || !frame.height.is_multiple_of(2) {
            return Err(RecorderError::Config(format!(
                "H.264 编码要求偶数尺寸: {}x{}",
                frame.width, frame.height
            )));
        }
        let mut config = H264EncoderConfig::fast();
        config.gop_size = fps.max(1);
        config.framerate = fps as f32;
        let encoder = H264Encoder::new(frame.width as usize, frame.height as usize, config)
            .map_err(|error| RecorderError::Backend(format!("创建 H.264 编码器失败: {error}")))?;
        Ok(Self {
            muxer: Mp4Muxer::new_empty(),
            width: frame.width,
            height: frame.height,
            fps: fps.max(1),
            encoder,
            video_track: None,
            pending: Vec::new(),
            pending_ticks: Vec::new(),
        })
    }

    /// 推入一帧（时间戳来自统一 `RecordingClock`）：攒满一个 GOP 就编码写盘。
    fn push_frame(&mut self, frame: &RgbaFrame, tick: u64) -> Result<(), RecorderError> {
        if frame.width != self.width || frame.height != self.height {
            return Err(RecorderError::Config(format!(
                "录屏帧尺寸变化（{}x{} → {}x{}）暂不支持",
                self.width, self.height, frame.width, frame.height
            )));
        }
        self.pending.push(rgba_to_core_yuv(frame)?);
        self.pending_ticks.push(tick);
        if self.pending.len() >= self.fps as usize {
            self.encode_pending()?;
        }
        Ok(())
    }

    /// 编完当前积攒的帧并写入 MP4 muxer（首帧同时建 avc1 采样条目与视频轨）。
    fn encode_pending(&mut self) -> Result<(), RecorderError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let frames = std::mem::take(&mut self.pending);
        let ticks = std::mem::take(&mut self.pending_ticks);
        let aus = self
            .encoder
            .encode_all(&frames)
            .map_err(|error| RecorderError::Backend(format!("H.264 编码失败: {error}")))?;
        if aus.is_empty() {
            return Err(RecorderError::Backend("H.264 编码未产生输出".to_string()));
        }
        if self.video_track.is_none() {
            let entry = build_h264_sample_entry(&aus[0], self.width as u16, self.height as u16)
                .ok_or_else(|| {
                    RecorderError::Backend("H.264 首帧缺少 SPS/PPS，无法构建 avc1".to_string())
                })?;
            let track = self
                .muxer
                .add_passthrough_track(
                    PassthroughMedia::Video {
                        width: self.width,
                        height: self.height,
                    },
                    entry,
                    VIDEO_TIMEBASE,
                )
                .map_err(|error| RecorderError::Backend(format!("添加视频轨失败: {error}")))?;
            self.video_track = Some(track);
        }
        let Some(track) = self.video_track else {
            return Err(RecorderError::Backend("视频轨未建立".to_string()));
        };
        let frame_duration = (VIDEO_TIMEBASE / self.fps).max(1) as u64;
        for (index, au) in aus.iter().enumerate() {
            let tick = ticks.get(index).copied().unwrap_or(0);
            let next = ticks
                .get(index + 1)
                .copied()
                .unwrap_or(tick + frame_duration);
            let duration = next.saturating_sub(tick).max(1);
            let avcc = annexb_to_avcc(au);
            self.muxer
                .write_passthrough_sample(track, &avcc, is_idr_frame(au), duration, 0)
                .map_err(|error| RecorderError::Backend(format!("写入视频样本失败: {error}")))?;
        }
        Ok(())
    }

    /// 收尾：把不足一个 GOP 的尾帧也编码写入。
    fn finish(&mut self) -> Result<(), RecorderError> {
        self.encode_pending()
    }
}

/// 把 RGBA 帧转成 H.264 编码器要的 YUV420p 核心帧。
fn rgba_to_core_yuv(frame: &RgbaFrame) -> Result<CoreVideoFrame, RecorderError> {
    let source = RgbaVideoFrame::from_data(
        frame.width,
        frame.height,
        RgbaPixelFormat::Rgba8,
        frame.pixels.clone(),
    );
    let yuv = source
        .to_yuv420p()
        .ok_or_else(|| RecorderError::Backend("RGBA 转 YUV420p 失败".to_string()))?;
    let width = yuv.width as usize;
    let height = yuv.height as usize;
    let y_len = width * height;
    let uv_len = y_len / 4;
    if yuv.data.len() < y_len + uv_len * 2 {
        return Err(RecorderError::Backend("YUV420p 帧数据不足".to_string()));
    }
    Ok(CoreVideoFrame {
        format: CorePixelFormat::Yuv420p,
        width: yuv.width,
        height: yuv.height,
        stride: vec![width, width / 2, width / 2],
        data: vec![
            Bytes::copy_from_slice(&yuv.data[..y_len]),
            Bytes::copy_from_slice(&yuv.data[y_len..y_len + uv_len]),
            Bytes::copy_from_slice(&yuv.data[y_len + uv_len..y_len + uv_len * 2]),
        ],
    })
}

/// AAC 音轨编码：音频块编码为裸访问单元（AU）写进 MP4 的透传轨。
struct AacTrackEncoder {
    encoder: AacEncoder,
    track: usize,
    sample_rate: u32,
    channels: u16,
}

impl AacTrackEncoder {
    fn new(muxer: &mut Mp4Muxer, sample_rate: u32, channels: u16) -> Result<Self, RecorderError> {
        let bitrate_bps = 64_000 * u32::from(channels.max(1));
        let encoder = AacEncoder::new(AacEncoderConfig {
            bitrate_bps,
            ..AacEncoderConfig::default()
        });
        let asc = rusty_aac::audio_specific_config_bytes(sample_rate, channels);
        let entry = build_mp4a_sample_entry(sample_rate, channels, &asc, bitrate_bps);
        let track = muxer
            .add_passthrough_track(PassthroughMedia::Audio, entry, sample_rate)
            .map_err(|error| RecorderError::Backend(format!("添加音频轨失败: {error}")))?;
        Ok(Self {
            encoder,
            track,
            sample_rate,
            channels,
        })
    }

    fn push(&mut self, muxer: &mut Mp4Muxer, samples: &[f32]) -> Result<(), RecorderError> {
        self.encoder
            .push_pcm(samples, self.channels, self.sample_rate)
            .map_err(|error| RecorderError::Backend(format!("AAC 编码失败: {error}")))?;
        self.drain(muxer)
    }

    fn finish(&mut self, muxer: &mut Mp4Muxer) -> Result<(), RecorderError> {
        self.encoder.finish();
        self.drain(muxer)
    }

    fn drain(&mut self, muxer: &mut Mp4Muxer) -> Result<(), RecorderError> {
        while let Ok(packet) = self.encoder.next_packet() {
            muxer
                .write_passthrough_sample(self.track, &packet.data, false, 1024, 0)
                .map_err(|error| RecorderError::Backend(format!("写入音频样本失败: {error}")))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruzora_container::Demuxer;

    fn try_recording(
        path: &std::path::Path,
        audio: Option<AudioSource>,
    ) -> Option<ScreenRecording> {
        let mut config = ScreenRecordConfig::new(path).fps(10);
        if let Some(source) = audio {
            config = config.audio(source);
        }
        match ScreenRecording::start(config) {
            Ok(recording) => Some(recording),
            Err(error) => {
                eprintln!("跳过录屏测试（{error}）");
                None
            }
        }
    }

    #[test]
    fn records_synthetic_frames_to_mp4() {
        let path = std::env::temp_dir().join("rgpui-recorder-screen-test.mp4");
        let Some(recording) = try_recording(&path, None) else {
            return;
        };
        let sink = recording.frame_sink();
        for index in 0..12u32 {
            let shade = (index * 20) as u8;
            sink.push(RgbaFrame::solid(64, 48, [shade, 100, 200, 255]));
            std::thread::sleep(Duration::from_millis(25));
        }
        let stopped = recording.stop();
        assert!(stopped.is_ok(), "停止录屏失败: {stopped:?}");
        let Ok(summary) = stopped else { return };
        assert_eq!(summary.path, path);

        let read = std::fs::read(&path);
        let _ = std::fs::remove_file(&path);
        assert!(read.is_ok());
        let Ok(bytes) = read else { return };
        assert!(bytes.len() > 100, "MP4 太小: {} 字节", bytes.len());

        let demuxer = ruzora_container::Mp4Demuxer::from_bytes(std::sync::Arc::from(bytes));
        assert!(demuxer.is_ok(), "读回录屏 MP4 失败");
        let Ok(mut demuxer) = demuxer else { return };
        assert_eq!(demuxer.streams().len(), 1);
        let mut packets = 0;
        while let Ok(Some(_)) = demuxer.read() {
            packets += 1;
        }
        assert!(packets >= 12, "应写出至少 12 个视频包，实际 {packets}");
    }

    #[test]
    fn records_screen_with_system_audio_when_device_available() {
        let path = std::env::temp_dir().join("rgpui-recorder-screen-av-test.mp4");
        let Some(recording) = try_recording(&path, Some(AudioSource::SystemDefault)) else {
            return;
        };
        let sink = recording.frame_sink();
        for index in 0..8u32 {
            sink.push(RgbaFrame::solid(64, 48, [index as u8 * 10, 50, 150, 255]));
            std::thread::sleep(Duration::from_millis(30));
        }
        let stopped = recording.stop();
        let _ = std::fs::remove_file(&path);
        // 有音频设备时应成功产出带两条轨道的 MP4；无设备时启动阶段已跳过。
        assert!(stopped.is_ok(), "音画同录失败: {stopped:?}");
    }
}
