# AGENTS.md - rgpui-video 开发指南

本文件记录 `rgpui-media` 仓库的开发边界、分层、门禁与踩坑。框架原理和 Surface 接缝定义读隔壁 `rgpui` 的 `docs/` / `skills/`；解码器细节读 `../ruzora/`。中文环境，文本读取优先用 Read / Glob / Grep，含中文输出的 PowerShell 命令注意 UTF-8。

## 仓库边界

- 本仓库是**独立播放器库**，不是 `rgpui` 主仓的一部分。
  - `rgpui` 主仓拥有核心接缝：`SurfaceSource`、`SurfaceProducer`、`Surface`、`YuvColorSpace`、`YuvToRgb`、`PlaybackClock`、`Window::with_render_device`。
  - 本仓库拥有：`Player` trait、`video()` 元素、控制条、`RuzoraPlayer`、`TransportPlayer`、平台解码器接入。
  - `../ruzora` 拥有 MP4 解复用、H.264 / AV1 解码与容器 `colr` 色彩元数据解析；本仓库只消费 `VideoSource` / `VideoFrame` 及其色彩访问器。
- `rgpui` 系列走已发布的 registry 1.9.0（`rgpui` / `rgpui-platform` / `rgpui-windows` /
  `rgpui-wgpu` / `rgpui-android`），`ruzora` 系列走 registry 0.3.0（`ruzora-audio` /
  `ruzora-container` / `ruzora-playback` / `ruzora-video`）。
  保持 crate 名和 `use rgpui::…` 写法不变；以后升级主仓只改 workspace 版本号。
- 真实视频在 Windows（D3D11）与 Linux/Android（wgpu CPU 上传）接通；macOS 是 compile-only
  占位（降级空画面），各平台都要保证对应 CI 能编译。
- `Player` trait 是后端接缝：FFmpeg / VideoToolbox / VA-API 等解码后端实现它后用
  `video().player(entity)` 接入。`video().source(path)` 专指 ruzora 快捷方式，不要让它
  根据 feature 隐式切换后端。FFmpeg 可选后端（feature `ffmpeg`，默认关）用 `ffmpeg-next` 9.1
  链接本机 FFmpeg 共享库（不引 CLI 进程），当前只有 Windows 真机路径（`FfmpegPlayer`），
  其它平台保留可编译占位；GStreamer 仍是后续可选方向。
- 本仓 CI 在 `.github/workflows/ci.yml`：Windows job 跑 fmt/clippy/test/build examples（WARP 真跑），
  macOS/Linux job 只 `cargo check --lib`。`rgpui`（1.9.0）与 `ruzora`（0.3.0）都走 registry，
  CI 不需要额外 checkout 兄弟仓库。

## 结构

