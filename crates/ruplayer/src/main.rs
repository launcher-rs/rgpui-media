//! ruplayer：rgpui-media 的桌面参考播放器。
//!
//! 支持视频与音频播放（视频走 `RuzoraPlayer`，音频走 `rgpui-audio` 真实输出后端）、
//! 播放列表 / 循环 / 随机、媒体元数据与章节、字幕与多音轨、文件对话框、拖放与快捷键。

mod app;
mod audio_player;

use std::path::PathBuf;

use rgpui::{App, AppContext, Bounds, WindowBounds, WindowOptions, px, size};
use rgpui_platform::application;

const HELP: &str = "ruplayer - rgpui-media 桌面播放器

用法:
  ruplayer [媒体文件...]

快捷键:
  空格        播放 / 暂停
  ← / →       后退 / 前进 5 秒
  ↑ / ↓       音量 +/- 5%
  M           静音
  F           全屏
  N / P       下一项 / 上一项（也可用 PageDown / PageUp）
  L           显示 / 隐藏播放列表
  I           显示 / 隐藏媒体信息
  C           字幕开关（Shift+C 切换字幕轨）
  A           切换音轨
  R           循环模式（关 / 列表 / 单曲）
  S           随机播放
  Ctrl+O      打开文件
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{HELP}");
        return;
    }
    let paths: Vec<PathBuf> = args.into_iter().map(PathBuf::from).collect();

    application().run(move |cx: &mut App| {
        // 按主显示器可见区域给默认窗口定尺寸：小屏等比缩小，避免超出屏幕。
        let available = cx
            .primary_display()
            .map(|display| display.visible_bounds().size)
            .unwrap_or_else(|| size(px(1280.0), px(800.0)));
        let window_width = (available.width.as_f32() - 96.0).clamp(640.0, 1220.0);
        let window_height = (available.height.as_f32() - 120.0).clamp(480.0, 760.0);
        let window_size = size(px(window_width), px(window_height));
        let bounds = Bounds::centered(None, window_size, cx);
        let initial_paths = paths;
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: true,
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| app::PlayerApp::new(initial_paths, cx));
                view.update(cx, |_, cx| cx.focus_self(window));
                view
            },
        );
        if let Err(error) = opened {
            eprintln!("创建 ruplayer 窗口失败: {error}");
            return;
        }
        cx.activate(true);
    });
}
