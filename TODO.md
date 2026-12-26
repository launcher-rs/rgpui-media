# TODO - rgpui-video

本文件只列**本仓库**待办；跨仓接缝与主仓任务看 `../rgpui/docs/TODO.md`。开发约束与踩坑见 `AGENTS.md`。

## 当前状态

真实视频播放已在 Windows 闭环并通过截图验证：

- `RuzoraPlayer` 用 ruzora 解码 MP4，Yuv420p 上传 Y(R8)/UV(R8G8) 双平面，渲染器 GPU 转色。
- 两条上传路径（YUV 主路径、非 Yuv420p 的 CPU→BGRA 降级）都在 paint 期经
  `Window::with_render_device` 借用窗口 D3D11 设备建纹理，产出 `local_texture=true` 帧。
- `Player::surface_with_device` + `BorrowedDeviceFrame` 已接通；YUV 帧声明 NV12/BT.709，
  BGRA 帧声明 Bgra8。
- `video().source(path)` 语法糖已接通：播放器实体按调用点惰性创建、打开即播、路径变化
  重开、打开失败缓存为空画面不重试；默认控制条与帧读取共享同一实体。
- 默认控制条：播放/暂停为图标按钮，时间码显示 `当前位置 / 总时长`，有总长时显示
  可拖动进度轨；另有音量按钮（静音/小音量/有声图标）+ 音量滑轨、倍率循环按钮
  （0.5x/0.75x/1x/1.25x/1.5x/1.75x/2x）。
- `Player` trait 扩展了 `volume` / `set_volume` / `is_muted` / `set_muted` /
  `playback_rate` / `set_playback_rate`；`Clock` 按倍率缩放位置推进，改倍率时先固化
  已走位置。倍率同时影响画面节奏，但音频侧由整帧复制/丢弃实现，不改变音高。
- 音频已闭环（Windows）：`RuzoraPlayer::open` 启动 `audio.rs` 的专用音频线程，
  用 ruzora-audio 新增的流式 `AudioSource` 解码音频轨，按设备采样率/声道数做带限多相 sinc
  重采样后经 cpal（WASAPI）输出；播放/暂停、音量/静音、seek、倍率都同步到音频线程。
  无音频轨或无声卡时只记录错误，视频继续静音播放。
- 总时长：ruzora `VideoSource` 在轨道级 duration 缺失时回退容器总时长（修在
  `../ruzora/crates/ruzora-playback/src/source.rs`），sample.mp4 现在报 0:07。
- 播到结尾后再次点击播放会重置解码器到起点，画面继续推进，不会停在最后一帧。
- 解码已搬到专用后台线程（`src/decode.rs`）：`VideoSource` 独占于 `rgpui-video-decode` 线程，
  持续解出 CPU 帧放入有界队列（容量 6，满时丢最旧帧）；UI / paint 线程只按当前时钟取最新
  可显示帧并上传纹理，不再同步解码，高分辨率 / 重编码视频不卡 UI。seek 用 epoch 合并并清队列，
  旧位置迟到帧被过滤；play / pause / 拖动 / 播到结尾都同步到解码线程的播放状态。
- 色彩语义不再写死：容器 `colr` 盒的 matrix/range/transfer 经 ruzora 暴露后映射到
  `YuvColorSpace`，YUV 帧按片源声明；无 `colr` 的片源回退 BT.709 limited，行为与先前一致。
- HLS 播放（2026-12-24）：`video().source_uri(...)` 走 ruzora 的 HLS 解复用
  （本地与 http(s)，TS/fMP4 分片、AES-128；SAMPLE-AES 明确拒绝）。
  网络来源暂不做字幕与多轨枚举。
- 多轨控制（2026-12-23）：字幕用 `SubtitlePlaylist` 管理内嵌/外挂多轨，音轨按容器轨道 ID
  在音频线程重开 `AudioSource`（保留播放位置）；快捷键 `C` 字幕开关、`Shift+C` 切字幕轨、
  `A` 切音轨。`MediaTracks` 提供统一轨道清单。2026-12-26 补齐选轨查询 API：
  `subtitle_tracks` / `current_subtitle_track` / `set_subtitle_track` / `subtitles_enabled`，
  `audio_tracks`（含语言/编码/声道描述）/ `current_audio_track_index` / `set_audio_track_index`。
