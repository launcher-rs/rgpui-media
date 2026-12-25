# Linux 真机测试与开发指南（rgpui-video）

> 用途：现在有一台可用于开发测试的 Linux 机器，本文给出从环境准备到真实视频
> 播放验证的可操作路线。本文只覆盖**本仓 `rgpui-video` 的视频栈**；渲染器 / GPU /
> dmabuf 导入属于主仓，见 `../rgpui/docs/linux-gpu-real-machine-verification.md`，
> 生产者接口设计与字段约束见同目录 `linux-video-plan.md`。三份文档不要互相替代：
> 本文负责「在这台机器上按顺序做什么、怎么算通过」。

## 0. 现状与目标边界

- `RuzoraPlayer` 已有 Linux 实现（v1，CPU 上传）：`ruzora_linux.rs` + `wgpu_uploader.rs`
  + `audio_stub.rs`（默认无 `linux-audio`）；Windows 仍保留原 D3D11 路径。
  Linux 真实播放已在真机跑通（见第 7 节），但 dma-buf 零拷贝与 `linux-audio` 实机
  验证仍未完成。
- 因此在这台 Linux 机器上的目标是分两步：
  1. **先验证平台无关部分与上游接缝真的能用**（第 2、3 节，改动小、风险低）；
  2. **再实现一个 Linux 生产者**接进 `video().player(entity)`，让真实视频能播
     （第 4、5 节，属于新功能开发，按 `linux-video-plan.md` 的接口清单做）。
- 不要在没跑通第 3 节之前就写第 4 节的代码——本机 Windows 交叉编译因缺
  `x86_64-linux-gnu-gcc` 无法验证 Linux target，所有 Linux 代码只能在这台真机上编译。

## 1. 环境准备

### 1.1 两仓布局

`ruzora` 仍是 path 依赖，必须与本仓在同一父目录落成兄弟目录；`rgpui` 系列走
registry 1.9.0，不再需要本地工作树：

```
<work>/
├── rgpui-video/   # 本仓，分支 main
└── ruzora/        # 分支 main
```

```bash
mkdir -p ~/work && cd ~/work
git clone https://github.com/launcher-rs/rgpui-video.git
git clone https://github.com/launcher-rs/ruzora.git
```

注意：`rgpui` 系列已用 registry 1.9.0（`SurfaceFramePool` /
`release_surface_after_present` / Linux dma-buf 接缝已随 1.9.0 发布）。若要用本地
`rgpui` 工作树调试，需把 workspace 依赖临时改回 path 并全部统一来源，改完重新
`cargo check`，避免版本错配产生似是而非的编译错误。

### 1.2 系统与图形环境

```bash
uname -a
cat /etc/os-release
echo "XDG_SESSION_TYPE=$XDG_SESSION_TYPE WAYLAND_DISPLAY=$WAYLAND_DISPLAY DISPLAY=$DISPLAY"
ls -l /dev/dri/                      # 是否有 renderD128 等节点
vulkaninfo --summary 2>/dev/null | head -n 40
eglinfo -B 2>/dev/null | head -n 40
ffmpeg -version | head -n 2          # 只用于抽帧对照，不是运行时依赖
```

判定：

- 有 `/dev/dri/renderD*` 才能做 GPU 身份 / dmabuf 相关验证；没有则第 3 节记录为降级。
- 有 Wayland 或 X11 会话才能开真窗口；纯 SSH headless 只能做编译 / 单测。
- 视频解码若走 VA-API：`vainfo` 应列出对应 profile（H.264 / AV1）。
- 若只有软件渲染（llvmpipe / lavapipe），仍可做 CPU 路径验证，但不能声称 GPU 实测。

### 1.3 Rust 工具链

用 stable，确保 `x86_64-unknown-linux-gnu` target 已装（本机原生即该 target）：

```bash
rustup toolchain install stable
rustup target list --installed
```

## 2. 第一阶段：编译与平台无关测试（必做，改动最小）

在本仓根目录：

```bash
cargo check -p rgpui-video --lib --locked
cargo test -p rgpui-video --lib --locked
cargo check -p rgpui-video --lib --features wsola-stretch --locked
cargo test -p rgpui-video --lib --features wsola-stretch --locked
```

期望（与 Windows 基线一致，Linux 不应少测）：

- 默认测试应通过（Windows 基线 84 passed + 1 ignored，其中 1 ignored 是手动基准）。
- `wsola-stretch` 测试应通过（Windows 基线 82 passed + 1 ignored）。
- `fit_size` 的 4 个单测、时钟/音画同步单测属于平台无关代码，Linux 上必须同样通过。

