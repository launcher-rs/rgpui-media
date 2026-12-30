//! ruzora 驱动的播放器（Windows）
//!
//! 用 ruzora 的 [`VideoSource`] 打开 MP4，纯 Rust 解码出 YUV 帧，在 paint 期借窗口
//! 渲染设备建 D3D11 纹理，再按 [`SurfaceProducer`](crate::SurfaceProducer)
//! 的 seam 交给 `video()` 元素。控制条读写的是同一个实体，因此 play/pause/seek
//! 既推进时钟，也决定何时向解码器要下一帧。
//!
//! Yuv420p 主路径上传 Y/UV 双平面纹理交给 GPU 转色；其他像素格式先在 CPU 转成 BGRA，
//! 再上传到同设备 BGRA 纹理。两条路径都产出 `local_texture=true` 帧，避免 legacy
//! DXGI 共享句柄跨物理适配器导入失败（实测 `E_INVALIDARG 0x80070057`）。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rgpui::{
    AsyncApp, Context, DevicePixels, SharedTextureFrame, Size, SurfaceFormatKind, SurfaceFramePool,
    SurfaceSource, WeakEntity, YuvColorSpace,
};
use rgpui_windows::WindowsRenderDevice;
use ruzora_playback::{
    MediaTrackInfo, MediaTracks, PlaylistEntry, SubtitlePlaylist, SubtitleSource, VideoSource,
    discover_external_subtitles,
};
use windows::Win32::Graphics::{
    Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_WRITE, D3D11_MAP_WRITE,
        D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
        ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    },
    Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_SAMPLE_DESC,
    },
};
use windows::core::Interface as _;

use crate::{
    Clock, Player,
    audio::{AudioEngine, AudioOutputDevice},
    av_sync_delta_secs as sync_delta_secs,
    color::color_space_from_source,
    decode::{DecodeWorker, DecodedFrame},
    rebase_to_master,
};

/// BGRA8，与渲染器的目标格式一致。
const FORMAT: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
/// 轮转纹理数：与主仓帧池的 ring 容量一致（3 槽，最多 2 帧在途，留一帧提前量）。
const SLOT_COUNT: usize = 3;
/// 帧租约的超时兜底：渲染器在窗口销毁/设备丢失时可能不还租约，靠帧池 sweep 回收。
const LEASE_TIMEOUT: Duration = Duration::from_millis(250);
/// 控制条心跳间隔。
const TICK_INTERVAL: Duration = Duration::from_millis(100);

/// 一帧的归还动作：交给主仓 `Window::release_surface_after_present`，隔一个呈现周期执行。
type FrameRelease = Box<dyn FnOnce() + 'static>;

/// 一对同设备 BGRA 纹理与 CPU 可写暂存纹理。
struct Slot {
    /// 渲染器直接建 SRV 的同设备纹理。
    texture: ID3D11Texture2D,
    /// 每帧把 BGRA 像素写进这里，再复制到纹理。
    staging: ID3D11Texture2D,
}

/// CPU 转色后的 BGRA 纹理上传器（非 Yuv420p 降级路径）。
///
/// 与 [`YuvUploader`] 一样在 paint 期借用窗口渲染设备建纹理，产出 local 帧；
/// 不再走自建 WARP + legacy DXGI 共享句柄，避免跨适配器导入失败。
pub(crate) struct Uploader {
    /// 当前槽位所属设备；换设备时整批重建，避免拿旧设备指针。
    device_ptr: isize,
    context: Option<ID3D11DeviceContext>,
    slots: Vec<Slot>,
    width: u32,
    height: u32,
    /// 槽位租约池：决定「哪一槽此刻可安全写入」，归还由主仓 present 时序驱动。
    /// `Rc<RefCell<_>>` 让归还闭包能捕获 clone，在呈现后才把租约还回来。
    pool: Rc<RefCell<SurfaceFramePool>>,
}

impl Uploader {
    pub(crate) fn new(width: u32, height: u32) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("视频尺寸必须非零".to_string());
        }
        Ok(Self {
            device_ptr: 0,
            context: None,
            slots: Vec::new(),
            width,
            height,
            pool: Rc::new(RefCell::new(SurfaceFramePool::new(
                SLOT_COUNT,
                LEASE_TIMEOUT,
            ))),
        })
    }

    /// 槽位必须属于当前借到的渲染设备；没有设备时返回错误，由调用方降级。
    pub(crate) fn ensure_slots(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
    ) -> Result<(), String> {
        let raw = device.as_raw() as isize;
        if self.device_ptr == raw && self.slots.len() == SLOT_COUNT {
            self.context = Some(context.clone());
            return Ok(());
        }
        self.slots.clear();
        for _ in 0..SLOT_COUNT {
            self.slots
                .push(Self::create_slot(device, self.width, self.height)?);
        }
        self.device_ptr = raw;
        self.context = Some(context.clone());
        // 换设备后旧纹理全部作废：重建帧池，让在途租约一次性失效（generation 也会重置）。
        *self.pool.borrow_mut() = SurfaceFramePool::new(SLOT_COUNT, LEASE_TIMEOUT);
        Ok(())
    }

    /// 建一对「同设备纹理 + staging」，不导出共享句柄。
    fn create_slot(device: &ID3D11Device, width: u32, height: u32) -> Result<Slot, String> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
            .map_err(|error| format!("创建 BGRA 纹理失败: {error}"))?;
        let texture = texture.ok_or_else(|| "BGRA 纹理为空".to_string())?;

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            ..desc
        };
        let mut staging = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
            .map_err(|error| format!("创建 staging 纹理失败: {error}"))?;
        let staging = staging.ok_or_else(|| "staging 纹理为空".to_string())?;

        Ok(Slot { texture, staging })
    }

    /// 上传一帧 BGRA 像素，返回同设备纹理帧与归还闭包。
    ///
    /// `Ok(None)` 表示帧池在途已满（GPU 可能还在采样旧帧）——此时沿用 last-good，
    /// 不强行覆写槽位。租约在 acquire 时拿到，归还闭包交给主仓隔一帧执行。
    pub(crate) fn upload(
        &mut self,
        bgra: &[u8],
    ) -> Result<Option<(SurfaceSource, FrameRelease)>, String> {
        let context = self
            .context
            .as_ref()
            .ok_or_else(|| "BGRA 上传器尚未绑定到渲染设备".to_string())?;
        let width = self.width as usize;
        let height = self.height as usize;
        let row_bytes = width * 4;
        if bgra.len() < row_bytes * height {
            return Err(format!(
                "帧数据不足: 期望 {} 字节，实际 {} 字节",
                row_bytes * height,
                bgra.len()
            ));
        }
        // acquire 会先 sweep 超时租约；池满（在途达上限）时返回 None，沿用上一帧。
        let lease = self.pool.borrow_mut().acquire(Instant::now());
        let Some(lease) = lease else {
            return Ok(None);
        };
        let slot_index = lease.slot();
        let slot = &self.slots[slot_index];
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if let Err(error) =
            unsafe { context.Map(&slot.staging, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped)) }
        {
            // 失败路径也归还租约，别让槽位等到超时 sweep 才回收。
            self.pool.borrow_mut().release(lease);
            return Err(format!("映射 staging 纹理失败: {error}"));
        }
        for y in 0..height {
            let src = &bgra[y * row_bytes..(y + 1) * row_bytes];
            let dst_offset = y * mapped.RowPitch as usize;
            // staging 的 RowPitch 通常等于行字节数，仍按实际 pitch 写更稳。
            let dst = unsafe {
                std::slice::from_raw_parts_mut((mapped.pData as *mut u8).add(dst_offset), row_bytes)
            };
            dst.copy_from_slice(src);
        }
        unsafe {
            context.Unmap(&slot.staging, 0);
            context.CopySubresourceRegion(&slot.texture, 0, 0, 0, 0, &slot.staging, 0, None);
            // 同设备也要 Flush，保证渲染器采样到刚提交的像素。
            context.Flush();
        }
        let texture_ptr = slot.texture.as_raw() as isize;
        let frame = bgra_frame(
            texture_ptr,
            Size {
                width: DevicePixels(self.width as i32),
                height: DevicePixels(self.height as i32),
            },
        );
        let pool = Rc::clone(&self.pool);
        let release: FrameRelease = Box::new(move || {
            pool.borrow_mut().release(lease);
        });
        Ok(Some((frame, release)))
    }
}

