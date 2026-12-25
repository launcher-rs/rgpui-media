//! 音频解码层客观验证工具（不需要声卡、不需要人耳）。
//!
//! ```bash
//! cargo run -p rgpui-video --example audio_decode_verify -- <媒体文件>
//! ```
//!
//! 完整解码文件的默认音轨，输出客观指标（采样率/声道/样本数/时长/RMS/峰值/有限值），
//! 退出码 0 表示「解码层健康」，1 表示「解码层有问题」，2 表示「打不开/解码失败」。
//! 可用于 CI、真机 adb shell 或任何脚本的自动断言——它只验证「音轨能解且 PCM 合理」，
//! 不验证「有声音输出」（Android 输出层由 cpal/AAudio 负责）。

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("用法: audio_decode_verify <媒体文件>");
        std::process::exit(2);
    };

    match rgpui_video::verify_file(&path) {
        Ok(report) => {
            println!("{}", report.summary());
            let violations = report.violations();
            if violations.is_empty() {
                println!("结论: 解码层健康");
            } else {
                println!("结论: 解码层有问题");
                for v in violations {
                    println!("  - {v}");
                }
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("解码失败: {error}");
            std::process::exit(2);
        }
    }
}
