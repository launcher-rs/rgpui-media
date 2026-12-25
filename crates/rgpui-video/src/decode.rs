//! 后台解码线程：把 `VideoSource` 的同步解码搬离 UI / paint 线程。
//!
//! 线程模型（与 [`AudioEngine`](crate::audio::AudioEngine) 同构）：
//! - UI 线程只写控制原子量（播放/暂停、seek 序号、关机），不碰解码器；
//! - 解码线程独占 `VideoSource`，持续 `next_frame()`，把展平后的 CPU 帧放进有界队列；
//! - 队列满时丢弃最旧帧，始终保留最新可显示帧，避免帧堆积与 UI 卡顿；
//! - UI 线程在 paint 期只从队列取「当前应显示的最新帧」，纹理上传仍留在 paint 期
//!   （D3D11 设备上下文只在窗口 UI 线程的 paint 期可用），不跨线程。
//!
//! seek 用序号（epoch）合并：每次 seek 先写目标再自增序号，解码线程发现序号变化
//! 才真正 seek 并清队列；帧也带 epoch，UI 取帧时过滤掉旧 epoch 的迟到帧。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ruzora_playback::VideoSource;
use ruzora_video::PixelFormat;
use ruzora_video::frame_convert::from_core_frame;

/// 有界帧队列容量：留出几帧吸收解码抖动，又不至于堆积到内存暴涨或显示严重滞后。
const QUEUE_CAPACITY: usize = 6;
/// 解码线程在暂停/队列满/流尾时的轮询间隔，避免空转占满 CPU。
const IDLE_INTERVAL: Duration = Duration::from_millis(4);

/// 取锁；锁中毒时用内部数据继续（一帧取不到不该让画面永久卡住）。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 一帧解码后的 CPU 数据（`Send`）：显示时间（秒）、展平平面数据、像素格式、所属 seek 纪元。
#[derive(Debug)]
pub(crate) struct DecodedFrame {
    pub pts: f64,
    pub data: Vec<u8>,
    pub format: PixelFormat,
    pub epoch: u64,
}

/// UI 线程与解码线程共享的有界帧队列及观测状态。
struct FrameQueue {
    frames: VecDeque<DecodedFrame>,
    /// 队列容量。
    capacity: usize,
    /// 解码线程是否已到流尾（供 UI 判断是否还有后续帧）。
    eof: bool,
    /// 最近一次解码错误，保留第一条。
    error: Option<String>,
}

impl FrameQueue {
    fn new(capacity: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            capacity: capacity.max(1),
            eof: false,
            error: None,
        }
    }

    /// 追加一帧；满时从队头丢弃最旧帧，让 UI 始终拿到离当前最近的内容。
    fn push(&mut self, frame: DecodedFrame) {
        while self.frames.len() >= self.capacity && !self.frames.is_empty() {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
    }

    /// seek：清空所有待显示帧并撤销流尾标记，旧 epoch 的迟到帧由此被隔离。
    fn clear(&mut self) {
        self.frames.clear();
        self.eof = false;
    }

    /// 取当前应显示的最新帧：丢弃所有 `pts <= now` 的过期帧，返回其中最晚的一帧；
    /// `pts > now` 的帧留在队列等待。旧 epoch 的帧一律丢弃。
    fn take_for(&mut self, now_secs: f64, epoch: u64) -> Option<DecodedFrame> {
        self.frames.retain(|frame| frame.epoch == epoch);
        let mut candidate = None;
        while self
            .frames
            .front()
            .is_some_and(|frame| frame.pts <= now_secs)
        {
            candidate = self.frames.pop_front();
        }
        candidate
    }

    fn set_error(&mut self, error: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(error.into());
        }
    }

    fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }
}

/// UI 线程与解码线程共享的全部状态。
struct Shared {
    playing: AtomicBool,
    shutdown: AtomicBool,
    /// seek 序号：UI 递增，解码线程据此合并多次 seek 并清队列。
    seek_epoch: AtomicU64,
    /// f64 位模式存储的 seek 目标（秒）。
    seek_to: AtomicU64,
    queue: Mutex<FrameQueue>,
}

impl Shared {
    fn new() -> Self {
        Self {
            playing: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            seek_epoch: AtomicU64::new(0),
            seek_to: AtomicU64::new(0.0f64.to_bits()),
            queue: Mutex::new(FrameQueue::new(QUEUE_CAPACITY)),
        }
    }
}