/// 双平面 YUV 纹理对：亮度 Y(R8) + 交错色度 UV(R8G8)，各配一个 CPU 可写 staging。
struct YuvSlot {
    y: ID3D11Texture2D,
    y_staging: ID3D11Texture2D,
    uv: ID3D11Texture2D,
    uv_staging: ID3D11Texture2D,
}

/// 把 ruzora 的 Yuv420p 平面直接上传成双平面纹理，转色交给渲染器 GPU。
///
/// 纹理在**窗口渲染设备**上创建（绘制阶段经 `with_render_device` 借出），
/// 产出帧带 `local_texture=true`，渲染器直接建 SRV，避开 legacy DXGI 共享句柄
/// 不能跨物理适配器的问题。3 槽轮转避免写入 GPU 仍在采样的上一张。
struct YuvUploader {
    /// 当前槽位所属设备；换设备时整批重建，避免拿旧设备指针。
    device_ptr: isize,
    context: Option<ID3D11DeviceContext>,
    slots: Vec<YuvSlot>,
    width: u32,
    height: u32,
    /// 槽位租约池，语义同 [`Uploader::pool`]。
    pool: Rc<RefCell<SurfaceFramePool>>,
}

impl YuvUploader {
    fn new(width: u32, height: u32) -> Result<Self, String> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err("YUV420 视频尺寸必须为非零偶数".to_string());
        }
        Ok(Self {
            device_ptr: 0,
            context: None,
            slots: Vec::new(),
            width,
            height,
            pool: Rc::new(RefCell::new(SurfaceFramePool::new(
                SLOT_COUNT,
                LEASE_TIMEOUT,
            ))),
        })
    }

    /// 槽位必须属于当前借到的渲染设备；没有设备时返回错误，由调用方降级。
    pub(crate) fn ensure_slots(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
    ) -> Result<(), String> {
        let raw = device.as_raw() as isize;
        if self.device_ptr == raw && self.slots.len() == SLOT_COUNT {
            self.context = Some(context.clone());
            return Ok(());
        }
        self.slots.clear();
        for _ in 0..SLOT_COUNT {
            self.slots
                .push(Self::create_slot(device, self.width, self.height)?);
        }
        self.device_ptr = raw;
        self.context = Some(context.clone());
        // 换设备后旧纹理全部作废：重建帧池。
        *self.pool.borrow_mut() = SurfaceFramePool::new(SLOT_COUNT, LEASE_TIMEOUT);
        Ok(())
    }

    /// 建一对 Y/UV 纹理及其 staging；Y 为 w×h R8，UV 为 w/2×h/2 R8G8。
    fn create_slot(device: &ID3D11Device, width: u32, height: u32) -> Result<YuvSlot, String> {
        let make = |w: u32, h: u32, format| -> Result<(ID3D11Texture2D, ID3D11Texture2D), String> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                // 同设备快路径不需要共享标志；渲染器直接借指针建 SRV。
                MiscFlags: 0,
            };
            let mut texture = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
                .map_err(|e| format!("创建 YUV 纹理失败: {e}"))?;
            let texture = texture.ok_or_else(|| "YUV 纹理为空".to_string())?;
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            let mut staging = None;
            unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
                .map_err(|e| format!("创建 YUV staging 失败: {e}"))?;
            let staging = staging.ok_or_else(|| "YUV staging 为空".to_string())?;
            Ok((texture, staging))
        };
        let (y, y_staging) = make(width, height, DXGI_FORMAT_R8_UNORM)?;
        let (uv, uv_staging) = make(width / 2, height / 2, DXGI_FORMAT_R8G8_UNORM)?;
        Ok(YuvSlot {
            y,
            y_staging,
            uv,
            uv_staging,
        })
    }

    /// 写一行像素到 staging 的映射内存，按实际 RowPitch 步进。
    fn write_rows(mapped: &D3D11_MAPPED_SUBRESOURCE, rows: usize, row_bytes: usize, src: &[u8]) {
        for row in 0..rows {
            let dst = unsafe {
                (mapped.pData as *mut u8)
                    .add(row * mapped.RowPitch as usize)
                    .add(0)
            };
            let src_row = &src[row * row_bytes..(row + 1) * row_bytes];
            unsafe { std::ptr::copy_nonoverlapping(src_row.as_ptr(), dst, row_bytes) };
        }
    }

    /// 上传一帧 Yuv420p（紧凑三平面 Y + U + V），按声明的色彩语义返回双平面纹理帧与归还闭包。
    ///
    /// `Ok(None)` 表示帧池在途已满，沿用 last-good（语义同 [`Uploader::upload`]）。
    fn upload(
        &mut self,
        data: &[u8],
        color: YuvColorSpace,
    ) -> Result<Option<(SurfaceSource, FrameRelease)>, String> {
        let context = self
            .context
            .as_ref()
            .ok_or_else(|| "YUV 上传器尚未绑定到渲染设备".to_string())?;
        let width = self.width as usize;
        let height = self.height as usize;
        let y_len = width * height;
        let uv_len = y_len / 4;
        if data.len() < y_len + uv_len * 2 {
            return Err(format!(
                "YUV420 帧数据不足: 期望 {} 字节，实际 {} 字节",
                y_len + uv_len * 2,
                data.len()
            ));
        }
        let lease = self.pool.borrow_mut().acquire(Instant::now());
        let Some(lease) = lease else {
            return Ok(None);
        };
        let slot_index = lease.slot();
        let slot = &self.slots[slot_index];

        // Y 平面：逐行写 staging。
        let mut y_mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if let Err(error) =
            unsafe { context.Map(&slot.y_staging, 0, D3D11_MAP_WRITE, 0, Some(&mut y_mapped)) }
        {
            // 失败路径也归还租约，别让槽位等到超时 sweep 才回收。
            self.pool.borrow_mut().release(lease);
            return Err(format!("映射 Y staging 失败: {error}"));
        }
        Self::write_rows(&y_mapped, height, width, &data[..y_len]);
        unsafe { context.Unmap(&slot.y_staging, 0) };

        // UV 平面：把 U/V 交错成 R8G8（每行 w/2 个像素，每像素 2 字节）。
        let (u_plane, v_plane) = (
            &data[y_len..y_len + uv_len],
            &data[y_len + uv_len..y_len + uv_len * 2],
        );
        let uv_interleaved = interleave_uv(u_plane, v_plane);
        let mut uv_mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if let Err(error) = unsafe {
            context.Map(
                &slot.uv_staging,
                0,
                D3D11_MAP_WRITE,
                0,
                Some(&mut uv_mapped),
            )
        } {
            self.pool.borrow_mut().release(lease);
            return Err(format!("映射 UV staging 失败: {error}"));
        }
        Self::write_rows(&uv_mapped, height / 2, width, &uv_interleaved);
        unsafe { context.Unmap(&slot.uv_staging, 0) };

        // 复制到可采样纹理并 Flush（同设备也需 Flush 保证渲染器读到新像素）。
        unsafe {
            context.CopySubresourceRegion(&slot.y, 0, 0, 0, 0, &slot.y_staging, 0, None);
            context.CopySubresourceRegion(&slot.uv, 0, 0, 0, 0, &slot.uv_staging, 0, None);
            context.Flush();
        }
        let y_ptr = slot.y.as_raw() as isize;
        let uv_ptr = slot.uv.as_raw() as isize;
        let frame = yuv_frame(
            y_ptr,
            uv_ptr,
            Size {
                width: DevicePixels(self.width as i32),
                height: DevicePixels(self.height as i32),
            },
            color,
        );
        let pool = Rc::clone(&self.pool);
        let release: FrameRelease = Box::new(move || {
            pool.borrow_mut().release(lease);
        });
        Ok(Some((frame, release)))
    }
}