- `crates/rgpui-video/src/rgpui_video.rs`：`Video` 元素、`Player` trait、`FrameReader`、`BorrowedDeviceFrame`（paint 期取帧）、默认控制条；根模块重导出 `rgpui::{SurfaceProducer, SurfaceSource}`（不单独拆 platform crate，3D 视口 / 截图等可直接使用 `rgpui` 的类型）。
- `crates/rgpui-video/src/ruzora_source.rs`：Windows 的 `RuzoraPlayer`，编排时钟/控制条/纹理上传，持有 `DecodeWorker` 与 `AudioEngine` 两个句柄；本文件不碰解码器，也不在 UI 线程解码。
- `crates/rgpui-video/src/ffmpeg_backend.rs`：可选 feature `ffmpeg` 的 `FfmpegPlayer`（Windows：后台视频线程解 BGRA 帧进有界队列、cpal 音频线程 + 环形缓冲、D3D11 同设备上传（复用 `ruzora_source::Uploader`）、音频主时钟 / seek / 暂停 / 音量）；`ffmpeg_backend_stub.rs` 为其它平台的编译占位。
- `crates/rgpui-video/src/gst_backend.rs`：可选 feature `gstreamer` 的 `GstPlayer`（Windows：`playbin` 管线负责解复用/解码/音频输出/音画同步，视频经 `videoconvert ! video/x-raw(BGRA) ! appsink` 交单槽最新帧，paint 期复用 `Uploader` 上传；bus 线程收集错误/EOS）；`gst_backend_stub.rs` 为其它平台的编译占位。
- `crates/rgpui-video/src/decode.rs`：`DecodeWorker` 独占 `VideoSource` 的后台解码线程 + 有界帧队列（满时丢最旧帧、seek 用 epoch 合并）；UI 只写原子控制量并按当前时间取最新可显示帧。
- `crates/rgpui-video/src/audio.rs`：Windows 音频输出（ruzora-audio 流式解码 + cpal/WASAPI 专用线程、环形缓冲、带限多相 sinc 重采样、输出设备枚举与运行时切换）。
- `crates/rgpui-video/src/transport_player.rs`：把任意 `SurfaceProducer` 包成带 transport 的 `Player`。
- `crates/rgpui-video/src/media.rs`：统一导出 ruzora 的播放列表、轨道清单与媒体元数据（标签/封面/章节/时长），提供 `probe_metadata` / `probe_tracks` / `playlist_from_paths` 薄封装。
- `crates/rgpui-video/src/controls.rs`：无头 `Transport` 状态与 HTML5 形状控制条（含全屏按钮）。
- `crates/ruplayer/`：桌面参考播放器二进制（音视频播放、播放列表/循环/随机、元数据/封面/章节、字幕/多音轨、文件对话框/拖放/快捷键）；音频-only 通过 `AudioPlayer`（持有 `CpalRuzoraBackend` 并实现 `Player`）复用 `video_controls`。改公开 API 时同步检查 ruplayer 是否仍编译并运行。
- `crates/rgpui-video/src/shortcuts.rs`：按键映射与 seek/音量边界的纯逻辑；事件绑定与 transport
  动作应用留在 `rgpui_video.rs` 的 `shortcut_handler` / `apply_transport_shortcut`，可无头测试。
- `examples/`：
  - `player.rs`：Windows 彩条生产者 + 控制条（无解码器）。
  - `ruzora_player.rs`：显式创建 `RuzoraPlayer` 实体并传给 `video().player(...)` 的真实播放示例。
  - `ruzora_source.rs`：`video().source(...)` 语法糖的真实播放示例。
  - `multi_video.rs`：一窗两个独立 `RuzoraPlayer` 实体 + 外部统一 play/pause/seek 按钮，
    验证控制条与各实体状态同步、实体间互不串扰。
  - `playlist_player.rs`：播放列表 / 循环模式 + 媒体元数据（标题/封面/章节/时长）面板，演示按列表切视频与多音轨/字幕轨清单。
  - `ffmpeg_player.rs`：FFmpeg 后端示例（`required-features = ["ffmpeg"]`），显式 `video().player(FfmpegPlayer 实体)`。
  - `gst_player.rs`：GStreamer 后端示例（`required-features = ["gstreamer"]`），显式 `video().player(GstPlayer 实体)`。

## 关键约束

### 帧与设备

- **纹理必须在 paint 期借窗口渲染设备创建**：`Window::with_render_device` 有 `debug_assert_paint()`，在 render / layout 阶段调用会直接断言失败。取帧走 `Player::surface_with_device()`，由 `BorrowedDeviceFrame::paint` 触发。
- **解码在后台线程、上传在 paint 期**：`VideoSource` 是 `Send`（`FormatReader`/`VideoDecoder` 皆 Send），独占于 `decode.rs` 的专用线程；D3D11 设备上下文不是线程安全的，纹理上传只能留在 `ruzora_source.rs` 的 paint 路径。两者之间传的是展平后的 CPU 帧数据（`Vec<u8>`）。不要在解码线程碰设备，也不要在 UI 线程同步 `next_frame()`。
- `Player::surface_with_device(&mut dyn Any)` 默认退回 `surface()`；新播放器如果要同设备纹理必须覆写它，并在回调里 downcast 到 `rgpui_windows::WindowsRenderDevice`。
- 优先产出 `local_texture=true` 帧：纹理由当前窗口设备在 paint 期建好，渲染器直接建 SRV。切换设备时上传器必须整批重建纹理，不能沿用旧设备指针。
- legacy DXGI 共享句柄（`new_bi_planar_shared()` / `new()`）只适用于同一适配器跨设备；WARP ↔ 硬件适配器实测 `OpenSharedResource` 返回 `E_INVALIDARG (0x80070057)`。不要把自建 WARP 设备的 local 指针交给渲染器，曾导致 `0xC000041D` 崩溃。
- 帧槽位由主仓 `SurfaceFramePool` 租约管理（不是固定轮转）：上传器 paint 期 `acquire`，池满（在途达上限）时返回 `None` 沿用 last-good、绝不覆写 GPU 可能仍在采样的纹理；归还闭包随帧经 `Player::take_release()` 交给 `Window::release_surface_after_present`，隔一帧执行；换设备时重建帧池使旧租约失效。生产者仍持有 COM 引用保证渲染期有效，不要跨帧缓存裸指针。自有 `SurfaceProducer`（非播放器）不走帧池，`take_release` 默认 `None`。