- 播放列表与元数据（2026-12-26）：新增 `src/media.rs` 统一导出 ruzora 的
  `Playlist` / `RepeatMode` / `MediaMetadata` / `MediaTracks`，提供
  `probe_metadata` / `probe_metadata_bytes` / `probe_tracks` / `playlist_from_paths` 薄封装；
  新增示例 `examples/playlist_player.rs`（元数据面板 + 列表循环切视频）。
- Android 音频输出（2026-12-26）：`RuzoraPlayer`（Android 与 Linux 共用 `ruzora_linux.rs`）改走 cpal/AAudio，
  `platform_support().audio == Full`；真机 `dumpsys media.audio_flinger` 观察到本应用 48kHz 轨道持续写入并在
  约 7.5 秒后自然结束。`android-activity` 已初始化 `ndk-context`，设备枚举可走 JNI AudioManager。
- 音频设备跟随与重播修复（2026-12-23）：未显式选设备时每秒核对系统默认输出，
  插/拔耳机等默认设备变化会自动重建 cpal 流（保留解码位置）；seek 当轮不再重新置
  `audio_ended`，避免重播后音频主时钟被判为已结束。两者各有单测覆盖。
- 字幕已上屏（2026-12-23）：`RuzoraPlayer::open` 顺带加载内嵌字幕轨（默认轨选择规则在 ruzora），
  视频元素每帧只读查询当前字幕并叠加在控制条上方；`set_subtitle_offset_ms` / `set_subtitles_enabled`
  可调偏移与开关。`Player::subtitle_text` 默认无字幕，其它后端可自行实现。
- 帧 release 闭环：上传器用主仓 `SurfaceFramePool` 租约选槽位，池满沿用 last-good 不覆写在途纹理；
  归还闭包随帧经 `Player::take_release()` 交给 `Window::release_surface_after_present`，隔一帧执行。
- 参考播放器 `ruplayer`（2026-12-26）：新增 `crates/ruplayer` 二进制，视频走 `RuzoraPlayer`，
  音频-only 由 `AudioPlayer`（`CpalRuzoraBackend` 单语音 + `Player` 实现）复用同一 `video_controls`；
  左侧播放列表（循环/随机/切歌/片尾自动推进）、中间视频或封面、右侧元数据/章节/轨道、
  文件对话框、拖放与全局快捷键。`CpalRuzoraBackend` 补 `set_voice_paused` / `seek_voice` /
  `voice_position` / `voice_is_finished`，音频模式感知音量继续走平方映射；测试：ruplayer 4/4、
  rgpui-audio 36/36（含语音控制 1）。
- FFmpeg 可选后端（2026-12-26，feature `ffmpeg` 默认关）：`FfmpegPlayer` 实现 `Player`（Windows 真机），
  用 `ffmpeg-next` 9.1 链接 FFmpeg 9.1 shared 库；后台视频线程解 BGRA 帧进有界队列（seek 用 epoch 丢弃旧帧），
  cpal 音频线程 + 环形缓冲，音频主时钟复用 `rebase_to_master`；`open` 同步探测尺寸/时长/是否有音轨。
  测试 5 项（元数据探测 / 首帧转 BGRA / 首段 PCM / 队列选帧 / 音频时钟），开 feature 后 `rgpui-video` 111 项通过；
  示例 `ffmpeg_player` 加载 `sample.mp4` 窗口存活 6 秒。v1 固定 1x、无字幕；`video().source(path)` 仍固定走 ruzora。
