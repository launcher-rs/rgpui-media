# rgpui-media 设计目标

> 起点代码：本仓库初始内容复制自 `rgpui-video`（视频元素 + ruzora 解码接入），
> 在其基础上扩展为「媒体播放层」完整框架。原仓库 `rgpui-video` 不动。

## 定位

**媒体播放层**：在 rgpui 的 UI/渲染/事件之上，提供视频、音频、字幕与音视频同步能力。

与主仓 `rgpui` 的边界：
- `rgpui`（主仓）：UI 框架、2D 渲染、游戏运行时（`rgpui-render` / `rgpui-play` / `rgpui-character`）——**不碰音视频解码与输出**
- `rgpui-media`（本仓库）：视频元素、音频输出、字幕轨、音视频同步——**只碰媒体播放**
- `ruzora`（独立仓库）：纯 Rust 解码框架——**不碰 UI**

依赖方向（单向，无环）：
```
应用 → rgpui-media → rgpui（registry 已发布版本）
                 ↘ ruzora-audio / ruzora-video / ruzora-playback
                 ↘ cpal（实时输出）
```

## 核心设计原则

### 1. 解码与 UI 分离

解码（ruzora）、输出（cpal/声卡）、UI 集成（video() 元素）三层正交。
本仓库只做 UI 集成 + 输出调度，不做解码算法（解码全在 ruzora）。

### 2. 后端可替换

`Player` trait 是唯一的解码后端入口：
- 当前后端：ruzora（纯 Rust）
- 未来可接入：FFmpeg / VideoToolbox / Android MediaCodec / iOS AVFoundation
- 换后端不需要改 `video()` 元素或控制条

### 3. 平台降级链

每个平台按能力分级（`full` / `compile-only` / `stub`），不承诺不支持的功能：
- 无设备/无解码能力时降级为空画面或静音，不 panic
- 调用方先查 `platform_support()`，再决定走 `source()` 还是 `player()` 自带帧来源

### 4. 实时输出与 UI 线程隔离

- UI 线程只写控制原子量（播放/暂停、音量、seek），不碰声卡
- 音频线程：解码 + 环形缓冲 + cpal 回调
- 视频线程：解码 + 帧池 + GPU 上传
- 音视频同步以音频为主时钟（无音轨时回落墙钟）

## 仓库结构（目标态）

```
rgpui-media/
├── crates/
│   ├── rgpui-video/            video() 元素 + 控制条 + Player trait + RuzoraPlayer（重导出 SurfaceProducer/SurfaceSource）
│   ├── rgpui-audio/            游戏音频运行时：混音总线/SFX 池/BGM 状态机/2D 声像 + 可选 cpal 真实后端/资源库
│   └── ruplayer/               桌面参考播放器二进制：音视频 / 播放列表 / 元数据 / 字幕与多轨
├── examples/
│   ├── android_video/            Android 宿主示例
│   ├── player/                   彩条生产者
│   ├── ruzora_player/            真实视频播放
│   ├── multi_video/              一窗多视频
│   ├── playlist_player/          播放列表 / 元数据 / 多轨演示
│   └── probe_media/               无头媒体探针
├── docs/
│   ├── audio-design.md           游戏音频运行时设计（rgpui-audio）
│   ├── plugin-platform-spec.md   平台插件规范
│   ├── consumer-integration.md   消费方集成指南
│   └── ...
└── DESIGN.md / TODO.md / README.md
```

平台接缝不单独建 crate：`SurfaceProducer` / `SurfaceSource` 直接来自主仓 `rgpui`，由 `rgpui-video`
根模块重导出；3D 视口 / 截图等生产者可直接使用 `rgpui` 的这两个类型，无需额外依赖。
音视频同步时钟不单独建 crate：复用 `ruzora-playback` 已有的 `SyncClock` / `SyncCorrector` /
`SyncMaster`，由 `rgpui-video` 根模块重导出并接入 `RuzoraPlayer` 的音频主时钟校正。

## 与主仓版本节奏

- 主仓 `rgpui` 当前版本线：**1.9.1**（音视频功能暂不推进）
- 本仓库通过 registry 依赖 `rgpui = ">=1.9.0, <2"`
- 本仓库自己的版本从 `0.1.0` 起步，独立演进
