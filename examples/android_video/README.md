# android_video：Android 真机验证宿主

验证 `rgpui-video` 在 Android 上的完整播放链路：

```
ruzora 纯 Rust 解码 → paint 期经 PlatformWindow::with_render_device 借 wgpu 设备
→ WgpuUploader 同设备 RGBA 纹理上传 → scene.surfaces 采样呈现
```

这不是发布组件，是**规范落地样例**：演示第三方组件在 Android 上如何声明能力、
如何做真机背书。

> ⚠️ **消费方请勿复制本目录的 `android/` 宿主工程。** 这里的 Java 胶水是从主仓
> 复制的快照，会随框架升级落后（实测已缺 CLI 模板的冷启动页等新修复）。第三方
> 项目的正路是 `rgpui android init` / `rgpui android sync` 由主仓 CLI 生成和维护
> 宿主工程，详见 [消费方集成指南](../../docs/consumer-integration.md)。

## 前置

- JDK 17、Android SDK（platform 34 / build-tools 34）、NDK
- `ANDROID_HOME` / `ANDROID_NDK_HOME`、`cargo ndk 4.x`、`adb devices` 有真机
- 主仓 `rgpui` 的 `with_render_device` 接缝已随 registry 1.9.0 发布

## 一键验证

```powershell
# 1. 推片源到真机（无需 root）
adb push ../ruzora/assets/sample.mp4 /data/local/tmp/rgpui_video_sample.mp4

# 2. 编译 release .so 到 jniLibs（约 3 分钟，release 避免 debug 的 500MB 符号）
cargo ndk -t arm64-v8a -P 31 -o examples/android_video/android/app/src/main/jniLibs `
  build -p android_video --lib --release

# 3. 打包 + 安装
cd examples/android_video/android
./gradlew assembleDebug --no-daemon
adb install -r app/build/outputs/apk/debug/app-debug.apk

# 4. 启动 + 看日志
adb shell am start -n com.example.rgpuivideo.debug/launcher.rgpui.RgpuiInputActivity
adb logcat -s rgpui_video
```

## 判定

- `android_video: entered Application::run` + 窗口出现 → 平台启动 OK
- `draw：... surfaces=1` → 视频帧进了场景（见主仓 WgpuRenderer 的 draw 日志）
- 画面播放、`video().source()` 的控制条可点 → 全链路 OK
- logcat 有 `platform_support ... audio=Full has_audio=true` → 契约声明音频 full
- 播放期间 `adb shell "dumpsys media.audio_flinger | grep -i -E 'AudioMixer tracks|removeTrack'"` 能看到本应用 PID 的 48kHz 轨道（约 7.5 秒后自然结束）→ AAudio 输出在工作

## 平台声明

`crates/rgpui-video/Cargo.toml` 的 `[package.metadata.rgpui.platforms]` 里 Android
当前标 `full`：解码与上传路径已接通、交叉编译与真机宿主工程齐备，并已在
Samsung Note8（API 28）真机验证出画面、持续播放、控制条可用；音频走 cpal/AAudio
（`capabilities.audio = full`），真机 `audio_flinger` 轨道记录见
`docs/android-device-report.md`。