### 色彩与格式

- 每一帧都要显式声明 `format_kind()` / `color_space()`。双平面构造器虽默认 NV12，但播放器不声明时渲染器会退回单平面 RGBA 路径，画面整块空白。
- Yuv420p（ruzora 实测输出）上传为 Y(R8) + UV(R8G8) 双平面，UV 由 `interleave_uv()` 交错成 `[u0,v0,u1,v1,…]`，声明 `SurfaceFormatKind::Nv12` + 片源对应的 `YuvColorSpace`，转色由 Windows `surface_yuv` 管线完成。
- 非 Yuv420p 先在 CPU 转 BGRA，再上传同设备 BGRA 纹理，声明 `SurfaceFormatKind::Bgra8`，走普通采样路径降级。
- 色彩语义来自容器 `colr` 盒：ruzora 解析 MP4 `nclx/nclc` 填入 `VideoParams` 的三个字符串，`VideoSource` 暴露访问器；本仓 `color_space_from_source()` 映射为主仓 `YuvColorSpace`（matrix/range/transfer 逐维独立回退），`RuzoraPlayer::open` 取一次、逐帧声明。**没有 `colr` 或未知取值回退 BT.709 limited sRGB**，不要因为映射就以为任意片源都正确。改这条链路要同时改 ruzora（容器/playback）与本仓，且先推 ruzora。
- HDR transfer（PQ/HLG）只作为 `YuvColorSpace::transfer` 声明交给渲染器 OETF，不进线性矩阵推导；`to_rgb()` 只吃 matrix + range。
- UI 音量是 `0.0..=1.0` 的感知滑块值，不是线性增益：cpal 回调统一走 `audio.rs::volume_gain()` 的平方映射；新增输出路径不要绕过它直接乘滑块值。
- 播放倍率不改变音高：`Feeder` 的插值只做源/设备采样率转换；时间伸缩由 `ActiveStretcher` 负责——默认 `TimeStretcher` 整帧复制/丢弃，打开 `wsola-stretch` feature 后换成纯 Rust WSOLA。不要再把 `rate` 乘回重采样 `step`，否则 1.5x/2x 会变调；设备采样率/声道变化时按新参数重建 stretcher，不要只 reset。改后端或优化 DSP 后跑 `audio.rs::stretch_throughput` ignored 基准（两套 feature 各一次）记录实时倍率，数据写在 TODO 的性能基准章节；默认后端维持低开销，WSOLA 只作可选 feature。
- 音频实现可参考用户的 ruvox 录音项目（只读）：cpal 全采样格式转换、实时回调只做轻活 + 有界通道、设备枚举的顺序在 UI 与管线之间保持一致；本项目不修改 ruvox，迁移是长期选项。
- 输出设备选择以 cpal 0.18 的稳定 `DeviceId` 为唯一可信来源：界面存序列化 ID（`None`=宿主默认），音频线程解析 ID 反查设备并重建流；展示名和下标只用于兼容/展示，不要拿来做选路。切换失败保留旧流并写 `audio_error()`，不要因为一次切换失败就结束音频线程。
- 多声道到输出设备的下混统一用 `ruzora_audio::DownmixMatrix`（`AudioSource::channel_layout()` 提供真实源布局；Opus 多声道是 Vorbis 顺序，不要按 WAVE 顺序猜）：不要再手写「取前 N 声道」，那会丢掉中置人声与环绕；输出声道数变化时重建矩阵（`Feeder::reconfigure` 已接）。
- 音画同步是**音频主时钟、视频跟随**：位置 = 锚点 + `played_samples / output_rate * playback_rate`。seek / 变速 / 换设备必须先 `anchor_audio_position()` 结算旧段再切基准；音轨播完或排空时置 `audio_ended` 停止供时，seek 清除。`Clock::sync_to_audio` 只改画面时钟，40ms 死区内只 rebase、单次最多校正 250ms，暂停/拖动不校正；不要回拨音频或用重采样追赶，否则会引入音调变化与卡顿。无音频时回落墙钟。心跳的选路集中在 `rebase_to_master` 纯函数里，改选路必须同步补它的单测；音画差用只读的 `av_sync_delta_secs()` 观测，不要在播放器里攒额外状态。

