# rgpui 第三方组件平台支持规范（draft 0.1）

> 状态：探索草案。rgpui 1.9 尚未发布，本规范**不是** API 承诺，而是一份供第三方
> 组件自愿遵守的约定，目标是在组件作者与调用方之间建立可机器校验的共识。
> 本草案已用 `rgpui-video` 走查一遍，走查记录见 `plugin-platform-audit-video.md`。

## 0. 要解决的问题

调用方用 `cargo add rgpui-xxx` 引入一个第三方组件时，目前只能靠读源码回答四个问题：

1. 我这个平台能用吗？能用到什么程度？
2. 需要开启哪些 feature、装哪些系统库？
3. 需要哪些原生代码（Java/Kotlin、SDK、NDK）配合，能否只靠 cargo 依赖跑起来？
4. 编译过了但黑屏/无声，是组件不支持还是我用错了？

Flutter 用 `pubspec.yaml` 的 `platforms:` 字段回答第 1 问，再靠插件作者维护的
README 回答其余问题。rgpui 没有独立官网，因此改成**三处声明、一处可信源**：

| 载体 | 角色 | 谁读 |
|---|---|---|
| `Cargo.toml` 的 `[package.metadata.rgpui]` | 机器可读的权威声明 | CI 校验脚本、未来的 `rgpui doctor` |
| docs.rs 上的 crate 文档 | 随版本冻结的人读文档 | 调用方（点开 crates.io 就能看） |
| 仓库 README 平台矩阵 | 仓库首页速览 | 浏览者 |

三处必须一致；不一致按未声明处理。没有官网不是障碍——**docs.rs 就是官网**，
它随每个发布版本冻结，比自建站点更容易保持同步。

边界：本规范不引入 Flutter 式插件运行时。主仓已经明确
（`docs/mobile/android-guide.md` §15）「插件系统后置，先用 Platform API + 自定义
扩展」。本规范只约束**如何声明、如何验证、如何交付原生依赖**，不新增框架机制。

## 1. 平台标识

用 `target_os` 值作为平台 ID，与代码里的 `#[cfg(target_os = "...")]` 一一对应：
`windows` / `linux` / `macos` / `android` / `ios` / `web`（`wasm32`）。

细分能力（X11 vs Wayland、D3D11 vs wgpu、arm64 vs x86_64）**不作为平台**，
用 `backend` 字段和 feature 表达。理由：平台 ID 一旦和 cfg 名字脱节，就会出现
「文档说支持、代码里根本没有这个分支」的烂账。

## 2. 支持等级

| 等级 | 含义 | 编译 | 运行 | 背书要求 |
|---|---|---|---|---|
| `full` | 功能完整，有真机/真环境验证 | 通过 | 真实功能 | CI 编译门禁 + `evidence` 链接验证记录 |
| `compile-only` | 保证编译链接，不承诺功能 | 通过 | 未验证或降级 | 至少 `cargo check` / `build` 的 CI job |
| `stub` | API 存在但明确降级（no-op 或返回错误） | 通过 | 可预期降级 | 编译门禁 + 断言降级行为的单测 |
| `none` | 不支持 | 清晰拒绝 | 无 | 不需要 CI，但必须给出明确的编译期/文档提示 |

四条硬约束：

- **声明 `full` 必须有 `evidence`**。GitHub 没有通用真机 runner，主仓的 Android
  真机验证也是本地做的（Samsung Note8 API 28）。所以 `evidence` 可以是仓库内的
  真机测试记录文档，而不必是 CI 日志；但**必须存在且可点开**。
- **声明 `compile-only` 的平台上，CI 必须真的 check 这个 target**。只在本地
  `cargo check` 过一次不算背书。
- **分能力声明**：一个组件在不同能力上等级可能不同（例如视频 full、音频 stub）。
  用 `capabilities` 细分，避免用一个笼统的 `full` 掩盖缺口。
- **逐层核对，编译通过 ≠ 功能可用**：声明 `full` 前必须沿完整链路逐层核对 cfg
  门控——设备借出、纹理上传、渲染采样、输出，每一层都要在该平台接通。
  `rgpui-video` 的 Android 走查中，入口 crate 交叉编译通过、`surfaces=1` 进了场景，
  却因主仓两处 `#[cfg(target_os = "linux")]` 漏了 Android 而黑屏；只有真机跑一遍
  才抓出来。**真机 smoke 是唯一能发现这类跨层漏门的手段**，不能用 `cargo check`
  代替。

