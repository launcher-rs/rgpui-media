# rgpui-media

rgpui 的**媒体播放层**：视频元素、音频输出、字幕轨与音视频同步。独立 git 仓库，
通过 registry 依赖已发布的 `rgpui` 1.9.0+ 核心，不修改主仓。

> 起点代码复制自 `rgpui-video`（原仓库保留不动），在其基础上扩展为完整媒体层。
> 设计目标见 [`DESIGN.md`](DESIGN.md)，媒体层规划见 [`TODO-MEDIA.md`](TODO-MEDIA.md)，
> 视频元素本身待办见 [`TODO.md`](TODO.md)。

## 定位

```
应用 → rgpui-media（本仓库）→ rgpui（registry 1.9.0+）
                          ↘ ruzora-audio / ruzora-video（独立仓库，纯 Rust 解码）
                          ↘ cpal（实时音频输出）
```

本仓库**只做媒体播放的 UI 集成与输出调度**，不做解码算法（解码全在 ruzora）。
主仓 `rgpui` 保持纯 UI/渲染/游戏运行时，不引入音视频依赖。

## 结构

| crate | 职责 | 状态 |
|---|---|---|
| `rgpui-video-platform` | 平台接缝：re-export `SurfaceProducer` / `SurfaceSource` | 已落地 |
| `rgpui-video` | `Player` trait、`video()` 元素、默认 HTML5 控制条、`RuzoraPlayer` | 已落地 |
| `rgpui-audio` | 游戏音频运行时：BGM/SFX/混音总线/2D 声像 | 规划中 |
| `rgpui-media-sync` | 音视频同步时钟：主时钟选择、死区校正、限幅 | 规划中 |

## 平台支持

声明源是 `crates/rgpui-video/Cargo.toml` 的 `[package.metadata.rgpui.platforms]`，
规范见 `docs/plugin-platform-spec.md`，运行时查询 `rgpui_video::platform_support()`。

| 平台 | 视频 | 音频 | 备注 |
|---|---|---|---|
| Windows | `full`（ruzora + D3D11） | `full`（cpal/WASAPI） | CI windows job，WARP 真跑 |
| Linux | `full`（ruzora + wgpu CPU 上传） | `stub`（需 `linux-audio` feature） | CI check job |
| macOS | `compile-only`（降级空画面） | 无 | CI check job |
| Android | `full`（ruzora + wgpu CPU 上传） | `stub`（解码已验证、输出未接） | NDK 编译 + 真机 smoke |

## 快速开始

```rust
use rgpui_video::video;

video()
    .source("movie.mp4")
    .controls(true)
    .w(px(1280.0))
    .h(px(720.0))
```

更多用法、控制条、快捷键、音画同步说明见 [`TODO.md`](TODO.md) 与
[消费方集成指南](docs/consumer-integration.md)。

## 门禁

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --workspace
```