- GStreamer 可选后端（2026-12-26，feature `gstreamer` 默认关）：`GstPlayer` 实现 `Player`（Windows 真机），
  用 `gstreamer` / `gstreamer-video` / `gstreamer-app` 0.25 链接本机 GStreamer 1.28 MSVC x64（单包 runtime+devel）。
  `playbin` 负责解复用/解码/音频输出/音画同步，视频分支 `videoconvert ! video/x-raw(BGRA) ! appsink` 单槽最新帧，
  paint 期复用 `Uploader` 上传；bus 线程收集错误/EOS；音量继续走 `volume_gain` 平方映射。
  seek 用 `FLUSH | ACCURATE`（`KEY_UNIT` 在 MP4 关键帧稀疏时会跳回 0）；测试 3 项，开 feature 后 `rgpui-video`
  109 项通过；示例 `gst_player` 加载 `sample.mp4` 窗口存活 7 秒、stderr 为空；v1 固定 1x、无字幕。
- 门禁基线：默认播放器 106/106 测试（含解码线程 8、色彩映射 1、格式路由 1、设备切换重建 2、
  播放生命周期 1、帧池满退让 1、快捷键映射/边界/动作 8、感知音量曲线 2、不变调倍速 4、
  快捷键事件派发 1、宽采样格式 1、设备下标映射 1、稳定 ID 记录/非法 ID 拒绝/旧下标兼容 3、
  活动后端倍率/重置 1、音频主时钟 8、视频跟随校正 8、窗口等比缩放 4、多声道下混 1、
  字幕文本跟随位置 1、默认设备跟随 1、音轨切换请求 1、媒体元数据/轨道/播放列表 6）；
  `wsola-stretch` feature 相应少 2 项（基本后端专属 3 项换成 WSOLA 1 项）；
  `ruzora_source` / `ruzora_player` demo 运行稳定、stderr 为空；两套 feature 的
  fmt/clippy/agent-audit 均 0/0。
- CI 已配置（`.github/workflows/ci.yml`）：Windows job 跑 fmt/clippy/test/build examples；
  macOS/Linux 只 `cargo check --lib` 兜底。本仓与 ruzora 两仓 checkout 成兄弟目录以解析 ruzora
  的 path 依赖；rgpui 系列走 registry 1.9.0，不再需要 checkout 主仓工作树。

## 待办

### P1：播放体验与生命周期

- **帧 release 闭环**（已完成）：主仓 `SurfaceFramePool`（3 槽 ring、一帧提前量、generation
  防误放、250ms 超时兜底）+ `PresentReleaseQueue`（隔一帧归还）已落地并接线到 `Window::present`。
  本仓上传器（`Uploader`/`YuvUploader`）改为持帧池 `Rc<RefCell<_>>`：paint 期 `acquire` 租约选槽位，
  池满（在途满）时返回 `None` 沿用 last-good、不覆写在途纹理；产帧时生成归还闭包随帧走。
  `Player::take_release()` 把闭包交给 `BorrowedDeviceFrame::paint`，由 `release_surface_after_present`
  隔一帧归还。换设备时重建帧池使旧租约失效。此路径不依赖 GPU 提交完成回调。
- **色彩元数据不再写死 BT.709**（已完成）：ruzora 容器解析 MP4 `colr` 盒（`nclx/nclc`）填入
  `VideoParams.color_space/color_range/color_transfer`，`VideoSource` 暴露只读访问器；
  本仓 `RuzoraPlayer::open` 读取并映射为主仓 `YuvColorSpace`（BT.601/709/2020 × limited/full ×
  sRGB/PQ/HLG），`yuv_frame()` 按帧声明，缺失/未知回退 BT.709 limited。跨仓改动需先推 ruzora
  再推本仓（path 依赖顺序）；HDR transfer 由渲染器 OETF 处理，不进线性矩阵。

- **键盘快捷键与全屏**（已完成）：`video()` 按调用点保存焦点句柄，点击画面或 Tab 聚焦后
  响应 Space / 左右（5 秒 seek）/ 上下（10% 音量）/ M / F；Ctrl/Alt/Win/功能键组合让给宿主，
  `Video::keyboard_shortcuts(false)` 可整体关闭。按键映射、seek/音量边界与 transport 动作都在
  `shortcuts.rs` / `apply_transport_shortcut` 无头测试；默认控制条补了全屏按钮（复用
  `Window::toggle_fullscreen`，按钮文字随 `is_fullscreen` 变）。

