//! 真实音频输出后端：[`CpalRuzoraBackend`] 实现 [`AudioBackend`]，消费 `ruzora-audio`
//! 的资源库 / 流式语音，并通过 cpal（Windows 为 WASAPI）把混音结果写到声卡。
//!
//! 线程模型：
//! - 调用线程（UI / 游戏主循环）只持有 [`AudioLibrary`]、在共享混音状态里增删语音或改
//!   增益 / 声像，不碰声卡；
//! - 混音线程独占 cpal 输出流，按小时间片从各语音拉取 PCM（已适配输出采样率与声道数），
//!   逐个应用增益与声像后相加，写进环形缓冲；
//! - cpal 回调只从环形缓冲取样本并转换到设备采样格式，保持尽量短的持锁时间。
//!
//! 缓冲目标 [`BUFFER_SECS`] 刻意取较小值（50 ms），让游戏音效触发与淡入淡出更跟手；
//! 采样率转换与声道映射由 ruzora 语音完成，跨平台重采样质量见 ruzora TODO。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use ruzora_audio::VoiceParams as RuzoraVoiceParams;

use crate::backend::{AudioBackend, PlaybackParams};
use crate::error::AudioError;
use crate::ids::{AudioSourceId, VoiceId};
use crate::library::{AudioLibrary, AudioSourceInfo};
use crate::spatial::equal_power_gains;

/// 环形缓冲目标长度（秒）：覆盖混音线程 5 ms 轮询抖动，同时保持较低交互延迟。
const BUFFER_SECS: f64 = 0.05;
/// 混音线程轮询 / 休眠间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// 单次混音的时间片帧数（约 5 ms @ 48 kHz）。
const MIX_CHUNK_FRAMES: usize = 256;
/// 自然结束事件队列上限：调用方长期不轮询 `take_finished` 时丢弃最旧事件，避免无限增长。
const MAX_FINISHED_EVENTS: usize = 1024;

/// 真实输出后端：资源库 + cpal 输出流 + 专用混音线程。
///
/// 构造时打开宿主默认输出设备并启动混音线程；设备不可用时返回 [`AudioError::Backend`]，
/// 调用方可自行降级到 [`crate::SilentBackend`]。
///
/// 资源注册 / 卸载直接委托内部 [`AudioLibrary`]（也可通过 [`Self::library`] 访问）；
/// [`AudioBackend::play`] 从资源库分配一份流式语音并加入混音。
pub struct CpalRuzoraBackend {
    library: AudioLibrary,
    shared: Arc<BackendShared>,
    thread: Option<JoinHandle<()>>,
    sample_rate: u32,
    channels: u16,
    next_voice: u64,
}