### 代码风格与测试

- `rgpui-video` lib 顶部 `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`：用 `ok_or_else` / `let … else` / 返回错误，不用 `unwrap` / `expect` / `panic!`。示例 crate 不适用该 lint。
- 函数与关键逻辑写中文注释；公开 API 用 `///`。改公开 API 同步改 README / TODO / 主仓 `skills/rgpui/references/widgets.md`。
- 修 bug 先让测试失败再修；真实像素路径用 WARP 读回测试（看得到具体像素），不要只断言“没报错”。
- 测试不依赖墙钟 sleep；心跳节拍用 `clock.rebase` / 测试调度器推进。GPU 测试要能无设备跳过，不把 WARP 可用性当硬失败。
- 真实视频示例开窗必须按主显示器 `visible_bounds()` 用 `fit_size()` 等比缩放画面与窗口，不要把片源的 4K 原始尺寸直接当窗口尺寸——小屏会显示不全。缩放后 view 的 `.w/.h` 与开窗尺寸必须取自同一份结果。
- 排查「窗口活着但没画面/没声音」先跑 `examples/probe_media.rs` 看实际解出的帧/样本数，不要只看进程是否存活：`Mp4Demuxer` 底层用 symphonia 探测，实际接受 WebM；WebM/Opus 音轨由 `ruzora-audio` 的 `opus.rs` 解码（symphonia 0.6 本身无 Opus codec）：1/2 声道用纯 Rust `opus-rs`（非 C 绑定），>2 声道用纯 Rust `opuscule` 的 `MsDecoder` 按 `OpusHead` channel mapping 解 surround，不引 C。测试素材 `../ruzora/assets/opus_test.webm`（立体声）与 `../ruzora/assets/opus_51.webm`（5.1）。
- 仓库没有 `AGENTS` 之外的反模式脚本；可借用主仓 `../rgpui/scripts/agent-audit.py --json --deny warn` 扫本仓 diff。

## 常用命令

从窄到宽，能在小范围验证就不跑全量：

```bash
cargo check --offline -p rgpui-video
cargo fmt --all
cargo clippy --offline --workspace --all-targets -- -D warnings
cargo test --offline -p rgpui-video
cargo build --offline -p rgpui-video --example ruzora_player
cargo run --offline -p rgpui-video --example ruzora_player -- [视频路径]
cargo run --offline -p ruplayer -- [媒体路径...]
python ../rgpui/scripts/agent-audit.py --json --deny warn
```

Windows 上 CI / 本地都用 `--offline`；新增依赖前确认本地缓存与 CI 都能拉到。只改文档不需要编译。演示截图、stderr 日志等临时产物放 `target/`，不要提交。

### 可选 FFmpeg 后端（feature `ffmpeg`，默认关闭）

- 依赖 `ffmpeg-next = "9.1"`（`ffmpeg-sys-next` 绑定），默认 feature 不启用，默认 CI 门禁不编译它。
- 本机需 FFmpeg 9.1 **shared** 构建（推荐 BtbN `ffmpeg-n9.1-latest-win64-lgpl-shared-9.1.zip`，LGPL 避免与仓库 Apache-2.0 再分发冲突），其中 `lib/pkgconfig`、`lib/*.lib`、`include/`、`bin/*.dll` 都要有。
- Windows 构建/测试/运行环境变量（示例路径按本机调整）：