### P1：音频精度与稳定性（2026-12-16 研究后新增）

- **输出设备从下标升级为稳定 `DeviceId`（已完成）**：原 `u64` 下标（0=默认，1..=枚举顺序）
  在设备插拔或系统重排后会指向错误设备。项目锁定的 cpal 0.18.2 在
  `~/.cargo/registry/src/.../cpal-0.18.2/src/lib.rs` 提供 `DeviceId`：
  `DeviceTrait::id()` 取 ID，`Display`/`FromStr` 可持久化（`wasapi:<endpoint>` 形式），
  `HostTrait::device_by_id()` 按 ID 反查，文档明确跨重启/重连稳定。
  实施：`RuzoraPlayer::audio_output_devices()` 返回 `AudioOutputDevice { id, name }`，
  选择键改为 `Mutex<Option<String>>`（`None`=宿主默认）；新增 `set_audio_output_device_id` /
  `set_default_audio_output_device` / `audio_output_device_id`，旧 `u64` API 保留并标
  deprecated，内部换算为 ID；`select_output_device` 解析 `DeviceId` 反查，失败时保留旧流
  并写 `audio_error()`，不静默切默认。示例按稳定 ID 循环并在切换前重新枚举。
  验收：补稳定 ID 记录/空串回落、非法 ID 拒绝、旧下标记录单测；fmt/clippy/test/audit 与
  demo 门禁通过。真机跨插拔因当前机器无第二输出设备未自动验证，留待人工确认。
- **不变调倍速升级为 WSOLA（可选 feature，已完成）**：默认 `TimeStretcher` 整帧复制/丢弃
  在非整数倍和音乐场景有毛刺。已调研候选（均为 MIT，无需 C/C++ 工具链）：`wsola 0.3.0`
  （纯 Rust WSOLA，流式、实时改倍率、交错 `f32`，最小依赖 `thiserror`）；`audio-stretch 0.1.0`
  （纯 Rust 移植 Signalsmith Stretch，更重）；`timestretch 0.17.0`（host-driven
  `StreamSession`，API 更复杂）。`RubberBand`/`SoundTouch` 是 C++ 库，不引。
  实施：新增 `wsola-stretch` feature（默认关），输出侧按 16 个 hop 攒输入后交给
  `wsola::TimeStretch`，再把成块输出抽到环形缓冲；设备切换时按新采样率/声道重建后端，
  seek/reset 复用同一入口；工作区 dev profile 给 wsola `opt-level=3`。验收：默认与 feature
  两套测试均通过，1x/2x/0.5x 输出长度关系正确，倍率/reset/seek/设备重配不丢状态，
  `--offline` 门禁仍通过。CPU 吞吐已量化（见下方基准），WSOLA 在 0.5x 只约 5x 实时，
  默认后端保持基本实现不变；听感主观对比仍未做。
- **音频主时钟 + 视频跟随（已完成）**：原先 `Clock` 按墙钟推进、音频与解码各自跟随同一
  控制量，没有漂移校正；ffplay 默认是音频主时钟，video-core / rtv 也采用音频驱动、
  视频丢帧跟随。实施：`AudioEngine` 暴露「源时间轴播放位置」= 锚点位置 +
  `已输出样本 / 设备采样率 * playback_rate`；锚点在 seek、变速、换设备时先结算旧段再切换
  基准。心跳读该位置交给 `Clock::sync_to_audio`：差值在 40ms 死区内只 rebase，超出时单次
  最多校正 250ms，画面提前则重复上一帧、落后则丢帧追赶，绝不回拨音频。无音轨/无声卡/
  音频出错/音轨播完（缓冲排空后置 `audio_ended`，seek 清除）则回落墙钟，避免短音轨把画面
  反复往回拉。心跳决策抽成纯函数 `rebase_to_master` 单独单测（有音频跟随、无音频回落、
  暂停不 notify）；`RuzoraPlayer::av_sync_delta_secs()` 提供只读音画差快照供真机量化。
  验收：默认 80/80、feature 78/78，覆盖死区、双向限幅、0/总长钳制、暂停/拖动不校正、
  逐步收敛、0.5x/2x 变速与换设备结算、seek 重设基准、流尾停止供时；
  两套 feature 的 fmt/clippy/audit 与 demo 门禁通过。真机音画差听感未量化，留待人工确认。