## 3. 声明格式

```toml
[package.metadata.rgpui]
schema = 1                      # 规范版本，校验脚本按此解析
plugin = "video"                # 组件短名

[package.metadata.rgpui.platforms]
windows = { level = "full", backend = "ruzora-d3d11", since = "0.1.0" }
linux   = { level = "full", backend = "ruzora-wgpu-cpu", since = "0.1.0",
            capabilities = { video = "full", audio = "stub" },
            evidence = "docs/linux-test-machine-guide.md" }
macos   = { level = "compile-only", backend = "none", note = "无真机解码路径" }
android = { level = "full", backend = "ruzora-wgpu-cpu", since = "0.1.0",
            capabilities = { video = "full", audio = "stub" },
            evidence = "docs/android-device-report.md" }
```

字段约定：`level` 必填；`backend` 说明该平台具体实现；`since` 从哪个版本起；
`features` 该平台要开的 feature；`capabilities` 分能力等级；`evidence` 验证记录；
`note` 限制说明。metadata 是**声明**，不是实现——CI 校验脚本负责比对声明与代码
cfg、CI job 是否一致。上面示例取自 `rgpui-video` 的实际声明，随实现同步维护。

## 4. 能力查询 API

调用方不应靠「编译过没过」猜能力。每个组件导出：

```rust
pub fn platform_support() -> PlatformSupport;   // 由 cfg 在编译期决定

pub struct PlatformSupport {
    pub level: SupportLevel,       // 整体等级（核心功能）
    pub backend: &'static str,
    pub video: SupportLevel,       // 分能力字段，名称由组件自定
    pub audio: SupportLevel,
    // 组件可加 has_native_source() / has_audio() 等便捷方法
}
```

`capabilities` 的具体字段随组件能力而定，**元数据里用 map、API 里用具名字段**
即可，不强制固定形状；规范要求的是「分能力可查」，不是统一 struct。

- 对 `none` 平台二选一，且必须在文档里写明选了哪种：
  - API 用 `#[cfg]` 不存在，配 `compile_error!` 给出「该组件不支持 android，
    请自行实现 Player/Producer」的清晰提示；
  - 或 API 存在但返回 `Unsupported` 错误，运行时可探测。
- 禁止第三种情况：API 存在、能编译、调用时因未定义符号崩溃。

## 5. 依赖与 feature 治理

- 平台相关依赖一律放 `[target.'cfg(target_os = "…")'.dependencies]`；
  Windows 的 D3D11、Linux 的 wgpu 不能泄漏到纯 Rust 平台。
- 可选原生能力用 feature gate，`default` 保持最小。依赖主仓时写
  `default-features = false`，只转发需要的 feature——第三方组件把主仓 default
  拉回来，是之前 TUI 体积失控的根因，不能重演。
- 声明 `full` 的平台，其必需 feature 要写进 `features` 字段，调用方照抄即可。

## 6. 原生 SDK / Java 代码交付（Android 重点）

这是「用 cargo 依赖一个组件，怎么保证 Android SDK/Java 代码正确运行」的答案。
复用主仓既有设施，分三层契约：

1. **优先不写 JNI**：如果能力已在 `rgpui-android` 的 `Platform` / `App` API 里，
   组件直接调用，不自带 Java 代码。这是主仓 §15 的明确优先级。
2. **必须自带原生代码时**：
   - 采用主仓同款**胶水注入模式**：Java/Kotlin 类放组件约定的包（如
     `launcher.rgpui.video`），由组件提供 `sync` 脚本或 `rgpui android sync`
     注入到调用方 `android/app/src/main/java/`；长期 AAR 化后改为 AAR 依赖。
   - **版本绑定**：crate 版本 = 胶水/AAR 版本 = JNI 契约版本，同一 Git tag 发布。
   - **JNI 契约**：声明 native 库名、Java 类名、方法签名作为稳定 ABI；native 侧
     提供版本握手函数，Java 侧初始化时比对，不一致立即报错，避免「JNI 找不到方法」
     的运行时崩溃。**native 库名在两个独立位置重复**——`AndroidManifest.xml` 的
     `meta-data android.app.lib_name` 与 `System.loadLibrary("...")`。两处必须一致：
     走查中只改了 manifest 漏改 Java，真机直接 `UnsatisfiedLinkError` 崩溃。
     库名变更要当成一次 ABI 变更，两处同步改并有 CI/真机验证兜底。
   - **初始化契约**：组件提供 `init` API，调用方在 `android_main` 里于日志/panic
     hook 之后调用；未初始化时组件 API 返回明确错误。
   - **Manifest/Gradle 变更由调用方维护**：组件文档列出所需权限、Activity、
     `abiFilters`、`minSdk`；`rgpui android doctor` 负责体检。
   - **构建**：`cargo ndk -t arm64-v8a -P 31 ... build`，NDK 版本与 ABI 写进
     metadata 或 README；`-P 31` 是链接基线不是 `minSdk`，高版本 API 用
     `dlsym` 动态查（主仓踩过的 `dlopen` 坑）。
