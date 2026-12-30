//! 真实 AAC 音轨的解码层验证。
//!
//! 使用仓库内的小型 AAC 测试素材（`tests/fixtures/audio_aac.m4a`，48 kHz 单声道、
//! 约 2 秒），不再依赖外部 ruzora 工作树，CI 默认门禁即可运行。
//! 需要验证其它媒体文件时可设置 `RGPUI_AUDIO_SAMPLE` 覆盖。

use rgpui_video::verify_file;

fn sample_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("RGPUI_AUDIO_SAMPLE") {
        let p = std::path::PathBuf::from(p);
        if p.exists() {
            return p;
        }
    }
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio_aac.m4a")
}

#[test]
fn decodes_real_aac_track_with_objective_metrics() {
    let path = sample_path();
    let report = verify_file(&path).expect("解码真实 AAC 音轨失败");
    println!("{}", report.summary());

    // fixtures/audio_aac.m4a 的已知客观指标（AAC 48 kHz 单声道 2.03s）。
    assert_eq!(report.sample_rate, 48_000);
    assert_eq!(report.channels, 1);
    assert!(report.total_samples > 0);
    assert!(report.decoded_duration > 1.9 && report.decoded_duration < 2.1);
    assert!(report.rms > 0.0, "真实音轨不应解出静音");
    assert!(report.all_finite);
    assert!(report.is_healthy(), "violations={:?}", report.violations());
}