### 性能基准：倍速后端 CPU 吞吐（2026-12-16）

手动运行（`--release` 才有意义，基准不做性能断言）：

```sh
cargo test -p rgpui-video --lib --release audio::tests::stretch_throughput -- --ignored --nocapture
cargo test -p rgpui-video --lib --release --features wsola-stretch audio::tests::stretch_throughput -- --ignored --nocapture
```

负载是 30 秒 48kHz 立体声合成信号，按 `Feeder` 的真实调用方式逐帧 push 并维持
0.25s 有界缓冲。实测（release，本机）：

| 后端 | 0.5x | 1x | 2x |
| --- | --- | --- | --- |
| 基本（整帧复制/丢弃） | 548x 实时 | 589x 实时 | 620x 实时 |
| WSOLA | 5.0x 实时 | 10x 实时 | 19x 实时 |

结论：基本后端开销可忽略；WSOLA 在 1x 约占单核 10%、0.5x 约 20%，
且有约 0.2 秒前瞻延迟，因此**不改变默认值**，仍作为可选 feature 提供，
适合明确需要变速听感的场景。输出帧数与理论值差异在块边界量级（0.5x 少 720 帧、
2x 多 720 帧），不构成音画不同步。

### 4K WebM 实测与拖动 seek 修复（2026-12-16）

用户提供 `E:\video\4k.webm`（WebM/Matroska、AV1 3840x2160@29.97、Opus 48kHz、约 11.5 分钟）实测发现两处问题，均已处理：

- **窗口按原始 4K 尺寸开，小屏显示不全**：新增纯函数 `fit_size()`（等比缩放、只缩不放、
  非法尺寸原样返回，4 个单测）；`ruzora_player` / `multi_video` 从主显示器
  `visible_bounds()` 扣除标题/控制条/边距后缩放画面，开窗与 render 共用同一份尺寸。
  截图确认 4K 片现在以适配屏幕的中等窗口正常显示画面与控制条。
- **拖动进度条后像卡住**：根因在 ruzora 的 `VideoSource::seek`——旧实现重建 demuxer 后
  **从头逐帧解码**到目标，4K AV1 跳到几分钟处要解上千帧（实测 seek 60s 耗时 38 秒）。
  修复（ruzora `24059b4`，已推 origin/main）：`Demuxer::seek` 粗定位到目标前 4 秒，
  跳过落点附近的不完整 OBU 分片（WebM/AV1 常见，rav1d 报 EINVAL）再追到目标，
  失败才回退旧路径。修复后同一片子 seek 5s/30s/60s/300s/600s 均为
  **0.04–0.24 秒**（个别落点 1.9 秒），首帧 pts 落在目标附近。ruzora 全量测试通过，
  新增多次 seek 回归测试。
- **诊断工具**：新增 `examples/probe_media.rs`，无建窗口直接打印轨道参数与实际解出的
  帧/样本数、测 seek 耗时，用于区分「窗口活着」与「真的在播」。