impl CpalRuzoraBackend {
    /// 打开宿主默认输出设备并启动混音线程；失败时返回错误，不留下后台线程。
    pub fn new() -> Result<Self, AudioError> {
        let shared = Arc::new(BackendShared::new());
        let thread_shared = Arc::clone(&shared);
        let (init_tx, init_rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("rgpui-audio-cpal".to_string())
            .spawn(move || run_output_thread(thread_shared, init_tx))
            .map_err(|error| AudioError::Backend(format!("启动音频线程失败: {error}")))?;

        let init = match init_rx.recv() {
            Ok(Ok(format)) => format,
            Ok(Err(error)) => {
                let _ = thread.join();
                return Err(AudioError::Backend(error));
            }
            Err(_) => {
                let _ = thread.join();
                return Err(AudioError::Backend("音频线程在初始化前退出".to_string()));
            }
        };

        Ok(Self {
            library: AudioLibrary::new(),
            shared,
            thread: Some(thread),
            sample_rate: init.0,
            channels: init.1,
            next_voice: 1,
        })
    }

    /// 底层资源库引用（查询已注册资源、枚举信息等）。
    pub fn library(&self) -> &AudioLibrary {
        &self.library
    }

    /// 注册解码后的交错 f32 PCM；见 [`AudioLibrary::register_pcm`]。
    pub fn register_pcm(
        &self,
        id: impl Into<AudioSourceId>,
        samples: Vec<f32>,
        sample_rate: u32,
        channels: u32,
    ) -> Result<(), AudioError> {
        self.library
            .register_pcm(id, samples, sample_rate, channels)
    }

    /// 注册流式文件资源；见 [`AudioLibrary::register_file`]。
    pub fn register_file(
        &self,
        id: impl Into<AudioSourceId>,
        path: impl AsRef<Path>,
    ) -> Result<(), AudioError> {
        self.library.register_file(id, path)
    }

    /// 注册内存字节流式资源；见 [`AudioLibrary::register_bytes`]。
    pub fn register_bytes(
        &self,
        id: impl Into<AudioSourceId>,
        bytes: Arc<[u8]>,
    ) -> Result<(), AudioError> {
        self.library.register_bytes(id, bytes)
    }

    /// 整文件解码为常驻 PCM 并注册；见 [`AudioLibrary::preload_file`]。
    pub fn preload_file(
        &self,
        id: impl Into<AudioSourceId>,
        path: impl AsRef<Path>,
    ) -> Result<(), AudioError> {
        self.library.preload_file(id, path)
    }

    /// 卸载资源（仍有活跃语音时拒绝）；见 [`AudioLibrary::unregister`]。
    pub fn unregister(&self, id: &AudioSourceId) -> Result<(), AudioError> {
        self.library.unregister(id)
    }

    /// 强制卸载资源；见 [`AudioLibrary::force_unregister`]。
    pub fn force_unregister(&self, id: &AudioSourceId) -> Result<usize, AudioError> {
        self.library.force_unregister(id)
    }

    /// 是否已注册指定资源。
    pub fn contains_source(&self, id: &AudioSourceId) -> bool {
        self.library.contains(id)
    }

    /// 注册资源的只读元信息。
    pub fn source_info(&self, id: &AudioSourceId) -> Option<AudioSourceInfo> {
        self.library.source_info(id)
    }

    /// 当前设备声道数（用于诊断；正式播放路径按设备实际格式自动适配）。
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// 混音线程最近一次记录的错误（资源解码失败、输出流错误等）。
    pub fn last_error(&self) -> Option<String> {
        lock(&self.shared.error).clone()
    }

    /// 暂停或恢复指定语音的读取（供播放器暂停 / 继续）；未知句柄安全 no-op。
    pub fn set_voice_paused(&self, voice: VoiceId, paused: bool) {
        if let Some(slot) = lock(&self.shared.mixer)
            .voices
            .iter_mut()
            .find(|slot| slot.id == voice.raw())
        {
            slot.voice.set_paused(paused);
        }
    }

    /// 把指定语音定位到源时间（秒）；越界 / 非有限值钳到合法范围。
    ///
    /// 返回 `false` 表示该语音已不存在（未知句柄或已自然结束被回收），调用方需重新
    /// `play` 才能在目标位置继续。
    pub fn seek_voice(&self, voice: VoiceId, secs: f64) -> bool {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        let mut mixer = lock(&self.shared.mixer);
        let Some(slot) = mixer.voices.iter_mut().find(|slot| slot.id == voice.raw()) else {
            return false;
        };
        slot.voice.seek(secs).is_ok()
    }

    /// 指定语音当前的源播放位置（秒）；未知或已回收的语音返回 `None`。
    pub fn voice_position(&self, voice: VoiceId) -> Option<f64> {
        let mixer = lock(&self.shared.mixer);
        mixer
            .voices
            .iter()
            .find(|slot| slot.id == voice.raw())
            .map(|slot| slot.voice.position())
    }

    /// 指定语音是否已自然结束（混音线程回收后同样视为结束）。
    pub fn voice_is_finished(&self, voice: VoiceId) -> bool {
        let mixer = lock(&self.shared.mixer);
        match mixer.voices.iter().find(|slot| slot.id == voice.raw()) {
            Some(slot) => slot.voice.is_finished(),
            None => true,
        }
    }

    /// 修改指定语音的播放速率 / 音调倍率（`0.25..=4.0`，越界钳制；大于 1 变快且变调）。
    ///
    /// 返回 `false` 表示该语音已不存在或参数被 ruzora 拒绝；未知句柄安全 no-op。
    pub fn set_voice_pitch(&self, voice: VoiceId, pitch: f32) -> bool {
        let pitch = sanitize_pitch(pitch);
        let mut mixer = lock(&self.shared.mixer);
        let Some(slot) = mixer.voices.iter_mut().find(|slot| slot.id == voice.raw()) else {
            return false;
        };
        slot.voice.set_pitch(f64::from(pitch)).is_ok()
    }

    /// 开关指定语音的循环播放（从资源开头到末尾）。
    ///
    /// 返回 `false` 表示该语音已不存在；未知句柄安全 no-op。
    pub fn set_voice_looping(&self, voice: VoiceId, looping: bool) -> bool {
        let mut mixer = lock(&self.shared.mixer);
        let Some(slot) = mixer.voices.iter_mut().find(|slot| slot.id == voice.raw()) else {
            return false;
        };
        slot.voice.set_loop(looping, 0.0, None).is_ok()
    }
}

impl AudioBackend for CpalRuzoraBackend {
    /// 输出设备实际采样率（Hz）。
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 从资源库分配一份语音并加入混音；资源未注册或分配失败时返回后端错误。
    fn play(
        &mut self,
        source: &AudioSourceId,
        params: PlaybackParams,
    ) -> Result<VoiceId, AudioError> {
        let params = params.clamped();
        let voice_params = RuzoraVoiceParams {
            looping: params.looping,
            loop_start: 0.0,
            loop_end: None,
            pitch: f64::from(sanitize_pitch(params.pitch)),
            // ruzora-audio 0.3.0 新增保调变速字段，恒定 1.0 表示不改变播放速度。
            tempo: 1.0,
            start_secs: f64::from(params.start_secs),
        };
        let mut voice = self.library.spawn_voice(source, voice_params)?;
        voice
            .set_output_format(self.sample_rate, u32::from(self.channels.max(1)))
            .map_err(|error| AudioError::Backend(error.to_string()))?;

        let raw = self.next_voice;
        self.next_voice += 1;
        lock(&self.shared.mixer).voices.push(VoiceSlot {
            id: raw,
            voice,
            gain: sanitize_gain(params.gain),
            pan: sanitize_pan(params.pan),
            scratch: Vec::new(),
        });
        Ok(VoiceId::new(raw))
    }

