# TODO - rgpui-media 媒体层规划

> 本文件是 `rgpui-media` 仓库的**顶层规划**；视频元素本身的待办看 [`TODO.md`](TODO.md)。
> 设计目标见 [`DESIGN.md`](DESIGN.md)。

## 已落地（从 rgpui-video 继承）

- [x] `video()` 元素 + Player trait + 默认 HTML5 控制条
- [x] ruzora 解码接入（Windows D3D11 / Linux wgpu CPU 上传）
- [x] Windows WASAPI 音频输出（cpal + ruzora-audio 流式解码 + 环形缓冲）
- [x] 音画同步（音频主时钟 + 40ms 死区 + 250ms 限幅）
- [x] 音频设备枚举与运行时切换（稳定 ID 持久化）
- [x] 内嵌字幕叠加（SRT，时间偏移可调）
- [x] 倍速播放（默认整帧复制/丢弃，可选 WSOLA 不变调）
- [x] 键盘快捷键（Space/方向键/M/C/A/F）
- [x] 多视频窗口（独立播放器实体 + 统一控制）
- [x] HLS 支持（m3u8，TS/fMP4，AES-128）

## 媒体层新增能力（规划，按优先级）

### P0 — 仓库骨架与文档

- [x] 新建 GitHub 仓库 `launcher-rs/rgpui-media` 并推送起点代码（crate 名保持 `rgpui-video`，不改名）
- [x] 顶层 `DESIGN.md` / `TODO-MEDIA.md` / `README.md`
- [x] 媒体层文档：`docs/audio-design.md`（游戏音频运行时设计）

### P1 — 游戏音频运行时（`crates/rgpui-audio`）

> 复用现有 `audio.rs` 的 cpal 输出栈，但面向游戏场景（多 BGM/SFX/混音总线）。
> 当前状态：**纯逻辑调度核心 + 资源库 + 真实 cpal 输出后端均已落地**；默认 feature 仍保持零外部依赖
> （打开 `cpal-backend` 后 35 项单测 + 1 项文档测试），设计见
> [`docs/audio-design.md`](docs/audio-design.md)。

- [x] `AudioBackend` trait + `SilentBackend`：输出边界抽象与无设备降级（`PlaybackParams` / `AudioError`）
- [x] `MixBus` / `Mixer`：命名总线（bgm/sfx/voice）音量/静音路由，感知音量平方曲线
- [x] `SfxPool`：音效并发池（按资源限流、全局上限、最早淘汰）
- [x] `BgmPlayer`：BGM 状态机（淡入淡出/循环/定位，步进 dt 驱动）
- [x] `Spatial2D`：2D 声像（equal-power 曲线，pan → 左右声道增益）
- [x] `CpalRuzoraBackend`：`AudioBackend` 真实实现（`cpal-backend` feature；cpal + ruzora-audio 多语音混音、增益/声像、无设备降级）
- [x] 资源加载：`AudioLibrary`（`ruzora-resources` feature）——`AudioSourceId` → 解码 PCM（`register_pcm` / `preload_file`）/ 流式句柄（`register_file` / `register_bytes`）注册与卸载
- [x] 示例：`examples/game_audio.rs` 游戏 BGM + SFX 叠加 demo（无声卡 / `--silent` 走 SilentBackend 无头调度）

### P2 — 音视频同步时钟（复用 `ruzora-playback`，不单独建 crate）

> `ruzora-playback` 已提供 `SyncClock` / `SyncCorrector` / `SyncMaster`；本仓不新建 crate，
> `RuzoraPlayer` 的音频主时钟校正统一委托 `SyncCorrector`，同步类型从 `rgpui_video` 根模块重导出，
> 供多视频与消费方复用同一口径。

- [x] `SyncClock`：主时钟选择（音频主 / 墙钟备 / 外部主），由 `ruzora_playback` 提供并从 `rgpui_video` 重导出
- [x] `SyncCorrector`：死区检测（40ms）、限幅校正（250ms）、不回拨音频；`Clock::sync_to_audio` 已委托它
- [x] `av_sync_delta_secs()`：只读快照（`RuzoraPlayer::av_sync_delta_secs` / `rgpui_video::av_sync_delta_secs`），用于真机量化

### P3 — 平台扩展

- [ ] macOS：Metal 解码路径（当前 compile-only，降级空画面）
- [x] Android：音频输出接通——cpal/AAudio 接入（API 26+），真机验证轨道创建/48kHz 写入/自然结束与 `platform_support().has_audio() == true`，详见 `docs/android-device-report.md`
- [ ] Linux：`linux-audio` feature 真机验证（ALSA）
- [ ] iOS：AVFoundation 后端（未来）

### P4 — 格式与后端扩展

