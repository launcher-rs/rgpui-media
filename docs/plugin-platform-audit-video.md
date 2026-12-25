# 用 rgpui-video 走查平台规范（draft 0.1）

> 目的：验证 `plugin-platform-spec.md` 是否可执行、是否贴合实际，而不是给
> rgpui-video 发「合规证书」。走查过程反过来修正了规范（见文末）。

## 1. 逐条对照

| 规范条款 | 走查前状态 | 结论 | 处理 |
|---|---|---|---|
| §1 平台 ID 与 cfg 对齐 | 代码用 `target_os`，README 用平台名 | 符合 | — |
| §2 支持等级 | 只有 README 的「当前边界」散文描述，无等级 | 不符合 | 补四级声明 |
| §2 full 要有 evidence | Linux 真机记录存在，但没被声明引用 | 部分 | 补 `evidence` 字段 |
| §3 metadata 声明 | 完全没有 | 不符合 | 补 `[package.metadata.rgpui]` |
| §3 三处矩阵一致 | 只有 README 一处 | 不符合 | metadata / crate 文档 / README 三处同步 |
| §4 能力查询 API | 没有 | 不符合 | 新增 `platform_support()` |
| §5 依赖治理 | 主仓依赖已 `default-features = false`；平台依赖在 target section | 符合 | — |
| §6 Android 原生交付 | 未接，明确说明「其它平台自行提供帧来源」 | 规范可覆盖 | 声明 `none`，写清后续路径 |
| §7 自检清单 | 见下 | 存在硬伤 | 已修 |

## 2. 关键发现：声明 compile-only 却实际编译失败

**现象**：`RuzoraPlayer` 只在 `#[cfg(target_os = "windows")]` 与
`#[cfg(target_os = "linux")]` 下定义，但 `SourceState` 与 `source_player()` 在
`rgpui_video.rs` 里无条件引用它，`Frames::Source` 分支也无条件调用。
按 cfg 展开，macOS / Android 上编译必然报「cannot find type `RuzoraPlayer`」。

CI 的 `check` job 声称 macOS 跑 `cargo check -p rgpui-video --lib`，如果这句
真的执行到本 crate，job 应为红色。这次走查没有把 CI 失败当作「可能没人管」
放过，而是把「声明与实现不一致」当作规范要抓的核心问题。

**验证方式与局限**：本地对 `aarch64-apple-darwin` 做交叉 check 时，先被离线
依赖缓存挡住，联网后又被 `cc-rs` 缺 macOS C 编译器挡住，没能跑到本 crate 的
类型检查。但 `RuzoraPlayer` 的定义与引用点已用静态检索逐一对过，cfg 展开是
确定的，不依赖实际编译。Android 目标同理。

**修正**：给 `SourceState` / `source_player()` / `Frames::Source` 分支加
`#[cfg(any(target_os = "windows", target_os = "linux"))]`；其它平台走一个
降级分支，`source()` 返回空画面而非编译失败。同时补 `platform_support()`，
调用方可在构造前预判，不会把降级误当成 bug。

这正好印证规范 §4 的第三种情况必须禁止：「API 存在、能编译、调用时崩溃」。
走查前是第四种更糟的情况——「声明支持、连编译都过不了」。

## 3. 单一 full 掩盖能力缺口

Linux 的 `linux-audio` feature 默认关闭，音频走 `audio_stub`；但 README 只说
「Linux 可用」，调用方无法从声明里看出音频是 stub。规范因此引入
`capabilities` 分能力字段：

```toml
linux = { level = "full", capabilities = { video = "full", audio = "stub" }, ... }
```

`platform_support()` 的 `audio` 字段随 `cfg!(feature = "linux-audio")` 变化，
并有单测断言这一联动，避免声明与行为再次漂移。

## 4. full 的背书形式

GitHub 没有通用真机 runner，主仓的 Android 真机验证也是本地做的
（Samsung Note8 API 28，见主仓 `docs/mobile/android-guide.md`）。规范初稿
要求「full 必须有 CI job」，对 Linux 播放器的真机记录无处安放。走查后修订为
「CI 编译门禁 + `evidence` 链接验证记录」，`evidence` 可以是仓库内文档，
但必须存在且可点开。Linux 的 `evidence` 指向 `docs/linux-test-machine-guide.md`。

## 5. Android 原生交付怎么落地

播放器当前 Android 声明 `none`，不假装支持。规范 §6 给出的后续路径复用主仓
设施，而不是另造插件框架：

1. ruzora 是纯 Rust 解码，帧来源可以先用 `player()` / `producer()` 自带，
   不碰 Java；
2. 真要接 Android 原生解码（MediaCodec）时，优先看 `rgpui-android` 的
   `Platform` / `App` API 是否已覆盖，不自带 JNI；
3. 必须自带桥接时，走主仓同款胶水注入模式，crate 版本与胶水/AAR 版本同 tag，
   JNI 签名作稳定 ABI，native 侧提供版本握手；
