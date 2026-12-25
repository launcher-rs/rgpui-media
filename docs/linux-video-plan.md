# Linux 真实视频生产者：设计与落地清单

> 状态：**v1（CPU 上传）已落地并真机验证；dma-buf 零拷贝仍未实现**（2026-12-16）。
> - 已实现：Linux `RuzoraPlayer`（ruzora 软件解码 + CPU YUV420p→RGBA + 同设备
>   `SurfaceSource::WgpuTexture` 上传），`video().source(path)`/`video().player(...)`
>   在 Linux 可用；音频输出走 `linux-audio` feature（默认关闭时为存根）。
> - 真机（Ubuntu 22.04.5 / kernel 6.8.0-58 / NVIDIA L40S 595.58.03 / X11 xrdp
>   `DISPLAY=:12` / 无声卡）：`probe_media` 解码正常（1280x720 H264，10 帧 + 10
>   音频块）；release 运行 `ruzora_source`，root 截屏可见真实视频帧（自然色块与
>   ffmpeg 抽帧一致，且随时间变化）；debug 首帧明显偏慢（实测约 18s 后可见，未优化构建），release 约 1s 内可见；解码
>   与时钟推进正常。
> - 未完成：VA-API/NVDEC 硬解与 dma-buf 零拷贝（主仓 Linux dma-buf 导入仍为可观测
>   降级跳过）；`linux-audio` 在有声卡+libasound2-dev 机器上的实机验证；更长时 seek/
>   稳定性/内存回归。

## 目标

在 Linux 上让 `video().source(path)` 或显式播放器能播放真实视频，复用本仓既有的
`Player` / 控制条 / 时钟抽象，只替换"解码 + 帧投递"这一半：解码出的帧以 dma-buf
fd 交给渲染器直接导入纹理，避免走 CPU 回读再上传。

## 已核实的主仓接缝（`rgpui` 1.9.0）

这些 API 在 `crates/rgpui/src/elements/surface/mod.rs`，均以
`#[cfg(target_os = "linux")]` 提供，本仓 `rgpui-video-platform` 已 re-export
`SurfaceSource` / `SurfaceProducer`，上层无需直接依赖 rgpui-linux：

- `DmaBufPlane { offset: u32, stride: u32 }`：单平面布局。多平面格式（NV12 的
  Y/UV、P010 等）每平面各一条 stride/offset，只给一个 stride 会在奇数宽度或
  特定驱动对齐要求下花屏。
- `DmaBufFrame { fd, size, fourcc, modifier, planes, acquire_fence, format_kind,
  color_space }`：一帧 dma-buf 描述。
  - `DmaBufFrame::new(fd, size, fourcc, stride)` 建单平面帧；多平面再补 `planes`。
  - `with_format_kind(SurfaceFormatKind)` / `with_color_space(YuvColorSpace)` 声明
    像素类别与色彩语义（视频帧必须显式声明，否则渲染器按 BT.709/limited 兜底）。
- `impl From<DmaBufFrame> for SurfaceSource`：`SurfaceSource::DmaBuf(frame)`，
  `SurfaceProducer::next_frame()` 直接返回它即可。
- `SurfaceSource::with_release(FnOnce)`：帧归还闭包，消费后由渲染器/帧池调用。
  fd 所有权仍在生产者：借用期间保持有效，release 之后才由生产者关闭。
  `DmaBufFrame` 刻意不实现 `Drop`，生命周期完全由生产者 + release 管。

## 解码路线

两条路线按硬件可用性择一，接口对上都是 `SurfaceProducer`：

1. **VA-API**（`libva` / `va-rs` 或手写 FFI）：`vaCreateSurfaces` 建立 surface 池，
   `vaBeginPicture` / `vaRenderPicture` / `vaEndPicture` 解码 H.264/AV1，
   从 `VASurfaceID` 导出 dma-buf fd（`vaExportSurfaceHandle` / `VA_EXT_SURFACE_ACQUIRE`）。
   导出时同时拿到 fourcc、modifier 与每平面 stride/offset，填入 `DmaBufPlane`。
2. **NVDEC**（`cuda` / `cudarc`）：`cuVideoDecoder` 解码到 `CUVIDDECODECREATEINFO`，
   再由 `cuGraphicsResourceGetMappedPointer` / EGL `eglCreateImageKHR` 走
   `dma-buf` 导出。仅在有 NVIDIA 设备且驱动暴露 dma-buf 互操作时可用。

通用要点：

- 解码放后台线程（对齐本仓 `decode.rs` 的 `DecodeWorker` 模型：独占解码器、有界
  队列、满时丢最旧、seek 用 epoch 合并）。fd 与平面元数据随 CPU 帧结构跨线程传递。
- fd 生命周期：生产者持有 `OwnedFd`，导入纹理期间不能关闭；release 闭包触发时才
  drop。多平面可能对应多个 fd，每个平面记录自己属于哪个 fd。
- 显式同步：`acquire_fence` 有则填解码完成的 fence fd；无则 `None`（隐式同步）。
- 色彩语义沿用本仓 `color_space_from_source()`（矩阵/range/transfer），映射到
  `YuvColorSpace` 后逐帧 `with_color_space()`；无 `colr` 回退 BT.709 limited。

## 实现清单（按顺序）

1. `crates/rgpui-video-platform`：新增 Linux-only 的 fd 持有辅助（如 `DmaBufFd`
   newtype + release 闭包封装），只在 `#[cfg(target_os = "linux")]` 编译。
2. 新 crate `crates/rgpui-video-linux`（或本仓内 `linux_source.rs`）：实现
   `VaapiDecoder` / `SurfaceProducer`，产出 `SurfaceSource::DmaBuf`。VA-API 与 NVDEC
   各一个 feature，默认 VA-API。
3. `RuzoraPlayer` 的 Linux 对应物：复用 `Player` trait、`Clock`、控制条接线；解码
   线程与队列沿用 `decode.rs` 的 trait 化成果（届时把 `DecodeWorker` 泛化到"帧源"
   而非绑定 ruzora `VideoSource`）。
4. `video().source(path)` 在 Linux 分支接上新播放器（当前该语法糖仅 Windows）。
5. `examples/ruzora_source.rs` / `multi_video.rs` 去掉"仅 Windows"注释，在 Linux 跑真机。
6. 文档：README「当前边界」去掉 Linux 缺口；TODO 本项勾选完成。

## 验证清单（必须在 Linux 真机完成）

- `cargo check --target x86_64-unknown-linux-gnu -p rgpui-video`（带系统库：
  libva-dev / libdrm-dev / libfontconfig1-dev / libxkbcommon-dev 等）。
- VA-API 机器：`vainfo` 确认 H.264/AV1 profile；播放 sample.mp4，确认画面非空、
  无花屏、颜色正确（NV12 两平面 stride 单独设置时尤其检查奇数宽度）。
- fd 生命周期：反复 seek / 暂停 / 播完，确认无 `EBADF`、无 fd 泄漏
  （`ls /proc/<pid>/fd | wc -l` 稳定）。
- `release` 闭包：帧消费后 fd 被关闭；渲染器仍持有时不提前关闭（用 fence 或延迟
  观察确认无 use-after-close）。
- 与 Windows 路径对齐：同一片源两平台色彩一致（都用容器 `colr` 元数据）。