    /// 停止语音并释放名额；未知句柄是安全 no-op。
    fn stop(&mut self, voice: VoiceId) {
        lock(&self.shared.mixer)
            .voices
            .retain(|slot| slot.id != voice.raw());
    }

    /// 更新语音增益（`0.0..=1.0`，越界钳制）；未知句柄是安全 no-op。
    fn set_gain(&mut self, voice: VoiceId, gain: f32) {
        let gain = sanitize_gain(gain);
        if let Some(slot) = lock(&self.shared.mixer)
            .voices
            .iter_mut()
            .find(|slot| slot.id == voice.raw())
        {
            slot.gain = gain;
        }
    }

    /// 更新语音声像（`-1.0..=1.0`，越界钳制）；未知句柄是安全 no-op。
    fn set_pan(&mut self, voice: VoiceId, pan: f32) {
        let pan = sanitize_pan(pan);
        if let Some(slot) = lock(&self.shared.mixer)
            .voices
            .iter_mut()
            .find(|slot| slot.id == voice.raw())
        {
            slot.pan = pan;
        }
    }

    /// 当前混音中的语音数（已自然结束的语音由混音线程自动移除）。
    fn active_voices(&self) -> usize {
        lock(&self.shared.mixer).voices.len()
    }

    /// 取走自上次调用以来自然结束的语音句柄。
    fn take_finished(&mut self) -> Vec<VoiceId> {
        // ruzora 资源库也维护一份结束事件队列；顺手清空避免长期播放后内部队列累积。
        // 本后端返回自己的 VoiceId 映射，因此不使用其事件值。
        drop(self.library.take_finished());
        lock(&self.shared.finished)
            .drain(..)
            .map(VoiceId::new)
            .collect()
    }
}

impl Drop for CpalRuzoraBackend {
    /// 通知混音线程退出并等待其释放输出流。
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// 单条语音在混音状态里的槽位。
struct VoiceSlot {
    id: u64,
    voice: ruzora_audio::AudioVoice,
    gain: f32,
    pan: f32,
    /// 复用的读取缓冲，避免混音线程每个时间片分配临时 `Vec`。
    scratch: Vec<f32>,
}

/// 混音状态：调用线程增删语音 / 改参数，混音线程读取并输出。
#[derive(Default)]
struct MixerState {
    voices: Vec<VoiceSlot>,
}

/// 调用线程、混音线程与 cpal 回调共享的状态。
struct BackendShared {
    mixer: Mutex<MixerState>,
    /// 环形缓冲：已混音、已适配设备采样率 / 声道数的交错 f32 样本。
    ring: Mutex<VecDeque<f32>>,
    /// 自然结束的语音原始编号队列，由 `take_finished` 取走。
    finished: Mutex<VecDeque<u64>>,
    shutdown: AtomicBool,
    error: Mutex<Option<String>>,
}

impl BackendShared {
    /// 创建默认共享状态。
    fn new() -> Self {
        Self {
            mixer: Mutex::new(MixerState::default()),
            ring: Mutex::new(VecDeque::new()),
            finished: Mutex::new(VecDeque::new()),
            shutdown: AtomicBool::new(false),
            error: Mutex::new(None),
        }
    }

