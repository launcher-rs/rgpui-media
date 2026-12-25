//! 无头媒体探针：不建窗口，直接检查 ruzora 视频/音频源能否真正解出数据。
//!
//! 运行：`cargo run -p rgpui-video --example probe_media -- <路径> [取帧数]`
//! 用途：区分「窗口活着」与「真的在播」——窗口可能静音显示空画面，
//! 本探针打印轨道参数、实际解出的帧数与音频样本数，便于定位格式支持问题。

use std::path::PathBuf;
use std::time::Instant;

use ruzora_audio::AudioSource;
use ruzora_playback::VideoSource;

fn main() {
    let path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/sample.mp4")
        });
    let frames: usize = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(30);
    // 可选第三个参数：测 seek 到该秒数的耗时（验证关键帧跳转是否生效）。
    let seek_to: Option<f64> = std::env::args().nth(3).and_then(|value| value.parse().ok());

    println!("文件: {}", path.display());
    match VideoSource::open(&path) {
        Ok(mut source) => {
            println!(
                "视频: {}x{} codec={:?} duration={:?}s",
                source.width(),
                source.height(),
                source.codec(),
                source.duration()
            );
            let mut decoded = 0usize;
            let mut last_pts = 0.0f64;
            let mut saved = false;
            for _ in 0..frames {
                match source.next_frame() {
                    Ok(Some(frame)) => {
                        decoded += 1;
                        last_pts = frame.pts;
                        // 可选：导出第一帧解码画面为 PPM，直接对比源片（区分解码错与渲染错）。
                        // PROBE_FRAME_N 指定导出第几帧（默认第一帧）。
                        let export_at: usize = std::env::var("PROBE_FRAME_N")
                            .ok()
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(1);
                        if !saved && decoded == export_at {
                            saved = true;
                            if let Ok(ppm) = std::env::var("PROBE_PPM") {
                                // 可选 PROBE_RAW_Y=1：直接导出 Y 平面为灰度 PPM，绕开 to_rgba。
                                if std::env::var("PROBE_RAW_Y").is_ok() {
                                    if let Some(plane) = frame.frame.data.first() {
                                        let w = frame.frame.width as usize;
                                        let h = frame.frame.height as usize;
                                        let mut bytes = format!("P5\n{w} {h}\n255\n").into_bytes();
                                        bytes.extend_from_slice(&plane[..(w * h).min(plane.len())]);
                                        if let Err(error) = std::fs::write(&ppm, bytes) {
                                            println!("导出 Y 平面失败: {error}");
                                        } else {
                                            println!("已导出 Y 平面: {ppm}");
                                        }
                                    }
                                } else if let Some(rgba) =
                                    ruzora_video::frame_convert::from_core_frame(&frame.frame)
                                        .ok()
                                        .and_then(|video| video.to_rgba())
                                {
                                    let mut bytes =
                                        format!("P6\n{} {}\n255\n", rgba.width, rgba.height)
                                            .into_bytes();
                                    for chunk in rgba.data.as_chunks::<4>().0 {
                                        bytes.extend_from_slice(&chunk[..3]);
                                    }
                                    if let Err(error) = std::fs::write(&ppm, bytes) {
                                        println!("导出解码帧失败: {error}");
                                    } else {
                                        println!("已导出解码帧: {ppm}");
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        println!("视频解码第 {decoded} 帧后出错: {error}");
                        break;
                    }
                }
            }
            println!("视频: 解出 {decoded} 帧，末帧 pts={last_pts:.3}s");
            if let Some(target) = seek_to {
                let started = Instant::now();
                match source.seek(target) {
                    Ok(()) => {
                        let elapsed = started.elapsed();
                        let first_pts = source
                            .next_frame()
                            .ok()
                            .flatten()
                            .map(|frame| frame.pts)
                            .unwrap_or(-1.0);
                        println!(
                            "seek({target:.1}s): 耗时 {:.3}s，首帧 pts={first_pts:.3}s",
                            elapsed.as_secs_f64()
                        );
                    }
                    Err(error) => println!("seek({target:.1}s) 失败: {error}"),
                }
            }
        }
        Err(error) => println!("视频打开失败: {error}"),
    }

    match AudioSource::open(&path) {
        Ok(mut source) => {
            println!(
                "音频: {} Hz / {} 声道",
                source.sample_rate(),
                source.channels()
            );
            let mut samples = 0usize;
            let mut chunks = 0usize;
            for _ in 0..frames {
                match source.next_chunk() {
                    Ok(Some(chunk)) => {
                        chunks += 1;
                        samples += chunk.samples.len();
                    }
                    Ok(None) => break,
                    Err(error) => {
                        println!("音频解码第 {chunks} 块后出错: {error}");
                        break;
                    }
                }
            }
            println!("音频: {chunks} 块 / {samples} 样本");
        }
        Err(error) => println!("音频打开失败: {error}"),
    }
}