3. **验证**：至少 `cargo ndk build` 各目标 ABI；声明 `full` 还要真机 smoke
   （加载库 → 初始化 → 产出第一帧/首个结果），记录在 `evidence`。
   **smoke 必须目视核对「画面正确」而不只是「有画面」**：拉伸、宽高比失真、
   模糊、错位都不会让编译或 logcat 报错，只能靠截图核对。播放器类组件尤其要
   确认横屏视频在竖屏中按 `Contain` 等比显示而非铺满拉扁（rgpui-video 真机踩过）。

## 7. 消费方集成（本规范最容易漏的一环）

前三节都在讲「组件怎么声明」，但声明再完整，如果消费方从零接入时要靠读源码
才能跑起来，规范就没落地。本章用 `rgpui-video` 的真实走查给出**集成契约**：

### 7.1 配套依赖必须显式声明

组件几乎不可能单独使用——`video()` 返回的是主仓的 element，消费方要把它塞进
视图就必须同时依赖 `rgpui`、写 `Render`，真机还要 `rgpui-platform` + 平台后端。
走查中消费方只声明 `rgpui-video` 一个依赖，编译直接 `unresolved import rgpui`；
补齐后实际需要 **4 个依赖**（以 Windows 桌面为例）：

```toml
[dependencies]
rgpui = { version = "1.9.0", default-features = false }
rgpui-platform = "1.9.0"
rgpui-video = { path = ".../rgpui-video/crates/rgpui-video" }
[target.'cfg(target_os = "windows")'.dependencies]
rgpui-windows = "1.9.0"
```

组件作者在 metadata 里用 `requires` 字段声明这份清单（键是 crate 名，值是版本
要求），让调用方和未来的 `rgpui doctor` 能读到，而不是靠 README 猜：

```toml
[package.metadata.rgpui.requires]
rgpui = ">=1.9.0, <2"
rgpui-platform = ">=1.9.0, <2"
```

`requires` 是**声明**，Cargo 不会自动装上这些依赖——消费方仍要自己写进
`Cargo.toml`。它解决的是「可发现性」：调用方一眼知道要用哪些配套 crate。

### 7.2 宿主工程由主仓 CLI 生成，组件不得自带

这是走查推翻的一个假设。**不要在组件仓库里放一份 Android 宿主工程让你复制**——
走查最初正是这么做的（`examples/android_video/android`），结果那份从主仓
`hello_mobile` 复制的 23 个 Java 文件很快落后于框架：CLI 模板已有冷启动页
`RgpuiSplash`、块首退格哨兵等新修复，复制品没有。主仓 §14.2 明确把胶水 Java
列为「由 rgpui 框架维护、应用不应复制」，`rgpui android sync` 负责升级。

消费方的正路是让**主仓 CLI** 生成宿主工程：

```powershell
rgpui android init              # 生成 android/ 全套（胶水 Java / Gradle / Manifest）
rgpui android init --fix-cargo  # 补 [lib] cdylib 与 Android 目标依赖
rgpui android sync              # 框架升级后同步胶水 Java
```

组件只需要声明「我用到了哪些平台能力、需要什么权限/Activity」，宿主工程本身
交给 CLI。组件 example 里的 `android/` 只作为**本仓真机验证用**，不是给消费方
复制的模板——README 必须写明这一点，否则消费方一定会抄错。

### 7.3 主仓依赖的版本契约

1.9.0 已发布，`rgpui` / `rgpui-platform` / `rgpui-windows` / `rgpui-wgpu` /
`rgpui-android` 统一走 registry 1.9.0；CLI 的 `rgpui android init --fix-cargo`
也按 registry 版本补齐。**组件必须声明自己依赖的主仓最低版本**（`requires.rgpui`），
并在 README 写明「全部主仓依赖必须统一来源：要么统一走 registry 版本，要么在
本地开发时统一 path 指向同一工作树，不能混用」。混用会编译出两个 `rgpui` 类型，
出现「明明是同一个 element 却过不了类型检查」的诡异错误。