/// 把同设备 Y/UV 纹理指针包成一帧供渲染器采样。
///
/// `new_bi_planar` 标记 `local_texture=true`：`handle` 是 IUnknown 指针而非 DXGI 共享句柄。
/// `color` 来自容器色彩元数据（缺失时回退 BT.709），决定渲染器的转色矩阵与范围。
fn yuv_frame(
    y_ptr: isize,
    uv_ptr: isize,
    size: Size<DevicePixels>,
    color: YuvColorSpace,
) -> SurfaceSource {
    SurfaceSource::SharedTexture(
        SharedTextureFrame::new_bi_planar(
            y_ptr,
            uv_ptr,
            size,
            DXGI_FORMAT_R8_UNORM.0 as u32,
            DXGI_FORMAT_R8G8_UNORM.0 as u32,
        )
        .with_format_kind(SurfaceFormatKind::Nv12)
        .with_color_space(color),
    )
}

/// 把同设备 BGRA 纹理指针包成一帧供渲染器采样。
///
/// `new_local_texture` 标记 `handle` 是 IUnknown 指针而非 DXGI 共享句柄；
/// 显式声明 [`SurfaceFormatKind::Bgra8`]：CPU 已转色，渲染器走普通采样路径。
fn bgra_frame(texture_ptr: isize, size: Size<DevicePixels>) -> SurfaceSource {
    SurfaceSource::SharedTexture(
        SharedTextureFrame::new_local_texture(texture_ptr, size, FORMAT.0 as u32)
            .with_format_kind(SurfaceFormatKind::Bgra8),
    )
}

/// 把 Yuv420p 的 U、V 两个平面交错成 NV12 口径的 `[u0,v0,u1,v1,...]`。
fn interleave_uv(u: &[u8], v: &[u8]) -> Vec<u8> {
    debug_assert_eq!(u.len(), v.len());
    let mut out = Vec::with_capacity(u.len() * 2);
    for (u, v) in u.iter().zip(v.iter()) {
        out.push(*u);
        out.push(*v);
    }
    out
}

/// 一个真实视频的播放会话：ruzora 解码 + 时钟 + 共享纹理上传。
pub struct RuzoraPlayer {
    /// 视频尺寸（物理像素），建上传器与对外 `size()` 用；解码器已移入 `decoder`。
    width: u32,
    height: u32,
    /// 逐帧色彩语义，来自容器 `colr` 盒（缺失时回退 BT.709）。
    color_space: YuvColorSpace,
    /// 独占 `VideoSource` 的后台解码线程；UI 侧只写控制状态、取当前帧。
    decoder: DecodeWorker,
    clock: Clock,
    /// GPU 转色路径：Yuv420p 帧直接上传双平面纹理。
    yuv_uploader: YuvUploader,
    /// CPU 转色降级路径：非 YUV420 帧转 BGRA 后上传。
    uploader: Uploader,
    /// 最近一次呈现的帧。暂停或等下一帧时沿用它，避免画面消失。
    last_surface: Option<SurfaceSource>,
    /// 本帧上传产生的归还闭包，由 paint 取走挂到主仓 present 延迟队列。
    /// 与 `last_surface` 配套：只有产出新帧时才有值，沿用缓存时不登记归还。
    pending_release: Option<FrameRelease>,
    /// 音量（0.0..=1.0）与静音状态，与音频引擎共享。
    volume: f32,
    muted: bool,
    /// 音频输出引擎（Windows 默认输出设备）；无音频轨/无声卡时内部记错，视频照常播。
    audio: AudioEngine,
    /// 内嵌/外挂字幕播放列表；没有字幕时为空。
    subtitles: SubtitlePlaylist,
    /// 可选音频轨清单（打开时从媒体清单读取，含语言/编码/声道信息）。
    audio_tracks: Vec<MediaTrackInfo>,
    /// 当前音轨在清单中的下标。
    audio_track_index: usize,
    heartbeat_started: bool,
    /// 最近一次上传错误，供宿主观测（解码错误由 `decoder` 在取帧时合并进来）。
    last_error: Option<String>,
}

