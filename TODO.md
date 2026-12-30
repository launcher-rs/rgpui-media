# TODO - rgpui-video

本文件只列**本仓库**待办；跨仓接缝与主仓任务看 `../rgpui/docs/TODO.md`。开发约束与踩坑见
`AGENTS.md`，已完成的历史变更见 [`CHANGELOG.md`](CHANGELOG.md)，媒体层规划见
[`TODO-MEDIA.md`](TODO-MEDIA.md)。

## 平台与解码

- [ ] Linux dma-buf 零拷贝 / VA-API、NVDEC 硬解（设计见 `docs/linux-video-plan.md`）
- [ ] Linux `linux-audio` feature（cpal/ALSA）真机验证（需有声卡 + `libasound2-dev`）
- [ ] Linux 长时 seek / 稳定性 / 内存专项回归
- [ ] debug 构建首帧偏慢（release 正常）的原因排查
- [ ] macOS VideoToolbox 解码路径（当前 compile-only，`source()` 降级空画面）
- [ ] HLS（`source_uri`）网络源的字幕/音轨枚举与音轨切换（当前注释为「暂不做」）
- [ ] FFmpeg / GStreamer 后端补齐倍速、字幕、多音轨，并评估非 Windows 真机路径

## 音频

- [ ] WSOLA 倍速的听感 / CPU 对比与默认策略评估
- [ ] macOS 音频输出（当前 `audio_stub` 存根）
- [ ] `rgpui-audio`：音效循环与 pitch 变更（`AudioVoice` 已有 `set_pitch` / `set_loop`）
- [ ] `rgpui-audio`：运行时切换输出设备与设备枚举（当前只打开宿主默认设备）
- [ ] `rgpui-video` 的视频音频输出收敛到 `rgpui-audio` 的 `AudioBackend`（`docs/audio-design.md` 待补项）
- [ ] 音画同步偏差的真机量化 / 听感验证（`av_sync_delta_secs()` 已提供只读观测）

## 测试与 CI

- [ ] 可选 feature 门禁：`wsola-stretch`、`ffmpeg`、`gstreamer` 目前不在 CI 覆盖范围
- [ ] Linux CI 补齐 `cargo clippy --workspace --all-targets` 与 `cargo test --workspace`
      （需装 `libxkbcommon-dev` / `libxcb1-dev` 等系统库，当前只 `cargo check --lib`）
- [ ] `tests/audio_decode_real.rs` 依赖外部 AAC 素材，当前 ignored
- [ ] 真实视频 demo 回归（`ruzora_player` / `ruzora_source`）：画面非空、stderr 干净

## 更多规划

- 媒体层能力与 `ruplayer` 的后续规划见 [`TODO-MEDIA.md`](TODO-MEDIA.md)。
