//! rgpui-video 的 Android 真机验证宿主。
//!
//! 只做一件事：打开 `/data/local/tmp/rgpui_video_sample.mp4`，用
//! `video().source(path)` 渲染真实视频帧。用来验证这条链路：
//! ruzora 纯 Rust 解码 → paint 期经 `PlatformWindow::with_render_device` 借 wgpu 设备
//! → `WgpuUploader` 同设备上传 → `scene.surfaces` 采样呈现。
//!
//! 用法见同目录 `android/` 与 `README.md`。这是验证样例，不是发布组件。

use rgpui::{ParentElement, Render, Styled, Window, rgb};
use rgpui_video::video;

/// 测试片源：adb push 到这个路径。用 `/data/local/tmp/` 因为无需权限。
const VIDEO_PATH: &str = "/data/local/tmp/rgpui_video_sample.mp4";

/// 视频视图：真实帧 + 默认控制条，铺满窗口。
struct VideoDemo;

impl Render for VideoDemo {
    fn render(
        &mut self,
        _window: &mut Window,
        _cx: &mut rgpui::Context<Self>,
    ) -> impl rgpui::IntoElement {
        rgpui::div()
            .size_full()
            .bg(rgb(0x000000))
            .child(video().source(VIDEO_PATH).controls(true).size_full())
    }
}

/// 桌面预览占位（本示例主用途是 Android；桌面只保证能编译）。
#[cfg(not(target_os = "android"))]
pub fn main() {
    println!("android_video 仅用于 Android 真机验证，请用 cargo ndk + Gradle 出包");
    // 保活：让 VideoDemo 在桌面编译期也被引用，避免 cfg 分支漂移。
    let _ = VIDEO_PATH;
    let _ = core::mem::size_of::<VideoDemo>();
}

/// Android 入口：日志 → panic hook → 平台 → 事件循环 → 开窗口。
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    use rgpui::{AppContext, Application};
    use rgpui_android::bridge::{init_platform, install_panic_hook, shared_platform};

    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("rgpui_video"),
    );
    install_panic_hook();
    log::info!("android_video: android_main entered, path={VIDEO_PATH}");

    let support = rgpui_video::platform_support();
    log::info!(
        "android_video: platform_support level={:?} video={:?} audio={:?} has_audio={}",
        support.level,
        support.video,
        support.audio,
        support.has_audio()
    );

    // 解码层启动自检：整段解码音轨，把客观指标写进 logcat。
    // 这是「音轨可解且 PCM 合理」的机器可查证据，不依赖人耳、也不依赖声卡；
    // 输出层由 cpal/AAudio 负责（真机轨道证据见 docs/android-device-report.md）。
    // grep "音频解码验证" 即可自动断言。
    match rgpui_video::verify_file(VIDEO_PATH) {
        Ok(report) => {
            log::info!("android_video: {}", report.summary());
            let violations = report.violations();
            if violations.is_empty() {
                log::info!("android_video: 解码层健康（音轨可解，非静音）");
            } else {
                log::warn!("android_video: 解码层异常: {:?}", violations);
            }
        }
        Err(error) => log::warn!("android_video: 解码层自检失败: {error}"),
    }

    let _platform = init_platform(&app);
    let Some(shared) = shared_platform() else {
        log::error!("android_video: 全局平台未就绪");
        return;
    };
    log::info!("android_video: entering Application::run");
    Application::with_platform(shared.into_rc()).run(|cx| {
        cx.open_window(rgpui::WindowOptions::default(), |_window, cx| {
            cx.new(|_| VideoDemo)
        })
        .ok();
        cx.activate(true);
    });
    log::info!("android_video: Application::run returned");
}