impl RuzoraPlayer {
    /// 打开一个媒体文件。解码器由 ruzora 按视频轨编码自动选择。
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let source = VideoSource::open(path).map_err(|error| error.to_string())?;
        let audio = AudioEngine::start(path);
        // 字幕加载失败不影响播放：内嵌轨全部进列表，再追加同名外挂字幕。
        let mut subtitles = SubtitleSource::open(path)
            .ok()
            .and_then(|source| SubtitlePlaylist::from_source(&source).ok())
            .unwrap_or_default();
        for external in discover_external_subtitles(path) {
            let _ = subtitles.push_external(external);
        }
        // 音轨清单保留完整描述（语言/编码/声道），供选轨 UI 展示；读取失败时退化为不可切换。
        let audio_tracks: Vec<MediaTrackInfo> = MediaTracks::open(path)
            .map(|tracks| tracks.audio_tracks().cloned().collect())
            .unwrap_or_default();
        Self::from_source(source, audio, subtitles, audio_tracks)
    }

    /// 从网络 URI（HLS）打开。
    ///
    /// 网络来源暂不做字幕与多轨枚举；音轨切换也留待后续。
    pub fn open_uri(uri: &str) -> Result<Self, String> {
        let source = VideoSource::open_uri(uri).map_err(|error| error.to_string())?;
        let audio = AudioEngine::start_uri(uri);
        Self::from_source(source, audio, SubtitlePlaylist::default(), Vec::new())
    }

    /// 用已打开的组件构造播放器。
    fn from_source(
        source: VideoSource,
        audio: AudioEngine,
        subtitles: SubtitlePlaylist,
        audio_tracks: Vec<MediaTrackInfo>,
    ) -> Result<Self, String> {
        let width = source.width();
        let height = source.height();
        // 色彩元数据在 source 移入解码线程前取走；缺失时统一回退 BT.709 limited。
        let color_space = color_space_from_source(
            source.color_space(),
            source.color_range(),
            source.color_transfer(),
        );
        let yuv_uploader = YuvUploader::new(width, height)?;
        let uploader = Uploader::new(width, height)?;
        let clock = Clock::new(
            source
                .duration()
                .map(|secs| Duration::try_from_secs_f64(secs.max(0.0)).unwrap_or_default()),
            true,
        );
        // 解码器独占 source；RuzoraPlayer 只留下解码句柄与上传器。
        let decoder = DecodeWorker::new(source);
        Ok(Self {
            width,
            height,
            color_space,
            decoder,
            clock,
            yuv_uploader,
            uploader,
            last_surface: None,
            pending_release: None,
            volume: 1.0,
            muted: false,
            audio,
            subtitles,
            audio_tracks,
            audio_track_index: 0,
            heartbeat_started: false,
            last_error: None,
        })
    }

    /// 当前时刻应显示的字幕文本；无字幕或字幕未启用时返回 `None`。
    pub fn subtitle_text(&self) -> Option<String> {
        self.subtitles
            .text_at(self.clock.position_at(Instant::now()).as_secs_f64())
    }

    /// 字幕时间偏移（毫秒）：正值让字幕延后，切换轨后保持。
    pub fn set_subtitle_offset_ms(&mut self, offset_ms: i64) {
        self.subtitles.set_offset_ms(offset_ms);
    }

    /// 开关字幕显示。
    pub fn set_subtitles_enabled(&mut self, enabled: bool) {
        self.subtitles.set_enabled(enabled);
    }

    /// 切换字幕开关。
    pub fn toggle_subtitles(&mut self) {
        self.subtitles.toggle();
    }

    /// 下一条字幕轨（循环）。
    pub fn next_subtitle_track(&mut self) {
        self.subtitles.next();
    }

    /// 上一条字幕轨（循环）。
    pub fn previous_subtitle_track(&mut self) {
        self.subtitles.previous();
    }

    /// 可选字幕轨数量（内嵌 + 外挂）。
    pub fn subtitle_track_count(&self) -> usize {
        self.subtitles.len()
    }

    /// 当前字幕轨的条目数（UI 判断是否有字幕可显示）。
    pub fn subtitle_cue_count(&self) -> usize {
        self.subtitles
            .current()
            .map(|entry| entry.track.len())
            .unwrap_or(0)
    }

    /// 可选字幕轨条目（内嵌 + 外挂，按列表顺序）。
    pub fn subtitle_tracks(&self) -> &[PlaylistEntry] {
        self.subtitles.entries()
    }

    /// 当前字幕轨在列表中的下标。
    pub fn current_subtitle_track(&self) -> usize {
        self.subtitles.current_index()
    }

    /// 按列表下标选择字幕轨；越界时保持原选择（由 ruzora 状态机处理）。
    pub fn set_subtitle_track(&mut self, index: usize) {
        self.subtitles.set_current(index);
    }

    /// 字幕当前是否启用显示。
    pub fn subtitles_enabled(&self) -> bool {
        self.subtitles.is_enabled()
    }

    /// 可选音频轨清单（语言、编码、声道等，供选轨 UI 展示）。
    pub fn audio_tracks(&self) -> &[MediaTrackInfo] {
        &self.audio_tracks
    }

    /// 当前音轨在清单中的下标；没有音频轨时返回 `None`。
    pub fn current_audio_track_index(&self) -> Option<usize> {
        (!self.audio_tracks.is_empty()).then_some(self.audio_track_index)
    }

    /// 可切换的音轨数量。
    pub fn audio_track_count(&self) -> usize {
        self.audio_tracks.len()
    }

    /// 当前请求的音轨 ID；`None` 表示容器默认轨。
    pub fn current_audio_track(&self) -> Option<u32> {
        self.audio.audio_track()
    }

    /// 切到下一条音轨（循环）；跳过缺少容器 ID 的轨道，音频线程保留当前播放位置。
    pub fn next_audio_track(&mut self) {
        let len = self.audio_tracks.len();
        if len == 0 {
            return;
        }
        for offset in 1..=len {
            let index = (self.audio_track_index + offset) % len;
            if let Some(id) = self.audio_tracks[index].track_id {
                self.audio_track_index = index;
                self.audio.set_audio_track(Some(id));
                return;
            }
        }
    }

    /// 按清单下标选择音轨；越界或缺少容器 ID 时返回 `false` 并保持原选择。
    pub fn set_audio_track_index(&mut self, index: usize) -> bool {
        let Some(track) = self.audio_tracks.get(index) else {
            return false;
        };
        let Some(id) = track.track_id else {
            return false;
        };
        self.audio_track_index = index;
        self.audio.set_audio_track(Some(id));
        true
    }

    /// 选择音轨；`None` 回到容器默认轨。
    pub fn set_audio_track(&mut self, track_id: Option<u32>) {
        if let Some(id) = track_id
            && let Some(index) = self
                .audio_tracks
                .iter()
                .position(|track| track.track_id == Some(id))
        {
            self.audio_track_index = index;
        }
        self.audio.set_audio_track(track_id);
    }

    /// 最近一次解码/上传错误。
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 音频侧错误（没有音频轨、没有输出设备、格式不支持等）。
    /// 音频失败不影响视频播放，只是没有声音。
    pub fn audio_error(&self) -> Option<String> {
        self.audio.last_error()
    }

    /// 音频主时钟在源时间轴上的位置；无音轨/无声卡/音轨播完时返回 `None`。
    /// 心跳用它校正画面，宿主观测时可用来核对音画差。
    pub fn audio_playback_position(&self) -> Option<Duration> {
        self.audio.playback_position()
    }

    /// 画面位置减音频位置（秒）：正 = 画面提前，负 = 画面落后。
    ///
    /// 只读、不额外占状态；没有可信音频主时钟时返回 `None`。供真机逐拍采样，
    /// 量化音画差与校正效果——心跳的死区是 40ms，校正后该值应在死区附近波动。
    /// 口径统一走 [`crate::av_sync_delta_secs`]。
    pub fn av_sync_delta_secs(&self) -> Option<f64> {
        let video = self.clock.position_at(Instant::now()).as_secs_f64();
        sync_delta_secs(
            video,
            self.audio
                .playback_position()
                .map(|position| position.as_secs_f64()),
        )
    }

    /// 当前可用音频输出设备：返回可持久化的稳定 ID 与展示名。
    ///
    /// 列表在每次调用时重新枚举；ID 跨插拔稳定，展示名可能变化，界面应重新读取。
    pub fn audio_output_devices() -> Vec<AudioOutputDevice> {
        AudioEngine::output_devices()
    }

    /// 旧展示名列表；仅用于兼容，不能用来稳定选路。
    #[deprecated(note = "改用 audio_output_devices() 获取稳定 ID")]
    pub fn audio_output_device_names() -> Vec<String> {
        Self::audio_output_devices()
            .into_iter()
            .map(|device| device.name)
            .collect()
    }

    /// 按稳定 ID 切换输出设备；解码位置保持不变，缓冲会清空避免两路设备串音。
    /// 设备已拔掉或 ID 无效时保留旧流，错误可从 [`Self::audio_error`] 读取。
    pub fn set_audio_output_device_id(&self, id: &str) {
        self.audio.set_output_device_id(Some(id.to_string()));
    }

    /// 回到宿主默认输出设备。
    pub fn set_default_audio_output_device(&self) {
        self.audio.set_output_device_id(None);
    }

    /// 当前请求的稳定设备 ID；`None` 表示宿主默认设备。
    pub fn audio_output_device_id(&self) -> Option<String> {
        self.audio.output_device_id()
    }

    /// 旧下标切换 API；仅作为兼容层，内部会换算成稳定 ID。
    #[deprecated(note = "改用 set_audio_output_device_id(id)")]
    #[allow(deprecated)]
    pub fn set_audio_output_device(&self, index: u64) {
        self.audio.set_output_device(index);
    }

    /// 旧下标查询 API；仅作为兼容层，真实选择以 [`Self::audio_output_device_id`] 为准。
    #[deprecated(note = "改用 audio_output_device_id()")]
    #[allow(deprecated)]
    pub fn audio_output_device(&self) -> u64 {
        self.audio.output_device()
    }

    /// 视频尺寸（物理像素）。
    pub fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.width as i32),
            height: DevicePixels(self.height as i32),
        }
    }

    /// 启动控制条心跳。
    pub fn start_heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.heartbeat_started {
            return;
        }
        self.heartbeat_started = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK_INTERVAL).await;
                let playing = this.update(cx, |player, _| {
                    let now = Instant::now();
                    // 播到总长就停住，控制条不会一直显示「播放中」。
                    if player
                        .clock
                        .duration()
                        .is_some_and(|duration| player.clock.position_at(now) >= duration)
                    {
                        player.clock.pause(now);
                        player.audio.set_playing(false);
                        player.decoder.set_playing(false);
                    }
                    // 音频是主时钟：有可信位置时只挪动画面，不回拨音频；
                    // 无音轨/无声卡/音轨播完则回落墙钟，保持原行为。
                    rebase_to_master(&mut player.clock, now, player.audio.playback_position())
                });
                match playing {
                    Ok(true) => {
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        })
        .detach();
    }

    /// 只有 Yuv420p 的平面布局能直接上传双平面纹理交给 GPU 转色；
    /// 其余格式（含 Nv12——它的 UV 已是交错布局，与 Yuv420p 不同）都退回 CPU 转 BGRA。
    fn uses_gpu_yuv_path(format: ruzora_video::PixelFormat) -> bool {
        format == ruzora_video::PixelFormat::Yuv420p
    }

    /// 把 ruzora 的平面帧转成 BGRA 像素（非 YUV420 格式的降级路径）。
    fn to_bgra_data(&self, data: &[u8], format: ruzora_video::PixelFormat) -> Option<Vec<u8>> {
        // data 已经是 ruzora-video 的紧凑平面布局（from_core_frame 的产物）。
        let frame =
            ruzora_video::VideoFrame::from_data(self.width, self.height, format, data.to_vec());
        let rgba = frame.to_rgba()?;
        if rgba.width != self.width || rgba.height != self.height {
            return None;
        }
        let mut bgra = vec![0u8; rgba.data.len()];
        for (src, dst) in rgba
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .zip(bgra.as_chunks_mut::<4>().0)
        {
            // RGBA → BGRA：DXGI 的 B8G8R8A8 内存布局。
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        Some(bgra)
    }

    /// 开始或恢复播放。播到结尾后再播时把解码器也拉回起点：时钟会从头走，
    /// 但解码器不重置的话画面会停在最后一帧（或卡在等旧 pts 的待显帧上）。
    fn resume(&mut self, now: Instant) {
        let at_end = self
            .clock
            .duration()
            .is_some_and(|duration| self.clock.position_at(now) >= duration);
        if self.decoder.is_eof() || at_end {
            // 解码线程在后台 seek 到起点并清空队列；音频同步回起点。
            self.decoder.seek(0.0);
            self.audio.seek(0.0);
        } else if self.audio.has_ended() {
            // 音轨已播完但画面还在继续（音轨短于视频）：按当前位置重新供时。
            self.audio.seek(self.clock.position_at(now).as_secs_f64());
        }
        self.clock.play(now);
        self.audio.set_playing(true);
        self.decoder.set_playing(true);
    }

    /// 取一帧当前应显示的画面，连同它的归还闭包。返回 `None` 表示沿用上一帧。
    ///
    /// 解码已在后台线程完成并放进有界队列，这里只做「取当前帧 + 上传纹理」，
    /// 不再在 UI / paint 线程同步解码，重编码或高分辨率视频不会卡住界面。
    /// 上传器用帧池租约选槽位；池满时返回 `None`，由调用方沿用缓存，不覆写在途帧。
    fn frame_for_now(&mut self, now: Duration) -> Option<(SurfaceSource, FrameRelease)> {
        // 解码线程的错误合并到播放器诊断槽；画面本身不因此中断。
        if let Some(error) = self.decoder.take_error() {
            self.last_error = Some(error);
        }
        let DecodedFrame {
            data, format, pts, ..
        } = self.decoder.frame_for(now.as_secs_f64())?;
        // 防御：解码线程产出的帧 pts 若意外晚于当前时刻，本帧不显示（正常已被队列过滤）。
        if Duration::try_from_secs_f64(pts).unwrap_or_default() > now {
            return None;
        }
        // Yuv420p（ruzora 解码器的实际输出）走 GPU 转色；
        // Nv12 单平面布局不同、其余格式也各异，统一退回 CPU 转 BGRA（降级路径）。
        let uploaded = if Self::uses_gpu_yuv_path(format) {
            self.yuv_uploader.upload(&data, self.color_space)
        } else {
            match self.to_bgra_data(&data, format) {
                Some(bgra) => self.uploader.upload(&bgra),
                None => Err("解码帧无法转换为 BGRA".to_string()),
            }
        };
        match uploaded {
            // Ok(None) = 帧池在途已满，沿用 last-good；不产生归还闭包。
            Ok(framed) => framed,
            Err(error) => {
                self.last_error = Some(error);
                None
            }
        }
    }

    /// 把带归还闭包的新帧存入缓存；`source` 走通用的 present，`release` 暂存供本次
    /// paint 取走。沿用缓存时不产生归还闭包，避免重复归还同一租约。
    fn present_framed(
        &mut self,
        fresh: Option<(SurfaceSource, FrameRelease)>,
    ) -> Option<SurfaceSource> {
        let (source, release) = match fresh {
            Some((source, release)) => (Some(source), Some(release)),
            None => (None, None),
        };
        if let Some(release) = release {
            self.pending_release = Some(release);
        }
        present(&mut self.last_surface, source)
    }
}

