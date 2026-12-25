# 消费方集成指南

> 面向：在自己的项目里用 cargo 依赖接入 `rgpui-video` 的第三方开发者。
> 本文所有命令和依赖都在**仓库外的最小消费项目**里实测过（`consumer-probe`），
> 不是从组件源码反推的。规范背景见 `plugin-platform-spec.md` §7。

## 0. 先说清楚当前状态

- `rgpui-video` **未发布**（`publish = false`），1.9 也未发布。现在只能通过
  path 或 git 依赖接入，不要指望 `cargo add rgpui-video`（会报包不存在）。
- 本组件不是独立应用框架，它是**主仓 rgpui 的一个 element 扩展**。`video()`
  返回的是 rgpui 元素，所以消费方必然同时是 rgpui 应用。只依赖本 crate 编译
  会 `unresolved import rgpui`——这不是 bug，是集成契约，见下一节。

## 1. 配套依赖（必读）

消费方要自己声明下面这些，Cargo 不会替你装。metadata 的
`[package.metadata.rgpui.requires]` 是机器可读的同一份清单。

### 桌面（Windows 例）

```toml
[dependencies]
rgpui = { version = "1.9.0", default-features = false }
rgpui-platform = "1.9.0"
rgpui-video = { path = "../rgpui-video/crates/rgpui-video" }

[target.'cfg(target_os = "windows")'.dependencies]
rgpui-windows = "1.9.0"
```

Linux 把平台后端换成 `rgpui-linux`（wgpu 上传路径自动生效）；要音频再开
`rgpui-video` 的 `linux-audio` feature（需系统 `libasound2-dev`）。

**版本一致性铁律**：所有主仓依赖必须统一来源——要么全部走同一 registry 版本
（推荐 1.9.0），要么在本地开发时统一 path 指向同一工作树，**不能混用**。混用会编出
两个 `rgpui` 类型，出现「看起来一样的 element 却过不了类型检查」的诡异错误。

### Android

Android 的 Rust 依赖由主仓 CLI 补齐（`rgpui android init --fix-cargo`）。1.9.0 发布后
主仓依赖统一用 registry 版本（`rgpui-android = "1.9.0"`）。若你手写了 `rgpui` /
`rgpui-platform` 的 path 或 git 依赖，记得统一成同一来源，别混用。

## 2. 写代码

### 最小可用（自带帧生产者）

```rust
use rgpui::{Context, IntoElement, ParentElement, Render, Styled, Window, div};
use rgpui_platform::application;
use rgpui_video::video;

struct Root;
impl Render for Root {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(video().controls(true))
    }
}

fn main() {
    application().run(|cx| {
        cx.open_window(Default::default(), |_window, cx| cx.new(|_| Root)).ok();
        cx.activate(true);
    });
}
```

注意 `cx.new` 需要 `rgpui::AppContext` trait 在作用域内（可 `use rgpui::AppContext as _;`），
这是主仓的通用要求，不是本组件特有。

### 打开真实视频

```rust
use rgpui_video::{platform_support, video};

// Windows / Linux / Android 可用；macOS 降级为空画面。
let support = platform_support();
let element = if support.has_native_source() {
    video().source(path).controls(true)
} else {
    video().producer(|| Box::new(MyProducer::new())).controls(true)
};
```

`platform_support()` 由 `cfg` 编译期决定，返回整体等级 + 分能力（`video` / `audio`）
+ 后端名。用它避免「编译过了但黑屏」。各平台能力见 README 平台矩阵。

### 宽高比

`video()` 默认 `ObjectFit::Contain`——横屏视频在竖屏里等比居中、留黑边，不拉扁。
要铺满可显式 `.object_fit(ObjectFit::Fill)`。所有路径（内建 `source()` 和自带
`player()`/`producer()`）行为一致。

## 3. Android 宿主工程：走 CLI，别复制

**这是最容易踩的坑。** 本仓库 `examples/android_video/android/` 里有一整套
Java/Gradle 文件，但那是**本仓真机验证用**的，不是给你复制的模板。主仓明确
（`docs/mobile/android-guide.md` §14）这些 `launcher.rgpui.Rgpui*` 胶水 Java 由
框架维护，复制品会随框架升级而落后——走查实测复制品缺少 CLI 模板已有的冷启动页
和块首退格修复。

正路：

```powershell
rgpui android init              # 生成 android/ 全套宿主工程
rgpui android init --fix-cargo  # 补 [lib] cdylib 与 Android 目标依赖
rgpui android sync              # 框架升级后同步胶水 Java
rgpui android build             # 编译 .so + 打包 APK
rgpui android run               # 构建 + 安装 + 启动 + logcat
```

组件侧你只需要保证：在 `android_main` 里正常初始化平台，然后用上面的
`video().source(path)` 写代码——播放器能力全在 Rust crate 里，不需要额外 JNI
或 Java 代码（真机已验证）。

环境准备（JDK 17 / SDK / NDK / cargo-ndk / 真机）见主仓
`docs/mobile/android-guide.md` §1。

## 4. 你在 Android 能期待什么

| 能力 | 状态 |
|---|---|
| 视频解码 + 出画面 | ✅ ruzora 纯 Rust 解码 + wgpu 同设备上传，真机验证通过 |
| 控制条（播放/暂停/拖动/倍率） | ✅ 与桌面同一套 |
| 宽高比 | ✅ 默认 `Contain` 等比居中 |
| 音频输出 | ⚠️ 存根，无声音；`platform_support().has_audio()` 返回 false |
| 设备 | 需 arm64 真机（API 26+）；`cargo ndk -t arm64-v8a -P 31` |

## 5. 自检

接入完成后逐条确认：

- [ ] 只声明组件 + `requires` 依赖，能编译空应用
- [ ] 照 §2 写出核心调用，无编译错误
- [ ] `platform_support()` 返回值与目标平台矩阵一致
- [ ] Android：CLI 生成的宿主工程能加载 `.so` 并出画面（不是复制本仓 example）
- [ ] 视频宽高比正确（横屏在竖屏里等比，不拉扁）

想核对依赖的组件声明是否可信，用主仓 CLI 的机器校验器（规范 §9）：

```bash
rgpui doctor plugin <组件 crate 路径>
```

它比对 metadata / crate 文档 / README 三处矩阵、检查 full 的证据文件与 CI 编译
门禁。注意它只防声明漂移，不替代真机目视——"编译过且声明自洽"仍不等于"画面正确"。