```powershell
$ff = 'C:\code\tools\ffmpeg-btbn\ffmpeg-n9.1-latest-win64-lgpl-shared-9.1'
$env:PKG_CONFIG_PATH = "$ff\lib\pkgconfig"
$env:PKG_CONFIG = 'F:\language\msys64\mingw64\bin\pkg-config.exe'  # 指向任意 pkg-config.exe
$env:LIBCLANG_PATH = 'C:\Program Files\LLVM\bin'                  # bindgen 需要 libclang
$env:PATH = "$ff\bin;C:\Program Files\LLVM\bin;$env:PATH"         # 运行期需 DLL
$env:RUSTFLAGS = '-C link-arg=/STACK:33554432'                    # 见已知坑：bindgen 栈溢出
cargo test -p rgpui-video --features ffmpeg --lib
cargo run -p rgpui-video --features ffmpeg --example ffmpeg_player -- [视频路径]
```

- 不用 `rsmpeg`：0.18 的绑定在 FFmpeg 8.1+ 上 `AVFormatContext` 变为 opaque（字段访问编译失败）；`ffmpeg-next` 9.1 对齐 FFmpeg 9.1 且仍在维护。
- FFmpeg 后端不改变 `video().source(path)` 语义：调用方要显式创建 `FfmpegPlayer` 实体并 `video().player(entity)`；暂不支持倍速与字幕叠加（v1 固定 1x、无字幕）。

### 可选 GStreamer 后端（feature `gstreamer`，默认关闭）

- 依赖 `gstreamer` / `gstreamer-video` / `gstreamer-app` 0.25（`gstreamer-sys` 通过 pkg-config 链接），默认 feature 不启用，默认 CI 门禁不编译它。
- 本机需 GStreamer 1.28.x **MSVC x86_64** 单包安装（含 runtime + devel：`lib/pkgconfig`、`include/`、`lib/*.lib`、`bin/*.dll` 与插件；来源 `gstreamer.freedesktop.org/data/pkg/windows/<版本>/msvc/`）。无管理员权限时可用 Inno Setup 参数解到工具目录：
  `gstreamer-1.0-msvc-x86_64-<版本>.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /NOICONS /CURRENTUSER /DIR=C:\code\tools\gstreamer\dist`（/S 是 NSIS 参数会弹出安装模式窗口）。
- Windows 构建/运行环境变量（示例路径按本机调整）：

```powershell
$gst = 'C:\code\tools\gstreamer\dist'
$env:PKG_CONFIG_PATH = "$gst\lib\pkgconfig"
$env:PKG_CONFIG = 'F:\language\msys64\mingw64\bin\pkg-config.exe'  # 指向任意 pkg-config.exe
$env:PATH = "$gst\bin;C:\Program Files\LLVM\bin;$env:PATH"       # 运行期需 GStreamer DLL 与插件
cargo test -p rgpui-video --features gstreamer --lib
cargo run -p rgpui-video --features gstreamer --example gst_player -- [视频路径]
```

- 实现走 `playbin` + 自定义视频 sink（`videoconvert ! video/x-raw,format=BGRA ! appsink`，`sync=true` 由管线时钟驱动），音频由管线默认 sink 输出，音画同步交给 GStreamer。`seek_simple` 用 `FLUSH | ACCURATE`，**不要加 `KEY_UNIT`**：MP4 关键帧稀疏时 KEY_UNIT 会回退到 0（sample.mp4 实测）。
- 与 FFmpeg 后端一样不改变 `video().source(path)` 语义，需显式 `video().player(GstPlayer 实体)`；v1 固定 1x、无字幕，不支持 GStreamer 端倍速（`set_playback_rate` 忽略）。

### Android 平台（full，已真机验证）

- 平台规范见 `docs/plugin-platform-spec.md`；本仓走查见 `docs/plugin-platform-audit-video.md`；
  真机背书见 `docs/android-device-report.md`。三处矩阵（metadata / crate 文档 / README）必须一致。