/// 有新帧就更新缓存并呈现；没有就沿用缓存里的上一帧。
///
/// 暂停、seek 后的等待、解码跟不上时都会没有新帧。此时返回上一帧而不是 `None`——
/// 视图拿到 `None` 会画空盒子，看起来像视频凭空消失。
fn present(
    cached: &mut Option<SurfaceSource>,
    fresh: Option<SurfaceSource>,
) -> Option<SurfaceSource> {
    match fresh {
        Some(source) => {
            *cached = Some(source.clone());
            Some(source)
        }
        None => cached.clone(),
    }
}

impl Player for RuzoraPlayer {
    fn surface(&mut self) -> Option<SurfaceSource> {
        let fresh = if self.clock.is_playing() {
            self.frame_for_now(self.clock.position_at(Instant::now()))
        } else {
            None
        };
        self.present_framed(fresh)
    }

    fn surface_with_device(&mut self, device: &mut dyn std::any::Any) -> Option<SurfaceSource> {
        let Some(handle) = device.downcast_mut::<WindowsRenderDevice>() else {
            return self.last_surface.clone();
        };
        // 主路径与降级路径都绑定当前渲染设备；换设备时各自重建纹理。
        for result in [
            self.yuv_uploader
                .ensure_slots(&handle.device, &handle.device_context),
            self.uploader
                .ensure_slots(&handle.device, &handle.device_context),
        ] {
            if let Err(error) = result {
                self.last_error = Some(error);
                return self.last_surface.clone();
            }
        }
        let fresh = if self.clock.is_playing() {
            self.frame_for_now(self.clock.position_at(Instant::now()))
        } else {
            None
        };
        self.present_framed(fresh)
    }

