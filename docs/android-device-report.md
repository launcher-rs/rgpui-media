# Android 真机验证记录

> `rgpui-video` 在 Android 上的 `full` 等级背书。这是规范 §6「真机 smoke」的落地证据。

## 设备与环境

| 项 | 值 |
|---|---|
| 设备 | Samsung Galaxy Note8（SM-N9500） |
| Android | 9 / API 28 |
| ABI | arm64-v8a |
| NDK | 28.2.13676358 |
| cargo-ndk | 4.1.2 |
| 片源 | `ruzora/assets/sample.mp4`（2.4 MB，H.264，7 秒） |

## 验证时间

- 视频 / 解码链路：2026-12-20（本记录随代码提交，日期即验证日）
- 音频输出层（cpal/AAudio）真机复验：2026-12-26

## 验证链路

```
ruzora 纯 Rust 解码（H.264）
  → paint 期 PlatformWindow::with_render_device 借 wgpu 设备
  → WgpuUploader 同设备 RGBA 纹理上传
  → scene.surfaces 采样（draw_surfaces）
  → WgpuRenderer present

音频：ruzora-audio 流式解码 → Feeder 重采样/下混 → cpal/AAudio 输出（API 26+）
```

## 结果

| 检查项 | 结果 |
|---|---|
| `cargo ndk ... build -p android_video --lib --release` | 通过，产出 `libandroid_video.so`（26 MB） |
| Gradle `assembleDebug` + `adb install -r` | 通过，APK 29 MB |
| 启动无崩溃 | ✅ 进程存活（`pidof` 返回 PID） |
| 视频帧进场景 | ✅ logcat：`draw：quads=43 ... surfaces=1`，`present 结果=true` |
| 画面实际呈现 | ✅ 真机截图可见蝴蝶视频画面（非黑屏） |
| 宽高比 | ✅ 横屏视频在竖屏中按 `Contain` 等比显示、上下留黑边，不再拉扁 |
| 持续播放 | ✅ 间隔 2 秒两帧截图 SHA256 不同 |
| 控制条 | ✅ 播放/暂停、进度、倍率、全屏按钮可见可用 |
| 音频解码层 | ✅ 真机启动自检解出 AAC：48kHz/2ch、722944 样本、7.531s、RMS=0.0074、finite=true，与 ffprobe/本地工具一致 |
| 音频输出层 | ✅ cpal/AAudio 已接；`platform_support().has_audio() == true`，真机 `audio_flinger` 观察到 48kHz 轨道写入并自然结束（见下文） |

## 真机暴露并修复的两处主仓 cfg 门控

这次真机验证发现「编译通过 ≠ 能出画面」，两次黑屏都源于主仓的
`#[cfg(target_os = "linux")]` 门控漏了 Android：

1. **`AndroidPlatformWindow::with_render_device` 缺失**：走默认实现返回 `Err`，
   paint 期借不到 wgpu 设备，视频帧根本上传不了。补上从 `WgpuRenderer::borrowed_render_device()`
   借设备的实现（commit `8d4782f7`）。
2. **`WgpuRenderer::draw_surfaces` 的 `WgpuTexture` 分支被 Linux cfg 门控**：
   Android 上走 `not(linux)` 分支直接跳过 surface——`surfaces=1` 进了场景却黑屏。
   扩展到 `any(linux, android)`，`DmaBuf` 分支保持 Linux-only（commit `a724d33e`）。

这两处正是规范要防的「声明支持但底层没接通」：交叉编译能过，只有真机跑一遍
才暴露。规范因此新增一条：**一个平台的渲染/输出链路，每一层都要核对 cfg 门控，
不能只看入口 crate 编不编得过**。

## 真机暴露并修复的组件缺陷：source() 丢失 object_fit

第一次出画面的截图里，16:9 的横屏视频被拉伸铺满整块竖屏，蝴蝶严重变形。
根因不在主仓 cfg，而在组件自身：`video().source(path)` 走 `FrameSource::External`
→ `BorrowedDeviceFrame`，paint 时直接 `paint_surface(bounds, source)` 把帧铺满元素
边界，**完全没应用 `object_fit`**。而 `FrameSource::Surface` 分支是把适配交给主仓
`surface()` 元素的（`surface(source).object_fit(object_fit)`），只有 External 这条
路径漏了——文档承诺的默认 `Contain`（保持宽高比）在 `source()` 上从未生效。