    /// 记录第一条错误（后续多为同一原因的连锁失败）。
    fn set_error(&self, error: impl Into<String>) {
        let mut slot = lock(&self.error);
        if slot.is_none() {
            *slot = Some(error.into());
        }
    }
}

/// 取锁；锁中毒时继续使用内部数据，避免一次 panic 让音频永久静音。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 非法增益（NaN / 负值 / 超 1）统一钳到 `0.0..=1.0`。
fn sanitize_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// 非法声像（NaN / 越界）统一钳到 `-1.0..=1.0`。
fn sanitize_pan(pan: f32) -> f32 {
    if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// 非法音调（NaN / 越界）统一钳到 ruzora 支持的 `0.25..=4.0`。
fn sanitize_pitch(pitch: f32) -> f32 {
    if pitch.is_finite() {
        pitch.clamp(0.25, 4.0)
    } else {
        1.0
    }
}

/// 立体声平衡增益：居中 `[1.0, 1.0]`、硬左 `[1.0, 0.0]`、硬右 `[0.0, 1.0]`。
///
/// 底层沿用 [`equal_power_gains`] 的等功率曲线（居中约 0.707），再按最大边归一化，
/// 保证居中不衰减、向一侧扫动时只压低另一侧。
fn stereo_balance_gains(pan: f32) -> [f32; 2] {
    let [left, right] = equal_power_gains(sanitize_pan(pan));
    let peak = left.max(right).max(f32::EPSILON);
    [left / peak, right / peak]
}

/// 把一段语音 PCM（设备采样率、设备声道数的交错 f32）按增益与声像叠加到 `out`。
///
/// - 单声道输出忽略声像；
/// - 立体声及多声道输出的前两路（左 / 右）应用平衡增益，其余声道只乘增益；
/// - 两段长度不一致时按较短者对齐，避免越界。
fn mix_voice_frames(pcm: &[f32], channels: usize, gain: f32, pan: f32, out: &mut [f32]) {
    if channels == 0 || pcm.len() < channels || out.len() < channels {
        return;
    }
    let gain = sanitize_gain(gain);
    let frames = (pcm.len() / channels).min(out.len() / channels);
    if channels == 1 {
        for (out_sample, sample) in out.iter_mut().zip(pcm.iter()).take(frames) {
            *out_sample += *sample * gain;
        }
        return;
    }
    let [left, right] = stereo_balance_gains(pan);
    for frame in 0..frames {
        let base = frame * channels;
        for channel in 0..channels {
            let mut sample = pcm[base + channel] * gain;
            if channel == 0 {
                sample *= left;
            } else if channel == 1 {
                sample *= right;
            }
            out[base + channel] += sample;
        }
    }
}

/// 音频线程入口：打开输出流、回报初始化结果，然后进入混音循环。
fn run_output_thread(
    shared: Arc<BackendShared>,
    init_tx: mpsc::Sender<Result<(u32, u16), String>>,
) {
    match open_output_stream(Arc::clone(&shared)) {
        Ok((stream, sample_rate, channels)) => {
            if init_tx.send(Ok((sample_rate, channels))).is_err() {
                // 构造方已经放弃句柄，直接退出并释放输出流。
                return;
            }
            mix_loop(&shared, sample_rate, channels);
            drop(stream);
        }
        Err(error) => {
            // 构造方句柄可能已丢弃，初始化错误发送失败无需处理。
            if init_tx.send(Err(error)).is_err() {}
        }
    }
}

/// 打开宿主默认输出设备并启动输出流，返回流与设备实际采样率 / 声道数。
fn open_output_stream(shared: Arc<BackendShared>) -> Result<(cpal::Stream, u32, u16), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "没有可用的音频输出设备".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|error| format!("读取音频输出配置失败: {error}"))?;
    let sample_format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let sample_rate = config.sample_rate;
    let channels = config.channels;
    if sample_rate == 0 || channels == 0 {
        return Err("音频输出配置非法".to_string());
    }