- Android 与 Linux 共用 ruzora 解码 + wgpu 同设备上传路径；Android 音频固定走 cpal/AAudio
  （`android-activity` 已初始化 `ndk-context`，minSdk 26 对齐），Linux 音频开启 `linux-audio`
  feature 走 cpal/ALSA、默认走 `audio_stub`。cfg 判定用 `any(target_os = "linux", target_os = "android")`，不要把 Android 归到 generic 降级分支。
- **交叉编译通过不等于能出画面**：主仓两处 `#[cfg(target_os = "linux")]` 曾漏掉 Android
  （`with_render_device` 与 wgpu `draw_surfaces`），真机黑屏才暴露。新增平台时沿
  解码→借设备→上传→渲染采样→输出逐层核对 cfg，并跑真机 smoke。
- 真机验证流程见 `examples/android_video/README.md`：`cargo ndk -t arm64-v8a -P 31 ... build -p android_video --lib --release`
  → Gradle `assembleDebug` → `adb install -r` → 推片源到 `/data/local/tmp/rgpui_video_sample.mp4`
  → 截图 + logcat 看 `surfaces=1` 与 `present 结果=true`。
- JNI 库名在 manifest `lib_name` 与 Java `System.loadLibrary` 两处重复，改一处必须同步另一处，
  否则真机 `UnsatisfiedLinkError` 崩溃。
- Windows 上用 `--offline` 交叉 check Android 可能因 rsproxy 缓存缺包失败；联网跑一次即可补全。
  真机截图等临时产物放 `target/`，不要提交。

## 提交与推送

- 分支：`master`，Conventional Commits 标题，中文正文说明为什么。
- 若同时改了 `rgpui` 主仓接缝与本仓库消费者，先提交并推送主仓，再在本仓库更新 workspace 依赖版本并推送。
- 提交前：相关包 clippy `-D warnings` + fmt + 受影响测试 + `agent-audit 0/0`；真实视频改动额外跑一次 demo，确认窗口存活、画面非空、stderr 干净。
- 仓库是公开的：不提交密钥、家目录路径、机器名、私有会话、原始日志与 `target/` 产物。

## 已知坑速查

- `with_render_element` / `with_render_device` 只能在 paint 调用；render 里调用会 `this method can only be called during paint`。
- `Styled::size_full()` 消费 `self`，要写 `element = element.size_full()` 后再移动。
- `WindowsRenderDevice` 的 `device_context` 不是线程安全的，只在窗口 UI 线程的 paint 期用。
- `ruzora_core::frame::PixelFormat` 与 `ruzora_video::PixelFormat` 是不同类型，先 `from_core_frame()` 展平再匹配。
- `ID3D11Texture2D::GetDesc()` 在 windows 0.62 需要传 `&mut D3D11_TEXTURE2D_DESC`，不是返回值。
- D3D11 纹理等 COM 对象释放后地址会被分配器立即复用；设备切换测试别断言纹理指针变化，要用 `ID3D11DeviceChild::GetDevice()` 验证纹理归属新设备（地址复用会让「指针必须不同」的断言偶发失败）。
- 显式 `expect` 会被 crate lint 拒绝；诊断临时代码提交前必须清掉。
- FFmpeg 后端构建坑：`ffmpeg-sys-next` 的 bindgen 在 Windows 默认构建脚本栈（1 MB）上解析 FFmpeg 头会 `STATUS_STACK_OVERFLOW`，需 `RUSTFLAGS="-C link-arg=/STACK:33554432"`（仅开 `ffmpeg` feature 时）；`pkg-config.exe` 用 `PKG_CONFIG` 绝对路径传，别把 MSYS `mingw64\bin` 塞进 `PATH`（会污染 clang 头文件搜索）；FFmpeg 9.1 用 `ffmpeg-next` 9.1，不要用 `rsmpeg` 0.18。
- GStreamer 后端坑：`seek_simple` 不能用 `KEY_UNIT`（MP4 会跳回 0，见上节）；`playbin` 的视频 sink 需要自定义 `Bin` + `GhostPad` 才能挂 `videoconvert ! capsfilter(BGRA) ! appsink`；暂不要用 `new_preroll` 回调里 `pull_preroll` 以免打断预卷流程（暂停 seek 可等播放后再刷新）；`gst_player` 首次启动会做插件扫描/预卷，首帧约 1 秒延迟属正常。
