//! 音视频生产者的平台接缝。
//!
//! rgpui 核心拥有消费者的一半：[`SurfaceSource`]（渲染器采样的载荷）与
//! [`SurfaceProducer`]（生产者的单方法接口）。本 crate 拥有喂给它的一半——
//! 平台解码器、捕获管线或 3D 渲染器要实现的东西，让视频、截图、引擎视口
//! 都以同一种方式抵达 `surface()` 元素。
//!
//! 这一层刻意只谈 surface，不谈 video：节拍与帧池是 video 的形状，3D 视口
//! 没有这些。共享的只有一帧 surface，所以这里只重新导出核心的帧词汇，
//! 供上层 video crate 与未来的平台解码器 crate 共用同一套类型。

pub use rgpui::{SurfaceProducer, SurfaceSource};

#[cfg(test)]
mod tests {
    use super::SurfaceProducer;
    use rgpui::SurfaceSource;

    #[test]
    fn a_producer_may_have_nothing_and_is_object_safe() {
        struct Nothing;

        impl SurfaceProducer for Nothing {
            fn next_frame(&mut self) -> Option<SurfaceSource> {
                None
            }
        }

        let mut producer: Box<dyn SurfaceProducer> = Box::new(Nothing);
        assert!(producer.next_frame().is_none());
    }
}