4. 构建用 `cargo ndk -t arm64-v8a -P 31`，`-P 31` 是链接基线不是 `minSdk`；
5. `full` 之前必须有真机 smoke 记录，不能只靠 `cargo check`。

## 6. 本次改动

- `crates/rgpui-video/Cargo.toml`：新增 `[package.metadata.rgpui]` 与四平台声明。
- `crates/rgpui-video/src/platform_support.rs`（新增）：`SupportLevel`、
  `PlatformSupport`、`platform_support()` 及联动单测。
- `crates/rgpui-video/src/rgpui_video.rs`：平台矩阵文档、导出能力查询 API、
  `source()` 路径按 cfg 门控并降级。
- `README.md`：新增平台支持矩阵，与 metadata / crate 文档一致。
- 本规范文档与走查报告新增。

## 7. 规范自身被修订的点

- `full` 的背书从「CI job」放宽为「CI 编译门禁 + evidence」，承认本地真机验证。
- 新增 `capabilities` 分能力字段，避免一个 `full` 掩盖局部 stub。
- 明确原生代码交付**复用主仓 Android 设施**，不引入 Flutter 式插件运行时
  （主仓 §15 已定「插件系统后置」）。
- 明确 `none` 平台二选一的处理方式，禁止「能编译但调用即崩」。

## 8. Android 真机验证：编译通过 ≠ 能出画面

第一轮把 Android 的 wgpu 路径接通后，`cargo check --target aarch64-linux-android`
通过、`surfaces=1` 也进了场景，但真机截图是**全黑**。这暴露了规范最容易漏掉的一类
问题：**入口 crate 编译通过，不代表底层渲染链路每一层都接通**。真机逐层排查发现
主仓两处 `#[cfg(target_os = "linux")]` 门控漏了 Android：

1. `AndroidPlatformWindow::with_render_device` 未实现 → paint 期借不到 wgpu 设备，
   视频帧根本上传不了（主仓 commit `8d4782f7`）。
2. `WgpuRenderer::draw_surfaces` 的 `WgpuTexture` 分支被 Linux cfg 门控 →
   Android 上直接跳过 surface，`surfaces=1` 进了场景却黑屏（主仓 commit `a724d33e`）。

两处修完后真机画面正常、视频持续播放、控制条可用、无崩溃。完整证据见
`docs/android-device-report.md`。

**规范据此新增一条**（§2 与 §6）：声明一个平台的 `full`，必须核对**从解码到呈现的
每一层**（设备借出、纹理上传、渲染采样、输出），不能只看入口 crate 编不编得过；
真机 smoke 是唯一能抓出这类跨层 cfg 漏门的手段。

同时真机还抓到一个交付契约问题：Java 宿主 `System.loadLibrary("hello_mobile")` 与
manifest 的 `lib_name` 是两处独立的库名，改一处漏一处直接 `UnsatisfiedLinkError` 崩溃。
规范 §6 的 JNI 契约因此明确：**native 库名必须在 Java 与 manifest 两处一致**。

**第三个真机缺陷（组件自身，非 cfg）：`source()` 丢失 `object_fit`。** 能出画面后，
截图里 16:9 横屏视频被拉伸铺满竖屏、蝴蝶变形。`video().source()` 走
`FrameSource::External` → `BorrowedDeviceFrame`，paint 时直接把帧铺满元素边界，
唯独这条路径没应用 `object_fit`（`FrameSource::Surface` 分支是交给主仓 `surface()`
元素处理的）。文档承诺的默认 `Contain` 在 `source()` 上从未生效。修复后复用主仓
`SurfaceSource::physical_size()` + `ObjectFit::get_bounds()`，两条路径共用几何；
加两条纯几何回归单测。复验截图：等比居中、上下留黑边、控制条正常、持续播放。

**规范据此再新增一条**：能力声明里「能出画面」与「画面正确」是两件事——黑屏会让
编译/logcat 报错，但拉伸变形不会，只能靠真机目视核对。`full` 的 smoke 清单必须含
「目视核对宽高比」一项。

## 9. 修后实测（最终）

- Windows：`cargo test --offline --workspace` 90 passed / 1 ignored；
  `cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo fmt --check` 通过。
- Android 交叉编译：`cargo check -p rgpui-video --lib --target aarch64-linux-android`
  通过（零 warning）；`cargo ndk -t arm64-v8a -P 31 build -p android_video --lib --release`
  通过，产出 `libandroid_video.so`（26 MB）。
- Android 真机：APK 29 MB 安装成功；`surfaces=1` + `present=true`；截图可见视频画面；
  两帧 SHA256 不同（持续播放）；进程存活、无崩溃。

## 10. 消费方接入走查（仓库外最小项目实测）

前三轮都在组件侧。这一轮换到**局外人视角**：在仓库外建 `consumer-probe`，从零
用 path 依赖接入，真实踩坑。四个发现：

1. **配套依赖缺失（已写入规范 §7.1）**：只声明 `rgpui-video` 编译直接
   `unresolved import rgpui`。`video()` 返回主仓 element，消费方必须同时依赖
   `rgpui` + `rgpui-platform` + 平台后端——实测 Windows 桌面共 4 个依赖。README
   原先只字未提。组件 metadata 新增 `requires` 字段声明这份清单。

