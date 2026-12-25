//! Linux 同设备 wgpu 纹理上传器（CPU 上传路径）。
//!
//! 与 Windows 的 [`Uploader`](crate::ruzora_source) 同一模型：纹理必须在 **paint 期**
//! 从 `Window::with_render_device` 借出的窗口渲染设备上创建，产出
//! [`SurfaceSource::WgpuTexture`]（主仓在 Linux 的同设备单纹理路径），渲染器直接建
//! view 采样，免跨设备拷贝。3 槽轮转 + 主仓 [`SurfaceFramePool`] 租约决定「哪一槽
//! 此刻可安全写入」，归还闭包交给 `Window::release_surface_after_present` 隔帧执行。
//!
//! 限制（如实声明）：主仓 Linux 渲染器只支持单纹理 RGBA 采样（无 NV12 双平面着色器
//! 与 dma-buf 导入），因此这里只接受 CPU 转色后的 RGBA 字节；YUV 直传要等主仓接通
//! dma-buf 导入（见 docs/linux-video-plan.md）。

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rgpui::{
    DevicePixels, Size, SurfaceFormatKind, SurfaceFramePool, SurfaceSource, WgpuTextureFrame,
};

/// 轮转纹理数：与主仓帧池的 ring 容量一致（3 槽，最多 2 帧在途，留一帧提前量）。
const SLOT_COUNT: usize = 3;
/// 帧租约的超时兜底：渲染器在窗口销毁/设备丢失时可能不还租约，靠帧池 sweep 回收。
const LEASE_TIMEOUT: Duration = Duration::from_millis(250);

/// 一帧的归还动作：交给主仓 `Window::release_surface_after_present`，隔一个呈现周期执行。
type FrameRelease = Box<dyn FnOnce() + 'static>;

/// RGBA8 同设备纹理上传器。
pub(crate) struct WgpuUploader {
    /// 当前槽位所属设备（`Arc<wgpu::Device>` 指针）；换设备时整批重建。
    device_key: usize,
    slots: Vec<wgpu::Texture>,
    width: u32,
    height: u32,
    /// 槽位租约池：语义同 Windows 上传器；归还闭包捕获 pool clone。
    pool: Rc<RefCell<SurfaceFramePool>>,
}