    let stream = match sample_format {
        SampleFormat::F32 => build_stream::<f32>(&device, &config, shared),
        SampleFormat::F64 => build_stream::<f64>(&device, &config, shared),
        SampleFormat::I8 => build_stream::<i8>(&device, &config, shared),
        SampleFormat::U8 => build_stream::<u8>(&device, &config, shared),
        SampleFormat::I16 => build_stream::<i16>(&device, &config, shared),
        SampleFormat::U16 => build_stream::<u16>(&device, &config, shared),
        SampleFormat::I24 => build_stream::<cpal::I24>(&device, &config, shared),
        SampleFormat::U24 => build_stream::<cpal::U24>(&device, &config, shared),
        SampleFormat::I32 => build_stream::<i32>(&device, &config, shared),
        SampleFormat::U32 => build_stream::<u32>(&device, &config, shared),
        SampleFormat::I64 => build_stream::<i64>(&device, &config, shared),
        SampleFormat::U64 => build_stream::<u64>(&device, &config, shared),
        other => return Err(format!("不支持的音频输出采样格式: {other:?}")),
    }
    .map_err(|error| format!("创建音频输出流失败: {error}"))?;
    stream
        .play()
        .map_err(|error| format!("启动音频输出失败: {error}"))?;
    Ok((stream, sample_rate, channels))
}

/// 按设备采样类型泛型创建输出流。
fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<BackendShared>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let error_shared = Arc::clone(&shared);
    device.build_output_stream::<T, _, _>(
        *config,
        move |data, _info| fill_output::<T>(data, &shared),
        move |error| error_shared.set_error(format!("音频输出流错误: {error}")),
        None,
    )
}

/// cpal 回调：只从环形缓冲取样本并钳制到 `[-1, 1]`，不在回调里解码或混音。
fn fill_output<T>(data: &mut [T], shared: &BackendShared)
where
    T: SizedSample + FromSample<f32>,
{
    let mut ring = lock(&shared.ring);
    for out in data.iter_mut() {
        let sample = ring.pop_front().unwrap_or(0.0);
        *out = T::from_sample(sample.clamp(-1.0, 1.0));
    }
}

