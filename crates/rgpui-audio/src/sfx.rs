//! 音效并发池：按资源限流 + 全局上限 + 最早淘汰。

use crate::ids::{AudioSourceId, VoiceId};

/// 池中活跃的音效语音。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveSfx {
    voice: VoiceId,
    source: AudioSourceId,
}

/// 音效并发池：决定「新音效响起时需要停掉哪些旧音效」。
///
/// 规则：每种资源最多 `max_per_source` 个并发，全池最多 `max_global` 个；超限时
/// **最早启动**的语音被淘汰（先淘汰同资源最早的，再淘汰全局最早的，按淘汰顺序
/// 返回）。池只管名额，不碰解码 / 输出——申请到名额后由调用方经
/// [`crate::AudioBackend::play`] 播放语音，并把 [`SfxPool::acquire`] 返回的淘汰语音
/// 逐个 `stop`，语音自然结束后调用 [`SfxPool::release`] 归还名额。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SfxPool {
    max_global: usize,
    max_per_source: usize,
    active: Vec<ActiveSfx>,
}

impl SfxPool {
    /// 创建并发池；两个上限都会至少取 1（传 `0` 视为 `1`）。
    pub fn new(max_global: usize, max_per_source: usize) -> Self {
        Self {
            max_global: max_global.max(1),
            max_per_source: max_per_source.max(1),
            active: Vec::new(),
        }
    }

    /// 全局并发上限。
    pub fn max_global(&self) -> usize {
        self.max_global
    }

    /// 单资源并发上限。
    pub fn max_per_source(&self) -> usize {
        self.max_per_source
    }

    /// 当前活跃语音数。
    pub fn len(&self) -> usize {
        self.active.len()
    }

    /// 池是否为空。
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// 某资源当前活跃数。
    pub fn active_for(&self, source: &AudioSourceId) -> usize {
        self.active.iter().filter(|a| &a.source == source).count()
    }

    /// 新语音已启动后登记名额；返回因上限被淘汰、需要调用方停止的语音（按淘汰顺序）。
    ///
    /// 每次调用都先登记新语音，再按「先同资源、后全局」的顺序淘汰最早语音；正常情况下
    /// 返回值最多为 1 个（同资源超限被淘汰后已满足全局上限），按顺序遍历即可。
    pub fn acquire(&mut self, source: AudioSourceId, voice: VoiceId) -> Vec<VoiceId> {
        self.active.push(ActiveSfx {
            voice,
            source: source.clone(),
        });
        let mut evicted = Vec::new();

        // 同资源限流：淘汰该资源最早的语音（新语音在末尾，不会淘汰自己）。
        while self.active.iter().filter(|a| a.source == source).count() > self.max_per_source {
            let Some(pos) = self.active.iter().position(|a| a.source == source) else {
                break;
            };
            let removed = self.active.remove(pos);
            evicted.push(removed.voice);
        }

        // 全局上限：淘汰全池最早的语音。
        while self.active.len() > self.max_global {
            let removed = self.active.remove(0);
            evicted.push(removed.voice);
        }

        evicted
    }

    /// 语音自然结束（或调用方手动停止）后归还名额；返回是否找到该句柄。
    pub fn release(&mut self, voice: VoiceId) -> bool {
        if let Some(pos) = self.active.iter().position(|a| a.voice == voice) {
            self.active.remove(pos);
            true
        } else {
            false
        }
    }

    /// 批量归还自然结束的语音名额（通常直接传 [`AudioBackend::take_finished`] 的结果）。
    ///
    /// 返回实际找到并释放的句柄数；未知句柄忽略。
    pub fn release_finished(&mut self, finished: &[VoiceId]) -> usize {
        finished
            .iter()
            .filter(|voice| self.release(**voice))
            .count()
    }

    /// 清空池并返回全部活跃语音（用于暂停 / 切场景时统一停声）。
    pub fn clear(&mut self) -> Vec<VoiceId> {
        self.active.drain(..).map(|a| a.voice).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 便捷构造测试资源键。
    fn source(name: &str) -> AudioSourceId {
        AudioSourceId::from(name)
    }

    #[test]
    fn new_clamps_limits_to_at_least_one() {
        let pool = SfxPool::new(0, 0);
        assert_eq!(pool.max_global(), 1);
        assert_eq!(pool.max_per_source(), 1);
    }

    #[test]
    fn acquire_evicts_oldest_of_same_source_first() {
        let mut pool = SfxPool::new(10, 2);
        let jump = source("jump");
        assert!(pool.acquire(jump.clone(), VoiceId::new(1)).is_empty());
        assert!(pool.acquire(jump.clone(), VoiceId::new(2)).is_empty());
        assert_eq!(pool.active_for(&jump), 2);

        // 第三个同资源 → 淘汰最旧的 1，2 保留。
        assert_eq!(
            pool.acquire(jump.clone(), VoiceId::new(3)),
            vec![VoiceId::new(1)]
        );
        assert_eq!(pool.active_for(&jump), 2);
        assert_eq!(pool.len(), 2);
    }

    #[test]
    fn acquire_evicts_global_oldest_when_global_limit_hit() {
        let mut pool = SfxPool::new(2, 5);
        assert!(pool.acquire(source("a"), VoiceId::new(1)).is_empty());
        assert!(pool.acquire(source("b"), VoiceId::new(2)).is_empty());

        // 全局已满，新语音 c 挤掉全池最早的 1。
        assert_eq!(
            pool.acquire(source("c"), VoiceId::new(3)),
            vec![VoiceId::new(1)]
        );
        assert_eq!(pool.len(), 2);
        assert_eq!(pool.active_for(&source("a")), 0);
        assert_eq!(pool.active_for(&source("c")), 1);
    }

    #[test]
    fn release_frees_slot_and_unknown_handle_is_safe() {
        let mut pool = SfxPool::new(1, 1);
        let _ = pool.acquire(source("a"), VoiceId::new(1));
        assert_eq!(pool.len(), 1);

        // 释放后名额可用，新语音不再被淘汰。
        assert!(pool.release(VoiceId::new(1)));
        assert!(pool.is_empty());
        assert!(!pool.release(VoiceId::new(1)));
        assert!(pool.acquire(source("b"), VoiceId::new(2)).is_empty());
    }

    #[test]
    fn release_finished_returns_released_count() {
        let mut pool = SfxPool::new(4, 4);
        assert!(pool.acquire(source("a"), VoiceId::new(1)).is_empty());
        assert!(pool.acquire(source("b"), VoiceId::new(2)).is_empty());

        assert_eq!(
            pool.release_finished(&[VoiceId::new(1), VoiceId::new(99)]),
            1
        );
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.release_finished(&[VoiceId::new(2)]), 1);
        assert!(pool.is_empty());
    }

    #[test]
    fn clear_returns_all_active_voices_and_empties_the_pool() {
        let mut pool = SfxPool::new(4, 4);
        let _ = pool.acquire(source("a"), VoiceId::new(1));
        let _ = pool.acquire(source("b"), VoiceId::new(2));
        assert_eq!(pool.clear(), vec![VoiceId::new(1), VoiceId::new(2)]);
        assert!(pool.is_empty());
    }
}
