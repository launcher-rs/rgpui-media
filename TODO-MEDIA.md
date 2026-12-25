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
> （打开 `cpal-backend` 后 32 项单测 + 1 项文档测试），设计见
> [`docs/audio-design.md`](docs/audio-design.md)。

- [x] `AudioBackend` trait + `SilentBackend`：输出边界抽象与无设备降级（`PlaybackParams` / `AudioError`）
- [x] `MixBus` / `Mixer`：命名总线（bgm/sfx/voice）音量/静音路由，感知音量平方曲线
- [x] `SfxPool`：音效并发池（按资源限流、全局上限、最早淘汰）
- [x] `BgmPlayer`：BGM 状态机（淡入淡出/循环/定位，步进 dt 驱动）
- [x] `Spatial2D`：2D 声像（equal-power 曲线，pan → 左右声道增益）
- [x] `CpalRuzoraBackend`：`AudioBackend` 真实实现（`cpal-backend` feature；cpal + ruzora-audio 多语音混音、增益/声像、无设备降级）
- [x] 资源加载：`AudioLibrary`（`ruzora-resources` feature）——`AudioSourceId` → 解码 PCM（`register_pcm` / `preload_file`）/ 流式句柄（`register_file` / `register_bytes`）注册与卸载
- [x] 示例：`examples/game_audio.rs` 游戏 BGM + SFX 叠加 demo（无声卡 / `--silent` 走 SilentBackend 无头调度）

### P2 — 音视频同步时钟（`crates/rgpui-media-sync`）

> 把现有 `RuzoraPlayer` 里的同步逻辑抽出来，复用给多视频/游戏音频场景。

- [ ] `SyncClock`：主时钟选择（音频主 / 墙钟备 / 外部主）
- [ ] `SyncCorrector`：死区检测、限幅校正、不回拨音频
- [ ] `av_sync_delta_secs()`：只读快照，用于真机量化

### P3 — 平台扩展

- [ ] macOS：Metal 解码路径（当前 compile-only，降级空画面）
- [ ] Android：音频输出接通（当前解码已验证，输出存根）
- [ ] Linux：`linux-audio` feature 真机验证（ALSA）
- [ ] iOS：AVFoundation 后端（未来）

### P4 — 格式与后端扩展

- [ ] FFmpeg 后端（可选 feature，不进默认）
- [ ] 字幕轨切换（多字幕轨）
- [ ] 多音轨切换（多语言）
- [ ] 播放列表 / 循环模式
- [ ] 媒体元数据（封面 / 章节 / 时长）

## 明确不做

- **不做解码算法**：全在 ruzora 仓库（本仓库只做 UI 集成与输出调度）
- **不引入 cpal 到主仓**：主仓 `rgpui` 保持纯 UI/渲染/游戏运行时
- **不做编辑器**：本仓库是播放层，不是剪辑工具
- **不 vendor 外部解码库**：所有解码走 ruzora（纯 Rust，咱们自己的仓库）