/// 混音循环：把环形缓冲补到目标长度，直到收到关机信号。
fn mix_loop(shared: &BackendShared, sample_rate: u32, channels: u16) {
    let channels = usize::from(channels.max(1));
    let target_samples = (f64::from(sample_rate.max(1)) * BUFFER_SECS) as usize * channels;
    let mut chunk = vec![0.0f32; MIX_CHUNK_FRAMES * channels];

    while !shared.shutdown.load(Ordering::Acquire) {
        let queued = lock(&shared.ring).len();
        if queued >= target_samples {
            thread::sleep(POLL_INTERVAL);
            continue;
        }
        let shortfall_frames = (target_samples - queued).div_ceil(channels);
        let frames = shortfall_frames.clamp(1, MIX_CHUNK_FRAMES);
        let needed = frames * channels;
        chunk[..needed].fill(0.0);

        let produced = mix_active_voices(shared, &mut chunk[..needed], channels, frames);
        if produced {
            lock(&shared.ring).extend(chunk[..needed].iter().copied());
        } else {
            // 没有活跃语音时不预填静音，避免新语音被已缓冲的静音推迟触发。
            thread::sleep(POLL_INTERVAL);
        }
    }
}

/// 用当前活跃语音填写一块混音缓冲；返回是否有语音参与（无语音返回 `false`）。
fn mix_active_voices(
    shared: &BackendShared,
    out: &mut [f32],
    channels: usize,
    frames: usize,
) -> bool {
    let mut mixer = lock(&shared.mixer);
    if mixer.voices.is_empty() {
        return false;
    }
    let mut finished = Vec::new();
    for slot in mixer.voices.iter_mut() {
        let VoiceSlot {
            id,
            voice,
            gain,
            pan,
            scratch,
        } = slot;
        // 复用槽位 scratch 与 ruzora 的零分配读取接口，混音线程不再逐片分配 PCM 缓冲。
        match voice.read_frames_reuse(frames, scratch) {
            Ok(()) => mix_voice_frames(scratch, channels, *gain, *pan, out),
            Err(error) => {
                shared.set_error(format!("音频语音解码失败: {error}"));
                finished.push(*id);
            }
        }
        if voice.take_finished() {
            finished.push(*id);
        }
    }
    if !finished.is_empty() {
        mixer.voices.retain(|slot| !finished.contains(&slot.id));
        let mut events = lock(&shared.finished);
        for id in finished {
            if events.len() >= MAX_FINISHED_EVENTS {
                events.pop_front();
            }
            events.push_back(id);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 浮点接近断言。
    fn assert_near(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "期望 {expected}，实际 {actual}"
        );
    }

    #[test]
    fn sanitize_pitch_clamps_to_ruzora_range() {
        assert_eq!(sanitize_pitch(1.5), 1.5);
        assert_eq!(sanitize_pitch(0.0), 0.25);
        assert_eq!(sanitize_pitch(99.0), 4.0);
        assert_eq!(sanitize_pitch(-1.0), 0.25);
        assert_eq!(sanitize_pitch(f32::NAN), 1.0);
    }

    #[test]
    fn stereo_balance_center_is_unity_and_hard_pans_favor_one_side() {
        let center = stereo_balance_gains(0.0);
        assert_near(center[0], 1.0);
        assert_near(center[1], 1.0);

        let left = stereo_balance_gains(-1.0);
        assert_near(left[0], 1.0);
        assert_near(left[1], 0.0);

        let right = stereo_balance_gains(1.0);
        assert_near(right[0], 0.0);
        assert_near(right[1], 1.0);

        // 越界与 NaN 都钳到合法区间，不产生 NaN 增益。
        let clamped = stereo_balance_gains(-9.0);
        assert_near(clamped[0], 1.0);
        assert_near(clamped[1], 0.0);
        let nan = stereo_balance_gains(f32::NAN);
        assert_near(nan[0], 1.0);
        assert_near(nan[1], 1.0);

        // 偏左时左声道强于右声道，且保持左右归一化。
        let half_left = stereo_balance_gains(-0.5);
        assert!(half_left[0] > half_left[1]);
        assert_near(half_left[0], 1.0);
    }

    #[test]
    fn mix_voice_frames_applies_gain_pan_and_handles_channel_layouts() {
        // 单声道输出：忽略声像，只乘增益。
        let mut mono = [0.5f32; 2];
        mix_voice_frames(&[0.8, -0.4], 1, 0.5, -1.0, &mut mono);
        assert_near(mono[0], 0.9);
        assert_near(mono[1], 0.3);

        // 立体声输出：居中不衰减，左右各自乘增益。
        let mut stereo = [0.0f32; 2];
        mix_voice_frames(&[0.4, -0.2], 2, 0.5, 0.0, &mut stereo);
        assert_near(stereo[0], 0.2);
        assert_near(stereo[1], -0.1);

        // 硬左：只留左声道。
        let mut hard_left = [0.0f32; 2];
        mix_voice_frames(&[0.4, 0.6], 2, 1.0, -1.0, &mut hard_left);
        assert_near(hard_left[0], 0.4);
        assert_near(hard_left[1], 0.0);

        // 多声道：前两路做平衡，其余声道只乘增益。
        let mut surround = [0.0f32; 4];
        mix_voice_frames(&[1.0, 1.0, 0.5, 0.25], 4, 0.5, 1.0, &mut surround);
        assert_near(surround[0], 0.0);
        assert_near(surround[1], 0.5);
        assert_near(surround[2], 0.25);
        assert_near(surround[3], 0.125);

        // 多语音叠加到同一缓冲。
        mix_voice_frames(&[0.1, 0.1], 2, 1.0, 0.0, &mut stereo);
        assert_near(stereo[0], 0.3);
        assert_near(stereo[1], 0.0);
    }

    #[test]
    fn mix_voice_frames_clamps_gain_and_ignores_short_input() {
        let mut out = [0.0f32; 2];
        mix_voice_frames(&[1.0, 1.0], 2, 2.0, 0.0, &mut out);
        assert_near(out[0], 1.0);
        assert_near(out[1], 1.0);

        // 非法增益（NaN）按静音处理。
        let mut silent = [0.0f32; 2];
        mix_voice_frames(&[1.0, 1.0], 2, f32::NAN, 0.0, &mut silent);
        assert_near(silent[0], 0.0);
        assert_near(silent[1], 0.0);

        // 输入比声道数短或声道数为 0 时安全返回。
        let mut untouched = [0.0f32; 2];
        mix_voice_frames(&[1.0], 2, 1.0, 0.0, &mut untouched);
        mix_voice_frames(&[1.0, 1.0], 0, 1.0, 0.0, &mut untouched);
        assert_near(untouched[0], 0.0);
    }

    #[test]
    fn cpal_backend_lifecycle_when_device_available() {
        let Ok(mut backend) = CpalRuzoraBackend::new() else {
            eprintln!("无音频输出设备，跳过 CpalRuzoraBackend 生命周期测试");
            return;
        };
        assert!(backend.sample_rate() > 0);
        assert!(backend.channels() > 0);

        let source = AudioSourceId::from("sfx/tone");
        let registered = backend.register_pcm(source.clone(), vec![0.1; 4_800], 48_000, 1);
        assert!(registered.is_ok(), "注册 PCM 失败: {registered:?}");

        let played = backend.play(
            &source,
            PlaybackParams {
                gain: 0.5,
                pan: 0.25,
                looping: true,
                start_secs: 0.0,
                pitch: 1.0,
            },
        );
        assert!(played.is_ok(), "启动语音失败: {played:?}");
        let Ok(voice) = played else { return };
        assert_eq!(backend.active_voices(), 1);

        // 越界 / 未知句柄都不 panic。
        backend.set_gain(voice, 5.0);
        backend.set_pan(voice, -9.0);
        backend.set_gain(VoiceId::new(9_999), 0.5);
        backend.set_pan(VoiceId::new(9_999), 0.5);
        backend.stop(VoiceId::new(9_999));

        // 循环语音不会自然结束，停止后立即从活跃集合移除，且不产生自然结束事件。
        backend.stop(voice);
        assert_eq!(backend.active_voices(), 0);
        assert!(backend.take_finished().is_empty());

        // 未注册资源启动失败返回 AudioError::Backend。
        let unknown = backend.play(&AudioSourceId::from("missing"), PlaybackParams::default());
        assert!(matches!(unknown, Err(AudioError::Backend(_))));

        // 停止语音后资源可以正常卸载。
        let unloaded = backend.unregister(&source);
        assert!(unloaded.is_ok(), "卸载资源失败: {unloaded:?}");
        assert!(!backend.contains_source(&source));
    }

    #[test]
    fn voice_pause_seek_and_position_when_device_available() {
        let Ok(mut backend) = CpalRuzoraBackend::new() else {
            eprintln!("无音频输出设备，跳过语音控制测试");
            return;
        };
        let source = AudioSourceId::from("sfx/one-second");
        let registered = backend.register_pcm(source.clone(), vec![0.1; 48_000], 48_000, 1);
        assert!(registered.is_ok(), "注册 1 秒 PCM 失败: {registered:?}");
        let played = backend.play(&source, PlaybackParams::default());
        let Ok(voice) = played else {
            return;
        };

        // 立即暂停，位置应停留在开头附近；随后 seek 到 0.5s 并能查询到。
        backend.set_voice_paused(voice, true);
        let paused_at = backend.voice_position(voice).unwrap_or(0.0);
        assert!(paused_at < 0.25, "暂停位置应接近开头，实际 {paused_at}");
        assert!(backend.seek_voice(voice, 0.5), "暂停状态下应能定位");
        let sought = backend.voice_position(voice).unwrap_or(0.0);
        assert!(
            (sought - 0.5).abs() < 0.2,
            "定位后位置应接近 0.5s，实际 {sought}"
        );
        assert!(!backend.voice_is_finished(voice), "暂停不应视为自然结束");

        // 运行时改音调 / 循环：活跃语音返回 true，未知句柄返回 false 且不 panic。
        assert!(backend.set_voice_pitch(voice, 1.5));
        assert!(
            backend.set_voice_pitch(voice, 99.0),
            "越界音调应被钳制后接受"
        );
        assert!(backend.set_voice_looping(voice, true));
        assert!(backend.set_voice_looping(voice, false));
        assert!(!backend.set_voice_pitch(VoiceId::new(9_999), 1.5));
        assert!(!backend.set_voice_looping(VoiceId::new(9_999), true));

        // 未知句柄安全返回。
        assert!(!backend.seek_voice(VoiceId::new(9_999), 0.2));
        assert!(backend.voice_is_finished(VoiceId::new(9_999)));

        backend.stop(voice);
        let _ = backend.unregister(&source);
    }

    #[test]
    fn natural_finish_is_reported_and_reclaimed_when_device_available() {
        let Ok(mut backend) = CpalRuzoraBackend::new() else {
            eprintln!("无音频输出设备，跳过自然结束事件测试");
            return;
        };
        let rate = backend.sample_rate();
        let source = AudioSourceId::from("sfx/one-frame");
        // 单帧 PCM：一个混音时间片内就播完，避免长等待与循环干扰。
        let registered = backend.register_pcm(source.clone(), vec![0.1], rate, 1);
        assert!(registered.is_ok(), "注册单帧 PCM 失败: {registered:?}");
        let played = backend.play(&source, PlaybackParams::default());
        assert!(played.is_ok(), "启动单帧语音失败: {played:?}");
        let Ok(voice) = played else { return };

        // 真实混音线程需要墙钟时间推进，这里只在有设备时轮询等待自然结束事件。
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        let mut finished = Vec::new();
        while std::time::Instant::now() < deadline {
            finished = backend.take_finished();
            if !finished.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            finished.contains(&voice),
            "未收到自然结束事件: {finished:?}"
        );
        assert_eq!(backend.active_voices(), 0);
        // 事件边沿触发：再取一次为空。
        assert!(backend.take_finished().is_empty());
    }
}