2. **组件自带宿主工程是反模式（已写入规范 §7.2）**：走查最初在组件 example 里
   复制了主仓 23 个 Java 胶水文件。对比发现 CLI 模板的胶水**更新**（有冷启动页
   `RgpuiSplash`、块首退格哨兵），复制品已落后。主仓 §14.2 明确胶水由框架维护、
   `rgpui android sync` 升级。实测 `rgpui android init` 能在消费项目生成全套宿主
   工程并自带体检。结论：组件 example 的 `android/` 只作本仓验证用，README 已
   标注「勿复制」，正路是 CLI。

3. **未发布期版本契约（已写入规范 §7.3）**：`--fix-cargo` 把 `rgpui-android` 补成
   git 分支 `feat/1.9.0`，但消费方手写的 `rgpui`/`rgpui-platform` 是 path 依赖，
   两种来源混用会编出两个 `rgpui` 类型。指南明确「全 path 或全 git，不能混」。
   （后续 1.9.0 已发布，本仓与规范 §7.3 已改为统一走 registry 1.9.0；「来源不能混用」的铁律仍成立。）

4. **规范自身漂移（已修正）**：规范 §3 示例里 Android 还写着 `none`，§4 的
   `PlatformSupport` 结构（`capabilities: &[..]`）与实现（`video`/`audio` 具名字段）
   不符。走查时同步修正——规范文档也必须参与一致性检查，不能只查组件三处矩阵。

产出：`docs/consumer-integration.md`（实测过的集成指南）、metadata `requires`、
README 与 example 的「勿复制」标注、规范 §7 整章。仓库外消费项目已编译通过
（`cargo check` 4 依赖齐全），Android 宿主由 CLI 生成验证通过。

## 11. 机器校验器（已实现）

规范 §9 的 `schema = 1` 校验器已实现，落在主仓 CLI：`rgpui doctor plugin <组件路径>`。
校验 schema/等级合法、三处矩阵一致、full 有 evidence 且文件存在、full 平台源码有 cfg、
full/compile-only 的 CI 有 target/runner 证据。用本组件走查：24 项全绿；临时副本注入
四类漂移（矩阵不一致/evidence 缺失/CI target 改坏/full cfg 缺失）全部检出。
验证中修掉一个假阴性：CI 检查曾用裸平台名 `android` 匹配 job 名与注释，改为只认 target
triple/runner 标签。详见规范 §9。

## 12. 音频解码层自动验证（应对「无可靠自动验证」的搁置理由）

曾以「听感/音画同步无可靠自动验证」为由搁置 Android 音频。走查发现这个理由混淆了
三层：**解码层**（音轨可解、PCM 合理）完全可以机器客观断言，与声卡/人耳无关；只有
输出层与同步层才依赖听感。拆开后：

- 新增 `src/audio_verify.rs`：`AudioDecodeReport` 汇总采样率/声道/样本数/时长/RMS/峰值/
  有限值，`violations()` 做断言。CI 用代码生成 WAV 单测验证解码管线（含「静音必须判
  unhealthy」反例）；真实 AAC 用 `examples/audio_decode_verify` 工具（退出码 0/1/2）与
  `tests/audio_decode_real.rs`（`#[ignore]`）验证。
- 三处独立跑出同一组数字：CI 单测、本地 AAC 工具、真机启动自检 logcat——
  `48000Hz/2ch, 722944 样本, 7.531s, RMS=0.0074, finite=true, healthy=true`；
  ffprobe 独立核对片源 48kHz/2ch/7.53s 吻合。
- android_video 入口加启动自检，把报告写进 logcat，`grep 音频解码验证` 即可自动断言。

**边界与契约**：解码自检只证明音轨可解，不证明有声音输出。走查时 `capabilities.audio`
为 `stub`、`has_audio() == false`；2026-12-26 已按本文摸清的路径（cpal 0.18 AAudio 后端 +
android-activity 自动初始化的 ndk-context，minSdk 26 对齐）接通输出层，Android 契约更新为
`audio = full` / `has_audio() == true`，真机 `audio_flinger` 轨道证据见 `docs/android-device-report.md`；
听感/音画同步偏差与低延迟调优仍依赖人耳/后续量化。

## 13. 仍未解决

- macOS：本地缺 C 交叉编译器，`cargo check --lib` 未能实跑；无真机，维持 `compile-only`，
  背书靠 CI 的 `check` job。
- Android 音频输出层已于 2026-12-26 接通（cpal/AAudio），真机 `audio_flinger` 验证轨道创建与
  自然结束；遗留项是外放听感/underrun 调优与音画同步偏差量化（音色/听感仍依赖人耳）。
- `Cargo.lock` 补进 ruzora main 新加的 `claxon` 依赖——本仓 lock 之前落后，不补则
  CI 的 `--locked` 失败。走查附带的必要同步。