**格式支持现状**：WebM/Matroska + AV1 视频已可播（`Mp4Demuxer` 底层用 symphonia 探测，
实际接受 WebM；AV1 由 rav1d 解码）。**WebM/Opus 音频已支持**（2026-12-16）：symphonia 0.6.1
本身无 Opus codec crate（`all` 只含 AAC/MP3/FLAC/Vorbis/PCM/ALAC/ADPCM），但其 Matroska
解复用器能把 `A_OPUS` 轨识别为 `CODEC_ID_OPUS` 并交出原始包。在 `ruzora-audio` 新增
`opus.rs`：用 `opus-rs`（**纯 Rust**，`#![forbid(unsafe_code)]`，此前记为「C 库绑定」是错误结论；
真正 bundled libopus 的是 `opus2`）实现 symphonia `AudioDecoder`，`AudioSource::from_bytes`
检测 Opus 时改走它，`next_chunk`/seek/pts 逻辑不变。Opus 输出恒为 48 kHz（容器占位采样率被
覆盖），解析 `OpusHead` 的 pre-skip 丢掉编码延迟。**多声道支持（2026-12-16）：** `opus-rs`
只接受 1/2 声道，>2 声道改由 `opuscule`（纯 Rust、`forbid(unsafe_code)`）的 `MsDecoder`
按 `OpusHead` channel mapping（family/streams/coupled/mapping）解出，5.1 等 surround 轨不再报
不支持；`opus.rs` 内核按声道数二选一，pre-skip 与平面缓冲填充共用。测试素材
`../ruzora/assets/opus_test.webm`（48 kHz 立体声 3 秒）与 `../ruzora/assets/opus_51.webm`
（48 kHz 5.1 2 秒，均 ffmpeg libopus 生成）；ruzora-audio 新增「解出非零 PCM / seek 落点 /
5.1 各声道非零」单测，`probe_media` 对两文件应报出音频块与样本数。两者皆不引 C/FFmpeg，
符合纯 Rust 约束；播放器 `Feeder` 用 ruzora-audio 的 `DownmixMatrix` 按源/输出布局下混
（中置与环绕进入左右，不再按「前 N 声道」截断；Opus 多声道按 Vorbis 顺序解释）。

### P2：平台扩展与工程化

- **Linux 真实生产者（v1 CPU 上传已落地，dma-buf 未接）**：`docs/linux-video-plan.md`
  记录接口与路线；`docs/linux-test-machine-guide.md` §7 已回填 2026-12-16 真机结果。
  已实现 Linux `RuzoraPlayer`（ruzora 软件解码 + CPU YUV420p→RGBA + 同设备
  `WgpuTexture` 上传），`video().source()`/`video().player()` 在 Linux 可用。真机
  （Ubuntu 22.04.5 / 6.8.0-58 / L40S 595.58.03 / X11 xrdp :12）验证：probe_media 解码
  正常；release `ruzora_source` root 截屏可见真实视频帧（与 ffmpeg 抽帧色分布一致、帧
  随时间变化）。未完成/未声称：dma-buf 零拷贝（主仓 `feat/linux-dmabuf-import`
  已接单平面 RGBA8/BGRA8 Vulkan 导入与 renderer 接线，但真实 dmabuf 成功导入/上屏
  与 rgpui-video 生产者侧仍未闭环）；`linux-audio` 实机（本机无声卡/libasound2-dev，
  默认存根）；debug 首帧偏慢（release 正常）；长时 seek/稳定性/内存专项回归。