如果失败：先确认 ruzora 分支正确、Cargo.lock 未被单独改动，再按报错定位；不要把
Windows-only 代码的失败误判为 Linux 支持问题（那些模块在 Linux 根本不编译）。

记录：Rust 版本、OS/内核、四条命令的结果与通过数。

## 3. 第二阶段：验证上游 Linux 接缝（真机，只读）

这一阶段不改本仓代码，只确认主仓提供的 Linux API 在这台机器上真的可用。按主仓
`docs/linux-gpu-real-machine-verification.md` 的第 1、2、3、5 节执行，重点记录：

| 项 | 命令 / 做法 | 通过标准 |
| --- | --- | --- |
| GPU 枚举 | 最小 probe 调 `app.available_gpus()` | 有真实 GPU 时非空；软件渲染标记 `is_software_emulated=true` |
| render node 身份 | `stat -c '%t %T' /dev/dri/renderD128` 对照 `GpuDeviceId::LinuxRenderNode` | major/minor 一致；无节点则明确记录降级 |
| 选卡策略 | `GpuSelection::{Default,PreferHardware,PreferSoftware,Uuid}` 启动窗口示例 | 选卡与策略一致；无效 id 安全回退不 panic |
| dmabuf 降级 | 喂一个 `SurfaceSource::DmaBuf` 给窗口 | 不 panic；日志出现一次可观测降级；`skipped_dmabuf_surface_batches()` 增长 |
| GPU 测试跳过 | `cargo test -p rgpui-wgpu --features test-support --offline --lib -- --nocapture` | 有渲染器则真执行；无则打印 `[gpu-test] SKIP ...`，不静默 |

**关键判定**：若第 4 节想走 dma-buf 零拷贝，必须确认主仓的真实 Vulkan HAL dmabuf
导入已接通；当前主仓状态是「可观测降级跳过」。若未接通，本仓生产者应先走 CPU
上传（`SurfaceSource::new_local_texture` 或等价路径），不要等 GPU 导入。

记录：每项的命令、输出摘要、是否 SKIP、截图。

## 4. 第三阶段：实现 Linux 生产者（新功能开发）

按 `linux-video-plan.md` 的接口清单实现，关键约束复述如下（避免踩坑）：

1. **只替换「解码 + 帧投递」这一半**：实现 `SurfaceProducer`，在 paint 期由
   `video().player(entity)` 接进现有 `Player` / 控制条 / 时钟，不改门面。
2. **帧格式声明必须完整**：多平面格式（NV12 的 Y/UV、P010）每平面各给 stride/offset；
   显式 `with_format_kind()` + `with_color_space()`，否则渲染器按 BT.709/limited 兜底。
3. **fd 与 release 生命周期**：`SurfaceSource::with_release(FnOnce)` 的闭包消费后由
   渲染器/帧池调用；fd 不能被提前关闭，也不能泄漏。
4. **优先 CPU 上传起步**：先让 `video().source(path)` 在 Linux 上播起来，再考虑
   dma-buf 零拷贝。每完成一步都在真机上验证，不要一次性写完全部再测。

实现过程中每次改动都要跑：

```bash
cargo fmt --all
cargo clippy -p rgpui-video --all-targets --offline -- -D warnings
cargo test -p rgpui-video --lib --offline
cargo check -p rgpui-video --examples --offline
```

## 5. 第四阶段：真机播放验证

### 5.1 对照基准

先用 ffmpeg 抽帧作为「正确答案」：

```bash
ffmpeg -y -ss 5 -i <视频> -frames:v 1 /tmp/source_frame.png
```

### 5.2 无头探针

本仓有 `examples/probe_media.rs`，但它当前链接的是 Windows 音频/cpal 依赖，Linux 上
可能不可用；先试：

```bash
cargo run -p rgpui-video --example probe_media -- <视频> 5
```

若因平台依赖编译失败，写一个 Linux 版最小探针：打开视频源 → 取 5 帧 → 导出第一帧，
确认解码本身正确，再看渲染。

### 5.3 窗口播放

```bash
cargo run -p rgpui-video --example <linux示例> -- <视频>
```

验证清单：

- [ ] 窗口能开、画面显示**单一完整画面**（不是平铺 / 花屏 / 纯色）。
- [ ] 与 ffmpeg 抽帧对照：构图一致、色彩语义合理（BT.709 / limited 是否正确）。
- [ ] 控制条播放 / 暂停 / 音量 / 倍率 / 全屏速捷键都生效。
- [ ] 拖动进度条后能继续播放，不卡住（参考本仓 `24059b4` 的 seek 修复思路）。
- [ ] 长时间播放内存稳定（帧池 release 没有泄漏）。
- [ ] stderr 无 panic / 无持续刷屏的警告。