    fn take_release(&mut self) -> Option<FrameRelease> {
        self.pending_release.take()
    }

    fn is_playing(&self) -> bool {
        self.clock.is_playing()
    }

    fn play(&mut self) {
        self.resume(Instant::now());
    }

    fn pause(&mut self) {
        self.clock.pause(Instant::now());
        self.audio.set_playing(false);
        self.decoder.set_playing(false);
    }

    fn toggle(&mut self) {
        let now = Instant::now();
        self.clock.cancel_scrub();
        if self.clock.is_playing() {
            self.clock.pause(now);
            self.audio.set_playing(false);
            self.decoder.set_playing(false);
        } else {
            self.resume(now);
        }
    }

    fn position(&self) -> Duration {
        self.clock.position_at(Instant::now())
    }

    fn subtitle_text(&self) -> Option<String> {
        // 显式调用固有方法，避免与 trait 方法同名时产生歧义
        RuzoraPlayer::subtitle_text(self)
    }

    fn toggle_subtitles(&mut self) {
        RuzoraPlayer::toggle_subtitles(self);
    }

    fn next_subtitle_track(&mut self) {
        RuzoraPlayer::next_subtitle_track(self);
    }

    fn next_audio_track(&mut self) {
        RuzoraPlayer::next_audio_track(self);
    }

    fn duration(&self) -> Option<Duration> {
        self.clock.duration()
    }

    fn is_seekable(&self) -> bool {
        true
    }

    fn seek(&mut self, to: Duration) {
        let now = Instant::now();
        self.clock.seek(now, to);
        // 用时钟钳制后的位置，音视频与解码三者对齐到同一目标。
        // decoder.seek 自增 epoch 并清队列，旧位置的迟到帧会被过滤。
        let target = self.clock.position_at(now);
        self.decoder.seek(target.as_secs_f64());
        self.audio.seek(target.as_secs_f64());
    }

    fn volume(&self) -> f32 {
        self.volume
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        self.audio.set_volume(self.volume);
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.audio.set_muted(muted);
    }

    fn playback_rate(&self) -> f32 {
        self.clock.rate()
    }

    fn set_playback_rate(&mut self, rate: f32) {
        self.clock.set_rate(Instant::now(), rate);
        self.audio.set_rate(self.clock.rate());
    }

    fn scrub_started(&mut self) {
        self.clock.scrub_started(Instant::now());
        self.audio.set_playing(self.clock.is_playing());
        self.decoder.set_playing(self.clock.is_playing());
    }

    fn scrub_ended(&mut self) {
        self.clock.scrub_ended(Instant::now());
        self.audio.set_playing(self.clock.is_playing());
        self.decoder.set_playing(self.clock.is_playing());
    }