修复：`BorrowedDeviceFrame` 持有 `object_fit`，paint 时用 `source.physical_size()`
取帧物理尺寸，`ObjectFit::get_bounds()` 算出等比矩形再绘制；取不到尺寸则退回原
边界。两条路径现在共用同一套几何。加两条纯几何回归单测（横屏装进竖屏、无尺寸
回退）。复验截图：视频按 16:9 居中、上下留黑边，控制条正常，两帧不同持续播放。

规范启示（已写入 walkthrough）：**能力声明里「能出画面」和「画面正确」是两件事**。
黑屏会立刻被发现，但拉伸/变形不会让编译或 logcat 报错，只能靠真机目视核对宽高比。
`full` 背书的 smoke 清单应包含「目视核对宽高比」一项。

## 音频解码层自动验证（不靠人耳）

之前把音频整体搁置的理由是「听感/音画同步无可靠自动验证」。这个判断漏了一件事：
**「音轨能不能解、解出的 PCM 对不对」是可以用机器客观断言的**，与声卡、人耳无关。
拆成三层看：

| 层 | 客观指标 | 谁验证 |
|---|---|---|
| 解码层 | 采样率/声道/样本数/时长/RMS/是否有限值 | ✅ 已自动验证 |
| 输出层 | `audio_flinger` 轨道存在与写入帧数、`platform_support` | ✅ 2026-12-26 AAudio 真机验证 |
| 同步层 | 音画偏差 `audio_video_skew()` | ⚠️ 待量化（输出层已就绪） |

解码层的客观验证做在 `src/audio_verify.rs`，产出一个 `AudioDecodeReport`：

```text
音频解码验证: 48000Hz/2ch, 722944 样本/361472 帧, 7.531s, RMS=0.0074,
peak=0.1317, chunks=353, finite=true, healthy=true
```

三处独立跑出**同一组数字**，互相印证：

1. **CI 单测**（零外部依赖）：代码生成 48kHz/立体声正弦波 WAV，经 `AudioSource::from_bytes`
   解码，断言采样率/声道/样本数/时长/RMS/有限值；另有一条「静音 WAV 必须被判 unhealthy」
   的反例，证明验证能区分「有数据」和「有声音」。
2. **本地真实 AAC**：`cargo run -p rgpui-video --example audio_decode_verify -- sample.mp4`，
   退出码 0=健康 / 1=解码异常 / 2=打不开。可选集成测试
   `tests/audio_decode_real.rs`（`#[ignore]`，需外部素材）断言 48kHz/2ch/约 7.5s/RMS 非零。
3. **真机启动自检**：`android_video` 入口调 `verify_file(VIDEO_PATH)`，把报告写进 logcat；
   `adb logcat | grep 音频解码验证` 即可自动断言。本次真机输出见上表，无崩溃、进程存活。

`ffprobe` 独立核对片源：AAC 48kHz/立体声/7.53s——与解码报告时长 7.531s 吻合。

**边界**：以上只证明音轨可解且 PCM 合理，不证明有声音输出；输出层验证见下一节。
音色/外放听感仍依赖人耳，音画同步偏差量化仍待补。

## 音频输出层验证（2026-12-26，AAudio）

接入方式：Android 目标直接启用 cpal 0.18（AAudio host，ndk `api-level-26`）。`android-activity`
已初始化 `ndk-context`，cpal 可通过 JNI 读取 AudioManager 设备列表；播放器（Android 与 Linux
共用 `ruzora_linux.rs`）的播放/暂停/seek/音量/倍率/音频主时钟全部复用真实 `audio.rs`，不再走存根。

实测（同机同片源，sample.mp4 7.531s）：

- 启动日志：`android_video: platform_support level=Full video=Full audio=Full has_audio=true`
  （与 `Cargo.toml` metadata、README / crate 文档矩阵一致）。
- 播放期间 `adb shell dumpsys media.audio_flinger` 出现本应用 PID 的 AudioMixer track，
  记录形如：
  `removeTrack_l ... <pid> ... 48000 ... FrmCnt ...`（48kHz），帧计数累计约 31.5 万帧
  （≈6.6s，对应 7.5s 音轨的有效播放段），约 7.5 秒后随片源结束自然移除。
- 结论：AAudio 输出流真实创建、持续从混音线程取数并正常收尾。**边界**：未验证外放听感/
  音量；`audio_flinger` 在 debug 启动阶段观察到少量 underrun 计数，旧机低延迟调优留待后续，
  可用设备的 `underruns=...` 一列跟踪回归。

## 复现

见 `examples/android_video/README.md`。片源用 `adb push` 到
`/data/local/tmp/rgpui_video_sample.mp4`，无需 root。
