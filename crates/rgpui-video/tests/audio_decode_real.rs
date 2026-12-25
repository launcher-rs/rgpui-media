//! 真实 AAC 音轨的解码层验证（可选，需要外部素材）。
//!
//! 默认 `cargo test` 不跑（标了 `#[ignore]`），因为测试素材 sample.mp4 属于
//! ruzora 仓库、不在本仓库内。CI 靠 src/audio_verify.rs 的代码生成 WAV 单测
//! 验证解码管线；本测试用于本地/真机有真实素材时跑一遍，把「真实 AAC 可解」
//! 固化成证据。
//!
//! ```bash
//! # 用本仓默认素材路径（隔壁 ruzora 工作树）
//! cargo test -p rgpui-video --test audio_decode_real -- --ignored
//! # 或指定任意媒体文件
//! RGPUI_AUDIO_SAMPLE=/path/to/sample.mp4 cargo test -p rgpui-video --test audio_decode_real -- --ignored
//! ```

use rgpui_video::verify_file;

fn sample_path() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("RGPUI_AUDIO_SAMPLE") {
        let p = std::path::PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    // 开发机常见布局：ruzora 与本仓同级工作树。
    let p =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ruzora/assets/sample.mp4");
    p.exists().then_some(p)
}

#[test]
#[ignore = "需要外部 AAC 素材（sample.mp4）；见文件头说明"]
fn decodes_real_aac_track_with_objective_metrics() {
    let Some(path) = sample_path() else {
        eprintln!("跳过：未找到 sample.mp4，设置 RGPUI_AUDIO_SAMPLE 指定路径");
        return;
    };
    let report = verify_file(&path).expect("解码真实 AAC 音轨失败");
    println!("{}", report.summary());

    // sample.mp4 的已知客观指标（ffprobe: AAC 48kHz 立体声 7.53s）。
    assert_eq!(report.sample_rate, 48_000);
    assert_eq!(report.channels, 2);
    assert!(report.total_samples > 0);
    assert!(report.decoded_duration > 7.0 && report.decoded_duration < 8.0);
    assert!(report.rms > 0.0, "真实音轨不应解出静音");
    assert!(report.all_finite);
    assert!(report.is_healthy(), "violations={:?}", report.violations());
}