### 7.4 消费方可运行的验证清单

发布前，组件作者要在一个**仓库外**的最小消费项目里真实走一遍：

- [ ] 只声明组件 + `requires` 里的依赖，能编译出一个空应用
- [ ] 照 README 用法写出核心调用（这里是 `video().source()`），无编译错误
- [ ] Android：`rgpui android init` 生成的宿主工程能加载组件的 `.so` 并出画面
- [ ] 不复制组件仓库里的 example 宿主工程也能跑通
- [ ] `platform_support()` 在目标平台的返回值与声明矩阵一致

## 8. 发布前自检清单

- [ ] `Cargo.toml` 有 `[package.metadata.rgpui]` 与全部支持平台的声明
- [ ] README、lib.rs 文档、metadata 三处平台矩阵一致
- [ ] 每个声明的平台在 CI 里有对应 job（声明 `none` 除外）
- [ ] 每个 `full` 平台有 `evidence` 链接
- [ ] 平台依赖在 target-specific section，主仓依赖 `default-features = false`
- [ ] 有 `platform_support()` 或明确的 `compile_error!`
- [ ] Android 原生代码遵守 §6，版本绑定与初始化契约齐全
- [ ] native 库名在 manifest `lib_name` 与 Java `System.loadLibrary` 两处一致
- [ ] 声明 `full` 的平台，已沿解码→设备借出→上传→渲染采样→输出逐层核对 cfg
- [ ] 声明 `full` 的平台，真机 smoke 已目视核对画面宽高比/几何，非仅「有画面」
- [ ] metadata 有 `requires` 配套依赖声明，README 有对应集成章节
- [ ] 组件仓库的 example 宿主工程标注为「验证用、勿复制」，消费方正路是 CLI
- [ ] 已在仓库外最小消费项目走通 §7.4 清单
- [ ] docs.rs 文档首页能看到平台矩阵与快速开始
- [ ] `rgpui doctor plugin <组件路径>` 全绿（见 §9）

## 9. 机器校验器：`rgpui doctor plugin`

`schema = 1` 的校验器已实现，落在主仓 CLI（1.9.0），用法：

```bash
rgpui doctor plugin <组件 crate 路径>    # 单 crate 仓库可直接传仓库根
rgpui doctor plugin                       # 默认当前目录
rgpui doctor plugin <路径> --strict       # CI 门禁：有未通过项即非零退出码
```

默认只做诊断，退出码恒为 0（人看输出即可）。加 `--strict` 后，只要有一项未通过
就返回非零退出码，可直接用于 CI 门禁：

```yaml
- run: rgpui doctor plugin crates/my-plugin --strict
```

它读取 `[package.metadata.rgpui]`，校验以下项（输出沿用 doctor 的 ✅/❌ 风格）：

| 检查 | 规则 |
|---|---|
| schema | 必须是 `schema = 1` |
| 等级合法 | `level` ∈ full / compile-only / stub / none |
| 三处一致 | metadata vs crate 文档 vs README 的平台矩阵，逐平台逐等级比对；文档多出的平台也报 |
| evidence | 声明 `full` 必须有 `evidence`，且指向的文件存在（支持 `#锚点`） |
| 源码 cfg | 声明 `full` 的平台源码须有该平台的正向 cfg 分支；compile-only 允许走降级分支 |
| CI 背书 | full / compile-only 的平台 CI 里须有该平台的 target triple 或 runner 标签 |

路径解析会自动从 crate 目录向上找 Git 根：README、evidence、CI 在仓库根查找，
crate 文档与 `src/` 在 crate 目录查找——单 crate 与 workspace 子成员都支持。

**校验器的边界**（必须由人工走查与真机 evidence 补齐，机器查不了）：

- cfg 检查是**粗粒度**的「源码是否提及该平台 cfg」，不保证解码→设备借出→上传→
  渲染采样→输出每一层都接通（这正是 §2 逐层核对条款的由来）。
- evidence 只检查文件存在，不验证内容真伪；宽高比、音画同步等必须目视核对。
- metadata 的 `requires` 只声明配套依赖，Cargo 不会自动安装（§7.1）。

因此校验器是**防漂移的门禁**，不是"声明可信"的充分条件。它保证三处声明不打架、
full 有证据文件、CI 有编译门禁；"声明是否属实"仍走 §8 自检清单与真机走查。