- **CI 配置**（已完成）：`.github/workflows/ci.yml`。Windows job 跑两包 `cargo fmt -p … --check`、
  `cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、
  `cargo build --examples --locked`；macOS / Linux 只 `cargo check -p rgpui-video --lib --locked`。
  关键约束：ruzora 仍是 path 依赖，须用 `actions/checkout` 的 `path:` 把 rgpui-video / ruzora
  落成兄弟目录；rgpui 系列走 registry 1.9.0（`SurfaceFramePool` / `release_surface_after_present`
  已随 1.9.0 发布），CI 不再 checkout 主仓工作树。
  修过一处跨平台编译错误：`AudioOutputDevice` 的重导出漏了 `target_os = "windows"`，
  非 Windows 会引用未声明的 `audio` 模块（E0433），现已补 cfg；本机缺
  `x86_64-linux-gnu-gcc`，交叉 `cargo check` 停在 `psm` 构建脚本，留给 CI 验证。
- **示例补齐**（已完成）：`examples/multi_video.rs` 一窗放两个独立 `RuzoraPlayer` 实体的
  `video()`，顶部外部按钮统一 play/pause/seek 到 3 秒，验证控制条与各自实体状态同步、
  实体间互不串扰。可传两路视频路径，默认都用 sample.mp4。`cargo check` / clippy `-D warnings`
  通过，实跑 18 秒窗口存活、stderr 为空；已加入 Cargo.toml `[[example]]` 与 CI 的 build examples。
- **测试补齐**（已完成）：
  - `Uploader` / `YuvUploader` 设备切换重建测试：借两台 WARP 设备，断言 `device_ptr` 变化，并用 `GetDevice()` 验证每个槽位的纹理归属新设备。不比较 COM 地址——纹理释放后地址会被分配器复用，早期「指针必须不同」的断言因此偶发失败。
  - 帧格式路由：`RuzoraPlayer::uses_gpu_yuv_path()` 纯函数 + 覆盖全部 7 种 `PixelFormat` 的单测（只有 Yuv420p 走 GPU 双平面转色，其余含 Nv12 走 CPU→BGRA 降级）。
  - 播放边界：`present` 已有暂停保留上一帧测试；`decode.rs` 补「播放→流尾→seek 重播」生命周期测试（撤销 eof、清旧帧、旧 epoch 迟到帧丢弃、新 epoch 帧继续显示）。
- **依赖与发布**（rgpui 已切换，ruzora 待发布）：`rgpui` / `rgpui-platform` / `rgpui-windows` /
  `rgpui-wgpu` / `rgpui-android` 已切到 registry 1.9.0，Cargo.lock 中这些条目带 `source` 行
  （确认经 registry）；帧 release 接缝随 1.9.0 一起发布，编译验证通过。`ruzora-*` 仍是 path
  依赖（0.1.0 未发布），Cargo.lock 中无 `source` 行。待 ruzora 发布后再切版本。本仓 `publish = false`。

- **FFmpeg 后端（已完成，feature `ffmpeg` 默认关）**：解除暂缓后实现 `FfmpegPlayer`（实现 `Player`，
  由调用方 `video().player(entity)` 接入，`video().source(path)` 仍固定走 ruzora）。绑定选
  `ffmpeg-next` 9.1（对齐 FFmpeg 9.1 且仍在维护；`rsmpeg` 0.18 在 FFmpeg 8.1+ 上
  `AVFormatContext` 变为 opaque 导致编译失败）。本机配 BtbN `ffmpeg-n9.1-latest-win64-lgpl-shared`
  + pkg-config + libclang 验证；Windows 构建脚本默认栈会 stack overflow，需
  `RUSTFLAGS="-C link-arg=/STACK:33554432"`（仅开 feature 时）。v1 支持视频 BGRA 帧、cpal 音频、
  播放/暂停、seek、音量/静音、音频主时钟；倍速与字幕留待后续。

### P3 / 明确暂缓

- **macOS VideoToolbox / shader 色彩**：用户明确没有 Mac 机器，本阶段不做真机实现，只保证
  `cargo check` 与主仓 macOS CI 不因本仓库改动报错。
- **音频增强**：当前仅 Windows/WASAPI，未做独立音画同步校正。已完成：感知音量曲线
  （`volume_gain` 平方映射，0/1 精确静音/原音量）；不变调倍速（`TimeStretcher` 按倍率
  复制/丢弃完整帧，插值只做采样率转换，尾帧与 seek 有单测；非整数倍/音乐场景仍可能有
  轻微毛刺，后续可换 WSOLA / 相位声码器提升质量）；输出采样格式对齐（参考用户的 ruvox
  录音项目的 cpal 全格式思路，只读未改：I24/U24/U32/I64/U64 均走同一 `fill_output`
  泛型路径）；输出设备枚举与运行时切换（按 cpal 稳定 `DeviceId` 选择，`None`=宿主默认；
  音频线程保留 `AudioSource` 并重建 cpal 流，失败保留旧流并记录错误；`ruzora_player` 示例
  有切换按钮，旧 `u64` 下标 API 保留为 deprecated 兼容层）。
  音频主时钟 + 视频跟随见上方 P1（已完成）；后续可做：macOS / Linux 输出、
  可选 WSOLA 的听感/CPU 对比与默认策略调整。
- **上游/主仓反向依赖**：本仓库依赖 `rgpui` 主仓；主仓不应反向依赖 `rgpui-video`。