    fn scrubbing(&self) -> bool {
        self.clock.scrubbing()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RuzoraPlayer, SLOT_COUNT, Uploader, YuvUploader, bgra_frame, interleave_uv, present,
        yuv_frame,
    };
    // seek 等方法来自 Player trait
    use crate::Player;
    use rgpui::{
        DevicePixels, SharedTextureFrame, Size, SurfaceFormatKind, SurfaceSource, TransferFunction,
        YuvColorSpace, YuvMatrix, YuvRange,
    };
    use rgpui_windows::WindowsRenderDevice;
    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
                D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                ID3D11Texture2D,
            },
        },
    };
    use windows::core::Interface as _;

    /// U/V 平面必须按 [u0,v0,u1,v1,...] 交错，才能被 R8G8 色度纹理正确采样。
    #[test]
    fn uv_planes_interleave_into_nv12_order() {
        assert_eq!(
            interleave_uv(&[1, 3, 5], &[2, 4, 6]),
            vec![1, 2, 3, 4, 5, 6]
        );
        assert!(interleave_uv(&[], &[]).is_empty());
    }

    /// 上传的帧必须声明 BGRA：ruzora 已把 YUV 转成 BGRA，渲染器据此选采样路径。
    #[test]
    fn uploaded_frame_declares_bgra_format() {
        let source = bgra_frame(
            42,
            Size {
                width: DevicePixels(4),
                height: DevicePixels(4),
            },
        );
        assert_eq!(source.format_kind(), SurfaceFormatKind::Bgra8);
        assert!(matches!(
            &source,
            SurfaceSource::SharedTexture(frame) if frame.is_local_texture()
        ));
    }

    /// 上传的帧必须声明 NV12 与传入的色彩语义，否则渲染器会退回单平面 RGBA 路径画出空白。
    #[test]
    fn uploaded_yuv_frame_declares_nv12_and_given_color() {
        let custom = YuvColorSpace::new(YuvMatrix::Bt601, YuvRange::Full, TransferFunction::Srgb);
        let source = yuv_frame(
            17,
            23,
            Size {
                width: DevicePixels(8),
                height: DevicePixels(4),
            },
            custom,
        );
        assert_eq!(source.format_kind(), SurfaceFormatKind::Nv12);
        assert_eq!(source.color_space(), custom);
    }

    /// 只有 Yuv420p 走 GPU 双平面转色；其余 6 种格式（尤其 Nv12）都走 CPU→BGRA 降级。
    /// 这是帧格式路由的核心判定，选错会画出空白或偏色。
    #[test]
    fn only_yuv420p_takes_gpu_path() {
        use ruzora_video::PixelFormat;
        assert!(RuzoraPlayer::uses_gpu_yuv_path(PixelFormat::Yuv420p));
        for format in [
            PixelFormat::Nv12,
            PixelFormat::Rgb8,
            PixelFormat::Rgba8,
            PixelFormat::Bgr8,
            PixelFormat::Bgra8,
            PixelFormat::Gray8,
        ] {
            assert!(
                !RuzoraPlayer::uses_gpu_yuv_path(format),
                "{format:?} 应走 CPU→BGRA 降级路径"
            );
        }
    }

    /// 借两台不同的 WARP 设备时，BGRA 上传器必须整批重建纹理，使新槽位归属新设备。
    #[test]
    fn bgra_uploader_rebuilds_slots_on_device_switch() {
        let Some((device_a, context_a)) = create_warp_device() else {
            return;
        };
        let Some((device_b, context_b)) = create_warp_device() else {
            return;
        };
        // 两台 WARP 设备必须是不同实例，否则测不出「切换」。
        assert_ne!(device_a.as_raw(), device_b.as_raw());
        let Ok(mut uploader) = Uploader::new(2, 2) else {
            return;
        };

        let handle_a = WindowsRenderDevice {
            device: device_a.clone(),
            device_context: context_a,
        };
        if uploader
            .ensure_slots(&handle_a.device, &handle_a.device_context)
            .is_err()
        {
            return;
        }
        let ptr_a = uploader.device_ptr;

        let handle_b = WindowsRenderDevice {
            device: device_b.clone(),
            device_context: context_b,
        };
        if uploader
            .ensure_slots(&handle_b.device, &handle_b.device_context)
            .is_err()
        {
            return;
        }
        // 设备指针变化，且每个槽位的纹理都归属新设备：沿用旧设备纹理会拿到无效 SRV。
        // 不比较纹理地址——COM 对象释放后内存分配器可能把同一地址复用给新对象。
        assert_eq!(ptr_a, device_a.as_raw() as isize);
        assert_eq!(uploader.device_ptr, device_b.as_raw() as isize);
        assert_ne!(uploader.device_ptr, ptr_a);
        for slot in &uploader.slots {
            let Ok(owner) = (unsafe { slot.texture.GetDevice() }) else {
                return;
            };
            assert_eq!(owner.as_raw(), device_b.as_raw());
        }
        assert_eq!(uploader.slots.len(), SLOT_COUNT);
        // 换设备后帧池重建：无在途租约，全部槽位空闲。
        assert!(uploader.pool.borrow().is_idle());
    }

    /// 帧池在途满时上传返回 `Ok(None)`（沿用 last-good），归还一帧后恢复上传。
    /// 这是接入帧池的核心行为：绝不覆写 GPU 可能仍在采样的在途纹理。
    #[test]
    fn uploader_defers_when_pool_full_and_resumes_after_release() {
        let Some((device, context)) = create_warp_device() else {
            return;
        };
        let Ok(mut uploader) = Uploader::new(2, 2) else {
            return;
        };
        let handle = WindowsRenderDevice {
            device,
            device_context: context,
        };
        if uploader
            .ensure_slots(&handle.device, &handle.device_context)
            .is_err()
        {
            return;
        }
        // 2x2 BGRA 像素（内容不重要，这里验证租约流转）。
        let pixels = [128u8; 16];

        // ring 容量 3、max_in_flight=2：前两帧成功并各带一个归还闭包。
        let Ok(Some((_f1, release1))) = uploader.upload(&pixels) else {
            return;
        };
        let Ok(Some((_f2, _release2))) = uploader.upload(&pixels) else {
            return;
        };
        assert_eq!(uploader.pool.borrow().in_flight(), 2);
        // 第三帧在途已满，必须退让而不是覆写在途槽位。
        assert!(matches!(uploader.upload(&pixels), Ok(None)));

        // 归还第一帧后空出一个在途名额，上传恢复。
        release1();
        assert_eq!(uploader.pool.borrow().in_flight(), 1);
        assert!(matches!(uploader.upload(&pixels), Ok(Some(_))));
    }

    /// 借两台不同的 WARP 设备时，YUV 上传器同样必须整批重建 Y/UV 纹理，归属新设备。
    #[test]
    fn yuv_uploader_rebuilds_slots_on_device_switch() {
        let Some((device_a, context_a)) = create_warp_device() else {
            return;
        };
        let Some((device_b, context_b)) = create_warp_device() else {
            return;
        };
        assert_ne!(device_a.as_raw(), device_b.as_raw());
        let Ok(mut uploader) = YuvUploader::new(2, 2) else {
            return;
        };

        let handle_a = WindowsRenderDevice {
            device: device_a.clone(),
            device_context: context_a,
        };
        if uploader
            .ensure_slots(&handle_a.device, &handle_a.device_context)
            .is_err()
        {
            return;
        }
        let ptr_a = uploader.device_ptr;

        let handle_b = WindowsRenderDevice {
            device: device_b.clone(),
            device_context: context_b,
        };
        if uploader
            .ensure_slots(&handle_b.device, &handle_b.device_context)
            .is_err()
        {
            return;
        }
        assert_eq!(ptr_a, device_a.as_raw() as isize);
        assert_eq!(uploader.device_ptr, device_b.as_raw() as isize);
        assert_ne!(uploader.device_ptr, ptr_a);
        // 同样按归属校验，不比较纹理地址（COM 地址可能复用）。
        for slot in &uploader.slots {
            let Ok(y_owner) = (unsafe { slot.y.GetDevice() }) else {
                return;
            };
            let Ok(uv_owner) = (unsafe { slot.uv.GetDevice() }) else {
                return;
            };
            assert_eq!(y_owner.as_raw(), device_b.as_raw());
            assert_eq!(uv_owner.as_raw(), device_b.as_raw());
        }
        assert_eq!(uploader.slots.len(), SLOT_COUNT);
        assert!(uploader.pool.borrow().is_idle());
    }

    /// 创建一台 WARP 设备；驱动不可用或创建失败时返回 `None`，让 GPU 测试无设备跳过。
    fn create_warp_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .ok()?;
        Some((device?, context?))
    }

    /// BGRA 降级路径在借到的设备上建纹理，产出 local 帧，并能读回刚上传的像素。
    #[test]
    fn bgra_fallback_uploads_to_borrowed_device_texture() {
        let Some((device, context)) = create_warp_device() else {
            return;
        };
        let Ok(mut uploader) = Uploader::new(2, 2) else {
            return;
        };
        let handle = WindowsRenderDevice {
            device: device.clone(),
            device_context: context.clone(),
        };
        if uploader
            .ensure_slots(&handle.device, &handle.device_context)
            .is_err()
        {
            return;
        }

        // 2x2 BGRA：红、绿 / 蓝、白。
        let pixels = [
            0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255,
        ];
        // 帧池刚建好、无在途租约，首帧应成功上传并带归还闭包。
        let Ok(Some((SurfaceSource::SharedTexture(frame), _release))) = uploader.upload(&pixels)
        else {
            return;
        };
        assert!(frame.is_local_texture());

        let raw = frame.handle as *mut core::ffi::c_void;
        let Some(borrowed) = (unsafe { ID3D11Texture2D::from_raw_borrowed(&raw) }) else {
            return;
        };
        let texture = borrowed.clone();
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let read_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..desc
        };
        let mut staging = None;
        if unsafe { device.CreateTexture2D(&read_desc, None, Some(&mut staging)) }.is_err() {
            return;
        }
        let Some(staging) = staging else {
            return;
        };
        unsafe {
            context.CopySubresourceRegion(&staging, 0, 0, 0, 0, &texture, 0, None);
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            return;
        }
        let base = mapped.pData as *const u8;
        let row0 = unsafe { std::slice::from_raw_parts(base, 8) };
        let row1 = unsafe { std::slice::from_raw_parts(base.add(mapped.RowPitch as usize), 8) };
        unsafe { context.Unmap(&staging, 0) };

        assert_eq!(&row0[0..4], &[0, 0, 255, 255]);
        assert_eq!(&row1[4..8], &[255, 255, 255, 255]);
    }

    /// 用不同句柄造一帧，便于断言呈现的是哪一帧。
    fn frame(handle: isize) -> SurfaceSource {
        SurfaceSource::SharedTexture(SharedTextureFrame::new(
            handle,
            Size {
                width: DevicePixels(4),
                height: DevicePixels(4),
            },
            0,
        ))
    }

    fn handle(source: Option<SurfaceSource>) -> Option<isize> {
        match source {
            Some(SurfaceSource::SharedTexture(frame)) => Some(frame.handle),
            _ => None,
        }
    }

    #[test]
    fn fresh_frame_is_shown_and_cached() {
        let mut cached = None;
        let shown = present(&mut cached, Some(frame(1)));
        assert_eq!(handle(shown), Some(1));
        assert_eq!(handle(cached), Some(1));
    }

    #[test]
    fn no_fresh_frame_reuses_last_one() {
        let mut cached = Some(frame(7));
        // 暂停、seek 等待、解码跟不上：没有新帧时仍呈现缓存，画面不消失。
        let shown = present(&mut cached, None);
        assert_eq!(handle(shown), Some(7));
        assert_eq!(handle(cached), Some(7));
    }

    #[test]
    fn no_frame_at_all_shows_nothing() {
        let mut cached = None;
        assert!(present(&mut cached, None).is_none());
    }

    #[test]
    fn newer_frame_replaces_cache() {
        let mut cached = Some(frame(1));
        let shown = present(&mut cached, Some(frame(2)));
        assert_eq!(handle(shown), Some(2));
        assert_eq!(handle(cached), Some(2));
    }

    /// 字幕文本随播放位置变化：外挂 SRT 在 1-3 秒可见，seek 之后应更新。
    #[test]
    fn subtitle_text_follows_position() {
        let sample = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ruzora/assets/sample.mp4");
        let Ok(mut player) = RuzoraPlayer::open(&sample) else {
            return;
        };
        assert_eq!(player.subtitle_text(), None, "样例无内嵌字幕");

        let dir = std::env::temp_dir().join("rgpui_video_subtitle_text");
        let _ = std::fs::create_dir_all(&dir);
        let srt = dir.join("test.srt");
        assert!(
            std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:03,000\n你好\n").is_ok(),
            "写测试字幕失败"
        );
        let mut playlist = ruzora_playback::SubtitlePlaylist::new();
        let pushed = playlist.push_external(&srt);
        assert!(pushed.is_ok(), "加载字幕失败: {pushed:?}");
        player.subtitles = playlist;
        assert_eq!(player.subtitle_tracks().len(), 1);
        assert_eq!(player.current_subtitle_track(), 0);
        assert!(player.subtitles_enabled());
        player.set_subtitle_track(9);
        assert_eq!(player.current_subtitle_track(), 0, "越界选轨应保持原选择");

        assert_eq!(player.subtitle_text(), None, "0 秒时字幕尚未开始");
        player.seek(std::time::Duration::from_secs(1));
        assert_eq!(player.subtitle_text().as_deref(), Some("你好"));
        player.seek(std::time::Duration::from_secs(5));
        assert_eq!(player.subtitle_text(), None, "字幕结束后不再显示");

        // 关闭字幕与时间偏移
        player.seek(std::time::Duration::from_secs(1));
        player.set_subtitles_enabled(false);
        assert!(!player.subtitles_enabled());
        assert_eq!(player.subtitle_text(), None);
        player.set_subtitles_enabled(true);
        assert!(player.subtitles_enabled());
        player.set_subtitle_offset_ms(1500);
        assert_eq!(player.subtitle_text(), None, "延后 1.5 秒后 1 秒处不可见");
        player.seek(std::time::Duration::from_secs(3));
        assert_eq!(player.subtitle_text().as_deref(), Some("你好"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 音频轨清单应保留语言/编码描述，并支持按下标选择与越界拒绝。
    #[test]
    fn audio_track_list_supports_index_selection() {
        let multi = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ruzora/assets/formats/mkv_h264_2audio.mkv");
        if !multi.exists() {
            return;
        }
        let Ok(mut player) = RuzoraPlayer::open(&multi) else {
            return;
        };
        assert_eq!(player.audio_track_count(), player.audio_tracks().len());
        let switchable: Vec<usize> = player
            .audio_tracks()
            .iter()
            .enumerate()
            .filter_map(|(index, track)| track.track_id.map(|_| index))
            .collect();
        assert!(switchable.len() >= 2, "样例应有至少两条可切换音轨");
        let first = switchable[0];
        let second = switchable[1];
        assert!(player.audio_tracks()[first].describe().contains("音频"));
        assert!(player.set_audio_track_index(first));
        assert_eq!(player.current_audio_track_index(), Some(first));
        assert!(player.set_audio_track_index(second));
        assert_eq!(player.current_audio_track_index(), Some(second));
        assert!(!player.set_audio_track_index(999), "越界下标应被拒绝");
        assert_eq!(player.current_audio_track_index(), Some(second));
    }
}