### 5.4 已知坑（Windows 侧踩过，Linux 复现时别重复排查）

- **画面重复平铺**：Windows 上曾因 YUV surface 顶点着色器读未绑定的 t0 尺寸，
  导致 4K 画面按 4×2 平铺（主仓 `dc9867fa` 已修）。Linux 若出现类似症状，
  先检查 tile 坐标归一化是否依赖了未绑定的纹理尺寸，而不是先怀疑 stride。
- **窗口撑出屏幕**：`video()` 的 `.w/.h` 与窗口 bounds 必须取自同一份缩放结果，
  用 `fit_size()` 按 `visible_bounds()` 等比缩放（本仓 `18bba4d`）。
- **拖动卡住**：避免从头逐帧解码 seek；用解复用器 coarse seek 到关键帧再追目标，
  跳过不完整分片（ruzora `24059b4`）。

## 6. 结果回填

实测后更新本仓库：

- `docs/linux-video-plan.md`：把「设计阶段、未实现」改为真实状态，补实测证据。
- `TODO.md` P2「Linux 真实生产者」条目：写清已验证 / 未验证项，不要把「可观测跳过」
  写成「已支持」。
- 若有新问题：先在 TODO 记录现象与复现步骤，再修复；提交前按 `AGENTS.md` 跑门禁。
- 把机器信息（OS / 内核 / GPU / 驱动 / 会话类型）、命令、通过 / 跳过数、截图路径
  写进 `docs/linux-test-machine-guide.md` 的实测记录表（下面）。

## 7. 实测记录（用真机结果填写）

| 日期 | 机器 / GPU | OS / 内核 | 会话 | 阶段 | 命令 | 结果 |
| --- | --- | --- | --- | --- | --- | --- |
| 2026-12-16 | NVIDIA L40S（595.58.03, Vulkan/CUDA 13）+ ASPEED BMC；`/dev/dri/renderD128` (226:128) | Ubuntu 22.04.5 / 6.8.0-58-generic | X11 xrdp `DISPLAY=:12`（`XDG_SESSION_TYPE=x11`），无声卡（Pulse null sink） | 2 编译测试 | `cargo check/test -p rgpui-video --lib`（默认 + `wsola-stretch`）；`cargo clippy -p rgpui-video --all-targets --offline -- -D warnings` | 通过；测试 54 passed/0 failed（两套 feature 一致）；clippy 无告警 |
| 2026-12-16 | 同上 | 同上 | 同上 | 3 上游接缝 | `cargo test -p rgpui-wgpu --features test-support --offline --lib -- --nocapture`；`cargo test -p rgpui-linux --offline --lib`；`/tmp/opencode/gpu-probe`（enumerate + window） | rgpui-wgpu 31 passed/1 ignored（GPU 测试真实执行）；rgpui-linux 54 passed/2 ignored；枚举选中 L40S（LinuxRenderNode 226:128 与 stat 一致）；paint 期 `with_render_device` + wgpu 纹理建/写 OK；`DmaBuf` 呈现触发一次可观测降级告警、无 panic（`skipped_dmabuf_surface_batches` 增长） |
| 2026-12-16 | 同上 | 同上 | 同上 | 4 生产者实现 | 代码：`ruzora_linux.rs`/`wgpu_uploader.rs`/`color.rs`/`audio_stub.rs` + 门控接线；`cargo fmt/clippy/test/examples` | Linux CPU 上传 v1 落地（decode→CPU YUV420p 转 RGBA→同设备 wgpu 纹理→`SurfaceSource::WgpuTexture`）；`linux-audio` 默认关闭为存根（本机无 libasound2-dev/无声卡，未实机验证音频） |
| 2026-12-16 | 同上 | 同上 | 同上 | 5 真机播放 | `cargo run -p rgpui-video --example probe_media -- ../ruzora/assets/sample.mp4 10`；`target/release/examples/ruzora_source ../ruzora/assets/sample.mp4`（root x11grab 截屏裁窗） | probe_media：1280x720 H264 7.54s，解出 10 帧（末帧 pts=0.300s）、音频 48000Hz/2ch 10 块/20480 样本。release 窗口：root 截屏可见真实视频帧（自然色与 ffmpeg 抽帧一致，1s/3s/6s 帧内容不同=在播）；UI 控件可见。debug 构建首帧明显偏慢（root 截屏：15s 仍白、18s 开始可见内容、21s 已有明显视频帧），release 约 1s 内可见；解码/时钟逻辑正常。真机验收以 release 为准。抓帧注意：`xwd` 单窗抓取对该 GPU 合成窗口会得到白底伪影，应用 root/screen capture 验证。 |