- [x] FFmpeg 后端（可选 feature `ffmpeg`，默认关闭，不进默认依赖）——用 `ffmpeg-next` 9.1 链接 FFmpeg 9.1 shared 库实现 `FfmpegPlayer`（Windows 真机：后台解码 BGRA + D3D11 同设备上传 + cpal 音频主时钟 / seek / 暂停 / 音量 / 静音；其它平台编译占位）；`video().source(path)` 仍固定走 ruzora，调用方显式 `video().player(entity)`；示例 `ffmpeg_player`，测试 5 项同步解码/队列/音频时钟。v1 固定 1x、无字幕。构建需 BtbN `ffmpeg-n9.1` lgpl-shared + pkg-config/libclang 与 `RUSTFLAGS="-C link-arg=/STACK:33554432"`（见 `AGENTS.md`）。选 `ffmpeg-next` 而非 `rsmpeg`：后者 0.18 对 FFmpeg 8.1+ 的 `AVFormatContext` 绑定不兼容
- [x] GStreamer 后端（可选 feature `gstreamer`，默认关闭）——用 `gstreamer` / `gstreamer-video` / `gstreamer-app` 0.25 链接 GStreamer 1.28 MSVC x64（runtime + devel）：`GstPlayer` 以 `playbin` 负责解复用/解码/音频输出/音画同步，视频经 `videoconvert ! BGRA appsink` 单槽最新帧 + D3D11 同设备上传；支持播放/暂停、seek（`FLUSH | ACCURATE`，避开 MP4 KEY_UNIT 回跳 0）、音量感知平方映射/静音；其它平台编译占位；示例 `gst_player`，测试 3 项（转换/初始化幂等/打开与缺失文件拒绝）。v1 固定 1x、无字幕
- [x] 字幕轨切换（多字幕轨）——`RuzoraPlayer` 暴露 `subtitle_tracks` / `current_subtitle_track` / `set_subtitle_track` / `subtitles_enabled`，快捷键与字幕上屏沿用现有实现
- [x] 多音轨切换（多语言）——`RuzoraPlayer::audio_tracks()` 保留语言/编码/声道描述，新增 `current_audio_track_index` / `set_audio_track_index`，跳过无容器 ID 的轨道
- [x] 播放列表 / 循环模式——复用 `ruzora_playback::Playlist`（含 `RepeatMode` / 随机 / 位置恢复），`rgpui-video` 根模块重导出；示例 `playlist_player`
- [x] 媒体元数据（封面 / 章节 / 时长）——复用 `ruzora_container::probe_metadata`，提供 `probe_metadata` / `probe_metadata_bytes` / `playlist_item` / `playlist_from_paths` 并重导出 `MediaMetadata` / `Chapter` / `CoverArt`
- [ ] FFmpeg / GStreamer 后端补齐 v1 缺口：倍速、字幕、多音轨，以及非 Windows 平台实现
- [ ] HLS 网络源的字幕/音轨枚举与音轨切换（当前仅本地文件支持）

### P5 — 参考播放器 `ruplayer`

- [x] 新增 `crates/ruplayer` 二进制：视频（`RuzoraPlayer` + `video()`）与音频-only（`AudioFilePlayer` 实现 `Player` 复用 `video_controls`）统一播放
- [x] **`rgpui_video::AudioFilePlayer`**（可复用音频-only 试听播放器）：`open(path)` / `open_with_settings(path, volume, muted)`，实现 `Player`（play/pause/seek/position/duration/volume/mute/rate/scrub），支持 `set_looping` 循环试听与 `is_finished` / `last_error`；底层复用 `AudioEngine`（`ruzora-audio` 解码 + cpal 输出，覆盖 `.wav` / `.opus` / `.flac` / `.mp3` 等）；无音频输出平台走 `audio_stub` 降级。`ruplayer` 已改为复用它
- [x] 播放列表（打开/添加/点击切歌/片尾自动切歌）、循环（关/列表/单曲）、随机；媒体信息面板（标签、封面缩略图、章节点击跳转）；字幕/多音轨按钮与状态
- [x] 文件对话框（打开/添加）、拖放文件、窗口按主显示器适配；全局快捷键（空格、←/→、↑/↓、M、F、N/P、L、I、C/Shift+C、A、R、S、Ctrl+O）
- [x] `CpalRuzoraBackend` 补充单语音控制 API：`set_voice_paused` / `seek_voice` / `voice_position` / `voice_is_finished`；音频-only 感知音量沿用平方映射
- [ ] 音频倍速（当前音频-only 固定 1x；复用 `rgpui-video` 的 WSOLA 思路或下沉到 ruzora，不在混音回调里变调）
- [ ] 播放列表持久化（最近播放 / 拖拽排序 / 删除条目）与系统媒体键 / 托盘 / 字幕样式设置
- [ ] 视频轨道菜单与字幕菜单改成弹出式面板（当前为信息栏按钮 + 快捷键）

## 明确不做

- **不做解码算法**：默认解码全在 ruzora 仓库（本仓库只做 UI 集成与输出调度）；FFmpeg / GStreamer 仅作为可选 feature 的补充后端，不进默认依赖
- **不引入 cpal 到主仓**：主仓 `rgpui` 保持纯 UI/渲染/游戏运行时
- **不做编辑器**：本仓库是播放层，不是剪辑工具
- **默认不 vendor 外部解码库**：默认解码走 ruzora（纯 Rust，咱们自己的仓库）；FFmpeg 后端链接本机 FFmpeg 共享库，不提交二进制