impl WgpuUploader {
    pub(crate) fn new(width: u32, height: u32) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("视频尺寸必须非零".to_string());
        }
        Ok(Self {
            device_key: 0,
            slots: Vec::new(),
            width,
            height,
            pool: Rc::new(RefCell::new(SurfaceFramePool::new(
                SLOT_COUNT,
                LEASE_TIMEOUT,
            ))),
        })
    }

    /// 槽位必须属于当前借出的渲染设备；换设备（含首帧）时整批重建并重置帧池。
    pub(crate) fn ensure_slots(&mut self, device: &Arc<wgpu::Device>) -> Result<(), String> {
        let key = Arc::as_ptr(device) as usize;
        if self.device_key == key && self.slots.len() == SLOT_COUNT {
            return Ok(());
        }
        self.slots.clear();
        let descriptor = wgpu::TextureDescriptor {
            label: Some("rgpui-video-surface"),
            size: wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // RGBA8、数值按已编码字节直通（CPU 转色保留 sRGB 编码，同 Windows Bgra8 直通）。
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };
        for _ in 0..SLOT_COUNT {
            self.slots.push(device.create_texture(&descriptor));
        }
        self.device_key = key;
        // 换设备后旧纹理全部作废：重建帧池，让在途租约一次性失效。
        *self.pool.borrow_mut() = SurfaceFramePool::new(SLOT_COUNT, LEASE_TIMEOUT);
        Ok(())
    }

    /// 上传一帧 RGBA 像素，返回同设备纹理帧与归还闭包。
    ///
    /// `Ok(None)` 表示帧池在途已满（GPU 可能还在采样旧帧）——沿用 last-good，
    /// 不覆写槽位。wgpu 的 `queue.write_texture` 要求行跨距 256 字节对齐，
    /// 不满足时先复制进对齐的暂存缓冲。
    pub(crate) fn upload(
        &mut self,
        queue: &wgpu::Queue,
        rgba: &[u8],
    ) -> Result<Option<(SurfaceSource, FrameRelease)>, String> {
        let width = self.width as usize;
        let height = self.height as usize;
        let row_bytes = width * 4;
        if rgba.len() < row_bytes * height {
            return Err(format!(
                "帧数据不足: 期望 {} 字节，实际 {} 字节",
                row_bytes * height,
                rgba.len()
            ));
        }
        let lease = self.pool.borrow_mut().acquire(Instant::now());
        let Some(lease) = lease else {
            return Ok(None);
        };
        let slot_index = lease.slot();
        let texture = &self.slots[slot_index];

        let aligned_row = (row_bytes as u32).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        if aligned_row as usize == row_bytes {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes as u32),
                    rows_per_image: Some(height as u32),
                },
                wgpu::Extent3d {
                    width: self.width,
                    height: self.height,
                    depth_or_array_layers: 1,
                },
            );
        } else {
            // 行跨距不对齐：逐行复制进 256 对齐的暂存缓冲再上传。
            let padded_row = aligned_row as usize;
            let mut padded = vec![0u8; padded_row * height];
            for row in 0..height {
                padded[row * padded_row..row * padded_row + row_bytes]
                    .copy_from_slice(&rgba[row * row_bytes..(row + 1) * row_bytes]);
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &padded,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(aligned_row),
                    rows_per_image: Some(height as u32),
                },
                wgpu::Extent3d {
                    width: self.width,
                    height: self.height,
                    depth_or_array_layers: 1,
                },
            );
        }

        let size = Size {
            width: DevicePixels(self.width as i32),
            height: DevicePixels(self.height as i32),
        };
        // CPU 已转色到 RGBA：显式声明 Rgba8，色彩语义按默认（不再走 YUV 转色）。
        let frame = SurfaceSource::WgpuTexture(
            WgpuTextureFrame::new(
                Arc::new(texture.clone()) as Arc<dyn Any + Send + Sync>,
                size,
            )
            .with_format_kind(SurfaceFormatKind::Rgba8),
        );
        let pool = Rc::clone(&self.pool);
        let release: FrameRelease = Box::new(move || {
            pool.borrow_mut().release(lease);
        });
        Ok(Some((frame, release)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 无 GPU 时跳过（AGENTS：GPU 测试不得把渲染器可用性当硬失败）。
    fn headless_pair() -> Option<(Arc<wgpu::Device>, wgpu::Queue)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::GL,
            flags: wgpu::InstanceFlags::default(),
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let adapters = rgpui::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        let adapter = adapters.first()?;
        let (device, queue) =
            rgpui::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
        Some((Arc::new(device), queue))
    }

    fn rgba_fill(width: usize, height: usize, value: u8) -> Vec<u8> {
        let mut data = vec![value; width * height * 4];
        for chunk in data.as_chunks_mut::<4>().0 {
            chunk[3] = 255;
        }
        data
    }

    /// 测试专用：初始化上传器；失败时记断言并返回 `None`（crate 禁 unwrap）。
    fn ready_uploader(
        width: u32,
        height: u32,
    ) -> Option<(Arc<wgpu::Device>, wgpu::Queue, WgpuUploader)> {
        let Some((device, queue)) = headless_pair() else {
            eprintln!("[gpu-test] SKIP：无可用渲染器");
            return None;
        };
        let mut uploader = match WgpuUploader::new(width, height) {
            Ok(uploader) => uploader,
            Err(error) => unreachable!("new({width},{height}) 应成功: {error}"),
        };
        if let Err(error) = uploader.ensure_slots(&device) {
            unreachable!("ensure_slots 应成功: {error}");
        }
        Some((device, queue, uploader))
    }

    #[test]
    fn upload_produces_same_device_wgpu_texture_frame() {
        let Some((_device, queue, mut uploader)) = ready_uploader(64, 32) else {
            return;
        };
        let uploaded = uploader.upload(&queue, &rgba_fill(64, 32, 128));
        let (frame, release) = match uploaded {
            Ok(Some(pair)) => pair,
            Ok(None) => {
                unreachable!("首帧必须能上传");
            }
            Err(error) => {
                unreachable!("上传失败: {error}");
            }
        };
        let SurfaceSource::WgpuTexture(frame) = &frame else {
            unreachable!("应产出 WgpuTexture 帧");
        };
        assert_eq!((frame.size.width.0, frame.size.height.0), (64, 32));
        assert_eq!(frame.format_kind, SurfaceFormatKind::Rgba8);
        // 句柄必须真是 wgpu::Texture（渲染器 downcast 依赖这点）。
        assert!(frame.texture.downcast_ref::<wgpu::Texture>().is_some());
        release();
    }

    /// 奇数宽度（行跨距不是 256 倍数）必须走对齐暂存路径而不是上传失败。
    #[test]
    fn upload_pads_unaligned_row_pitch() {
        // 100 宽 → 400 字节/行，需要 padding 到 512。
        let Some((_device, queue, mut uploader)) = ready_uploader(100, 50) else {
            return;
        };
        let uploaded = uploader.upload(&queue, &rgba_fill(100, 50, 64));
        match uploaded {
            Ok(Some((_, release))) => release(),
            Ok(None) => unreachable!("未对齐行跨距必须能上传"),
            Err(error) => unreachable!("未对齐行跨距上传失败: {error}"),
        }
    }

    /// 租约未归还前最多同时在途 `容量-1` 帧（留一帧提前量）；归还后槽位复用。
    #[test]
    fn pool_exhausted_returns_none_until_release() {
        let Some((_device, queue, mut uploader)) = ready_uploader(16, 16) else {
            return;
        };
        let frame = rgba_fill(16, 16, 200);
        let mut releases = Vec::new();
        // 帧池容量 3 → 允许同时在途 2（`max_in_flight = capacity - 1`）。
        for _ in 0..SLOT_COUNT - 1 {
            match uploader.upload(&queue, &frame) {
                Ok(Some((_, release))) => releases.push(release),
                Ok(None) => {
                    unreachable!("在途上限内必须成功");
                }
                Err(error) => {
                    unreachable!("上传失败: {error}");
                }
            }
        }
        let overflow = uploader.upload(&queue, &frame);
        assert!(
            matches!(&overflow, Ok(None)),
            "在途租约达上限时必须返回 None 沿用 last-good"
        );
        if let Some(release) = releases.pop() {
            release();
        }
        let recovered = uploader.upload(&queue, &frame);
        assert!(
            matches!(&recovered, Ok(Some(_))),
            "归还一个租约后必须能再上传"
        );
        if let Ok(Some((_, release))) = recovered {
            release();
        }
    }

    #[test]
    fn zero_size_is_rejected() {
        assert!(WgpuUploader::new(0, 16).is_err());
        assert!(WgpuUploader::new(16, 0).is_err());
    }
}