/// 播放器的解码句柄：UI 线程只写控制状态、取帧，真正的解码在专用线程。
pub(crate) struct DecodeWorker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl DecodeWorker {
    /// 启动解码线程；`source` 的所有权整体移入该线程，UI 侧不再持有解码器。
    pub(crate) fn new(source: VideoSource) -> Self {
        let shared = Arc::new(Shared::new());
        let thread_shared = shared.clone();
        let thread = thread::Builder::new()
            .name("rgpui-video-decode".to_string())
            .spawn(move || run_decode_thread(source, thread_shared))
            .ok();
        Self { shared, thread }
    }

    /// 播放/暂停：暂停时解码线程停手（队列里的帧保留，恢复后继续显示）。
    pub(crate) fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Release);
    }

    /// 请求跳到 `secs` 秒：先写目标再自增序号，多次快速 seek 由解码线程合并。
    pub(crate) fn seek(&self, secs: f64) {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        self.shared.seek_to.store(secs.to_bits(), Ordering::Relaxed);
        self.shared.seek_epoch.fetch_add(1, Ordering::Release);
        // 立即清掉 UI 侧可见的待显示帧，seek 期间沿用 last_surface 而不是旧位置画面。
        lock(&self.shared.queue).clear();
    }

    /// 取当前（`now_secs`）应显示的最新帧；返回 `None` 表示沿用上一帧。
    pub(crate) fn frame_for(&self, now_secs: f64) -> Option<DecodedFrame> {
        let epoch = self.shared.seek_epoch.load(Ordering::Acquire);
        lock(&self.shared.queue).take_for(now_secs, epoch)
    }

    /// 解码线程是否已到流尾。
    pub(crate) fn is_eof(&self) -> bool {
        lock(&self.shared.queue).eof
    }

    /// 取走最近一次解码错误。
    pub(crate) fn take_error(&self) -> Option<String> {
        lock(&self.shared.queue).take_error()
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// 解码线程入口：独占 `VideoSource`，响应控制状态，把帧持续灌入有界队列。
fn run_decode_thread(mut source: VideoSource, shared: Arc<Shared>) {
    let mut seen_epoch = shared.seek_epoch.load(Ordering::Acquire);
    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }

        // seek 合并：多次递增只在这里读一次，定位到最新目标并清队列。
        let epoch = shared.seek_epoch.load(Ordering::Acquire);
        if epoch != seen_epoch {
            seen_epoch = epoch;
            let secs = f64::from_bits(shared.seek_to.load(Ordering::Relaxed));
            match source.seek(secs) {
                Ok(()) => lock(&shared.queue).clear(),
                Err(error) => lock(&shared.queue).set_error(format!("视频定位失败: {error}")),
            }
        }

        if !shared.playing.load(Ordering::Acquire) {
            thread::sleep(IDLE_INTERVAL);
            continue;
        }

        // 背压：队列满时暂缓解码，避免把还显示不到的帧堆在内存里。
        if lock(&shared.queue).frames.len() >= QUEUE_CAPACITY {
            thread::sleep(IDLE_INTERVAL);
            continue;
        }

        match source.next_frame() {
            Ok(Some(frame)) => match from_core_frame(&frame.frame) {
                Ok(video_frame) if !video_frame.data.is_empty() => {
                    lock(&shared.queue).push(DecodedFrame {
                        pts: frame.pts,
                        data: video_frame.data,
                        format: video_frame.format,
                        epoch: seen_epoch,
                    });
                }
                Ok(_) => lock(&shared.queue).set_error("解码帧数据为空"),
                Err(error) => {
                    lock(&shared.queue).set_error(format!("解码帧转换失败: {error}"));
                }
            },
            Ok(None) => {
                lock(&shared.queue).eof = true;
                thread::sleep(IDLE_INTERVAL);
            }
            Err(error) => {
                let mut queue = lock(&shared.queue);
                queue.set_error(format!("解码失败: {error}"));
                queue.eof = true;
                drop(queue);
                thread::sleep(IDLE_INTERVAL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DecodedFrame, FrameQueue, PixelFormat};

    fn frame(pts: f64, epoch: u64) -> DecodedFrame {
        DecodedFrame {
            pts,
            data: Vec::new(),
            format: PixelFormat::Yuv420p,
            epoch,
        }
    }

    fn pts(queue: &FrameQueue) -> Vec<f64> {
        queue.frames.iter().map(|frame| frame.pts).collect()
    }

    #[test]
    fn bounded_queue_drops_oldest_when_full() {
        let mut queue = FrameQueue::new(3);
        queue.push(frame(0.1, 0));
        queue.push(frame(0.2, 0));
        queue.push(frame(0.3, 0));
        queue.push(frame(0.4, 0));
        // 超出容量后只剩最新的三帧，最旧的 0.1 被丢弃。
        assert_eq!(pts(&queue), vec![0.2, 0.3, 0.4]);
    }

    #[test]
    fn take_for_returns_latest_due_frame_and_discards_older() {
        let mut queue = FrameQueue::new(6);
        queue.push(frame(0.1, 0));
        queue.push(frame(0.2, 0));
        queue.push(frame(0.3, 0));
        let taken = queue.take_for(0.25, 0);
        // 0.1、0.2 已到期，取较晚的 0.2；0.3 还未到显示时刻，留在队列。
        assert!(taken.is_some_and(|frame| (frame.pts - 0.2).abs() < 1e-9));
        assert_eq!(pts(&queue), vec![0.3]);
    }

    #[test]
    fn take_for_waits_when_no_due_frame() {
        let mut queue = FrameQueue::new(6);
        queue.push(frame(0.3, 0));
        let taken = queue.take_for(0.2, 0);
        assert!(taken.is_none());
        assert_eq!(pts(&queue), vec![0.3]);
    }

    #[test]
    fn take_for_drains_all_past_frames() {
        let mut queue = FrameQueue::new(6);
        queue.push(frame(0.1, 0));
        queue.push(frame(0.2, 0));
        queue.push(frame(0.3, 0));
        let taken = queue.take_for(1.0, 0);
        assert!(taken.is_some_and(|frame| (frame.pts - 0.3).abs() < 1e-9));
        assert!(queue.frames.is_empty());
    }

    #[test]
    fn take_for_discards_stale_epoch_frames() {
        let mut queue = FrameQueue::new(6);
        // seek 前的迟到帧（epoch 0）与 seek 后的新帧（epoch 1）混在队列里。
        queue.push(frame(0.1, 0));
        queue.push(frame(2.0, 1));
        let taken = queue.take_for(2.0, 1);
        assert!(taken.is_some_and(|frame| frame.epoch == 1 && (frame.pts - 2.0).abs() < 1e-9));
        assert!(queue.frames.is_empty());
    }

    #[test]
    fn clear_removes_frames_and_resets_eof() {
        let mut queue = FrameQueue::new(6);
        queue.push(frame(0.1, 0));
        queue.eof = true;
        queue.error = Some("旧错误".to_string());
        queue.clear();
        assert!(queue.frames.is_empty());
        assert!(!queue.eof);
        // clear 只动帧与流尾标记，错误保留供宿主观测。
        assert!(queue.error.is_some());
    }

    #[test]
    fn first_error_is_kept() {
        let mut queue = FrameQueue::new(6);
        queue.set_error("第一条");
        queue.set_error("第二条");
        assert_eq!(queue.take_error().as_deref(), Some("第一条"));
        assert!(queue.take_error().is_none());
    }

    /// 完整生命周期：播放→流尾→seek 重播。
    /// 流尾后取不到新帧（上层保留上一帧）；seek 必须清掉流尾标记与旧帧，
    /// 让新 epoch 的帧能继续显示——否则播到结尾后点播放会卡在最后一帧。
    #[test]
    fn playback_end_then_seek_resumes_with_new_epoch() {
        let mut queue = FrameQueue::new(6);
        // 播放：取走前两帧。
        queue.push(frame(0.1, 0));
        queue.push(frame(0.2, 0));
        assert!(
            queue
                .take_for(0.2, 0)
                .is_some_and(|f| (f.pts - 0.2).abs() < 1e-9)
        );

        // 流尾：解码线程标记 eof，之后取不到新帧（上层沿用缓存画面）。
        queue.eof = true;
        assert!(queue.take_for(1.0, 0).is_none());

        // 迟到的旧 epoch 帧即便混进来，也不能在新纪元被错误显示。
        queue.push(frame(0.3, 0));

        // seek 重播：清队列 + 撤销 eof（对应 DecodeWorker::seek 与解码线程处理 epoch）。
        queue.clear();
        assert!(!queue.eof);
        assert!(queue.frames.is_empty());

        // 新 epoch 的帧能从起点继续显示，旧 epoch 迟到帧已被丢弃。
        queue.push(frame(0.05, 1));
        assert!(
            queue
                .take_for(0.1, 1)
                .is_some_and(|f| f.epoch == 1 && (f.pts - 0.05).abs() < 1e-9)
        );
        assert!(queue.frames.is_empty());
    }
}
