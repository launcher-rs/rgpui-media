# TODO - rgpui-video

本文件只列**本仓库**待办；跨仓接缝与主仓任务看 `../rgpui/docs/TODO.md`。开发约束与踩坑见
`AGENTS.md`，已完成的历史变更见 [`CHANGELOG.md`](CHANGELOG.md)，媒体层规划见
[`TODO-MEDIA.md`](TODO-MEDIA.md)。

## 平台与解码

- [ ] Linux dma-buf 零拷贝 / VA-API、NVDEC 硬解（设计见 `docs/linux-video-plan.md`）
- [ ] Linux `linux-audio` feature（cpal/ALSA）真机验证（需有声卡 + `libasound2-dev`）
- [ ] Linux 长时 seek / 稳定性 / 内存专项回归
- [ ] macOS VideoToolbox 解码路径（当前 compile-only，`source()` 降级空画面）
- [ ] HLS（`source_uri`）网络源的字幕/音轨枚举与音轨切换（当前注释为「暂不做」）
- [ ] FFmpeg / GStreamer 后端补齐倍速、字幕、多音轨，并评估非 Windows 真机路径

## 音频

- [ ] WSOLA 倍速的主观听感评估（CPU 对比与默认策略已记录在 `docs/audio-design.md`）
- [ ] macOS 音频输出（当前 `audio_stub` 存根）
- [ ] `rgpui-video` 的视频音频输出收敛到 `rgpui-audio` 的 `AudioBackend`（`docs/audio-design.md` 待补项）
- [ ] 音画同步偏差的真机量化 / 听感验证（`av_sync_delta_secs()` 已提供只读观测）

## 录制（`rgpui-recorder`）

- [ ] 录屏封装目前 `Mp4Muxer` 在内存累积全部样本，长录屏需改流式写盘
- [ ] 编码背压 / 丢帧策略（抓帧快于 H.264 编码时）
- [ ] 音频编码：Opus / FLAC 尚不支持（已支持 WAV / AAC / M4A / MP3，复用 `ruzora-transcode`）
- [ ] 系统回环多设备热插拔回归（耳机 / 扬声器切换、默认输出变更）
- [ ] Linux 系统回环（PulseAudio / PipeWire monitor）与 `linux-audio` 真机验证

## 测试与 CI

- [ ] 可选 feature 门禁：`ffmpeg`、`gstreamer` 目前不在 CI 覆盖范围（`wsola-stretch` 已覆盖）
- [ ] 真实视频 demo 回归（`ruzora_player` / `ruzora_source`）：画面非空、stderr 干净

## 更多规划

- 媒体层能力与 `ruplayer` 的后续规划见 [`TODO-MEDIA.md`](TODO-MEDIA.md)。
