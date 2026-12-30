//! 游戏音频叠加演示：BGM 淡入循环 + 多个音效 + 总线音量调节。
//!
//! 运行（需要 `cpal-backend` feature）：
//!
//! ```bash
//! cargo run -p rgpui-audio --features cpal-backend --example game_audio
//! # 也可传入一个媒体文件作为 BGM（走 ruzora 流式解码）：
//! cargo run -p rgpui-audio --features cpal-backend --example game_audio -- ../ruzora/assets/sample.mp4
//! ```
//!
//! 没有音频输出设备时自动降级为 [`SilentBackend`] 的无头调度演示，进程仍以 0 退出；
//! 也可加 `--silent` 强制走无头演示。演示不依赖外部素材，未传 BGM 文件时使用程序化合成的 PCM。

use std::f32::consts::TAU;
use std::thread;
use std::time::Duration;

use rgpui_audio::{
    AudioBackend, AudioError, AudioSourceId, BgmPlayer, BusId, CpalRuzoraBackend, Mixer,
    PlaybackParams, SfxPool, SilentBackend,
};

const BGM_ID: &str = "bgm/theme";
const JUMP_ID: &str = "sfx/jump";
const HIT_ID: &str = "sfx/hit";
const SAMPLE_RATE: u32 = 48_000;
/// 合成 BGM 的循环长度（秒）。
const BGM_SECS: f32 = 1.5;
/// 主循环步长（秒）与总步数（3 秒演示）。
const STEP_SECS: f32 = 0.05;
const TOTAL_STEPS: usize = 60;

fn main() {
    if std::env::args().any(|arg| arg == "--silent") {
        println!("强制 SilentBackend 无头调度演示");
        let mut backend = SilentBackend;
        run_show(&mut backend, Some(BGM_SECS), false);
        return;
    }
    match CpalRuzoraBackend::new() {
        Ok(mut backend) => {
            println!(
                "已打开音频输出设备：{} Hz / {} 声道",
                backend.sample_rate(),
                backend.channels()
            );
            match register_assets(&backend) {
                Ok(bgm_duration) => run_show(&mut backend, bgm_duration, true),
                Err(error) => eprintln!("注册音频资源失败：{error}"),
            }
        }
        Err(error) => {
            println!("真实音频后端不可用（{error}），降级为 SilentBackend 无头调度演示");
            let mut backend = SilentBackend;
            run_show(&mut backend, Some(BGM_SECS), false);
        }
    }
}

/// 注册演示资源：默认合成 PCM；传参时 BGM 走流式文件解码。
fn register_assets(backend: &CpalRuzoraBackend) -> Result<Option<f32>, AudioError> {
    let bgm_duration = match std::env::args().nth(1).filter(|arg| !arg.starts_with("--")) {
        Some(path) => {
            let id = AudioSourceId::from(BGM_ID);
            backend.register_file(id.clone(), path)?;
            let duration = backend
                .source_info(&id)
                .and_then(|info| info.duration_secs)
                .map(|secs| secs as f32);
            println!("BGM 使用流式文件，时长 {duration:?} 秒");
            duration
        }
        None => {
            let samples = synth_bgm(SAMPLE_RATE, BGM_SECS);
            backend.register_pcm(BGM_ID, samples, SAMPLE_RATE, 1)?;
            Some(BGM_SECS)
        }
    };
    backend.register_pcm(JUMP_ID, synth_sweep(440.0, 880.0, 0.18), SAMPLE_RATE, 1)?;
    backend.register_pcm(HIT_ID, synth_hit(0.25), SAMPLE_RATE, 1)?;
    Ok(bgm_duration)
}

/// 演示主循环：BGM 淡入 + 定时触发音效 + 中途下调 BGM 总线音量。
fn run_show<B: AudioBackend>(backend: &mut B, bgm_duration: Option<f32>, realtime: bool) {
    let mut mixer = Mixer::new();
    mixer.bus_mut("bgm").set_volume(0.7);
    mixer.bus_mut("sfx").set_volume(0.9);
    let bgm_bus = BusId::from("bgm");
    let sfx_bus = BusId::from("sfx");

    let mut bgm = BgmPlayer::new();
    bgm.set_duration(bgm_duration);
    bgm.play(true, 0.5);

    let bgm_source = AudioSourceId::from(BGM_ID);
    let mut bgm_voice = match backend.play(
        &bgm_source,
        PlaybackParams {
            gain: 0.0,
            looping: true,
            ..Default::default()
        },
    ) {
        Ok(voice) => Some(voice),
        Err(error) => {
            println!("BGM 未能启动（{error}），仅演示调度状态");
            None
        }
    };

    let mut pool = SfxPool::new(4, 2);
    // (触发步, 资源, 声像)
    let events = [
        (8usize, JUMP_ID, -0.8f32),
        (20, JUMP_ID, 0.0),
        (32, HIT_ID, 0.7),
        (36, JUMP_ID, 0.6),
    ];

    for step in 0..TOTAL_STEPS {
        // 回收自然结束的音效名额（真实后端由 mix 线程上报；SilentBackend 恒为空）。
        let finished = backend.take_finished();
        if !finished.is_empty() {
            let released = pool.release_finished(&finished);
            println!("[step {step:02}] 回收自然结束语音 {released} 个");
        }

        // 中途把 BGM 总线音量从 0.7 调到 0.4，演示平方曲线（0.7²→0.49，0.4²→0.16）。
        if step == 24 {
            mixer.bus_mut(bgm_bus.clone()).set_volume(0.4);
            println!("[step {step:02}] BGM 总线音量 0.7 → 0.4");
        }

        let bgm_step = bgm.advance(STEP_SECS);
        let bgm_gain = mixer.mix_gain(&bgm_bus, bgm_step.gain);
        if let Some(voice) = bgm_voice {
            backend.set_gain(voice, bgm_gain);
            if bgm_step.stopped {
                backend.stop(voice);
                bgm_voice = None;
            }
        } else if step == 0 {
            println!("  BGM 使用静默后端：仅推进 BgmPlayer 状态机");
        }

        for (at, id, pan) in events {
            if at != step {
                continue;
            }
            let source = AudioSourceId::from(id);
            let params = PlaybackParams {
                gain: mixer.mix_gain(&sfx_bus, 1.0),
                pan,
                looping: false,
                start_secs: 0.0,
                pitch: 1.0,
            };
            match backend.play(&source, params) {
                Ok(voice) => {
                    let evicted = pool.acquire(source.clone(), voice);
                    for old in &evicted {
                        backend.stop(*old);
                    }
                    println!(
                        "[step {step:02}] 触发音效 {id}（pan {pan:+.1}），活跃语音 {}",
                        backend.active_voices()
                    );
                }
                Err(error) => {
                    println!("[step {step:02}] 音效 {id} 未启动：{error}");
                }
            }
        }

        if realtime {
            thread::sleep(Duration::from_secs_f32(STEP_SECS));
        }
    }

    // 结束场景：统一停声并归还名额。
    for voice in pool.clear() {
        backend.stop(voice);
    }
    if let Some(voice) = bgm_voice {
        backend.stop(voice);
    }
    println!(
        "演示结束：BGM 相位 {:?}，剩余活跃语音 {}",
        bgm.phase(),
        backend.active_voices()
    );
}

/// 合成一段柔和的三音和弦循环（单声道，峰值约 0.27）。
fn synth_bgm(sample_rate: u32, seconds: f32) -> Vec<f32> {
    let frames = (sample_rate as f32 * seconds).round() as usize;
    let edge = 0.03f32;
    (0..frames)
        .map(|index| {
            let t = index as f32 / sample_rate as f32;
            let envelope = (t / edge).min(1.0) * ((seconds - t) / edge).min(1.0);
            let chord = (TAU * 220.0 * t).sin() * 0.25
                + (TAU * 277.18 * t).sin() * 0.18
                + (TAU * 329.63 * t).sin() * 0.12;
            chord * envelope.max(0.0)
        })
        .collect()
}

/// 合成一段频率扫动的短音效（如跳跃声）。
fn synth_sweep(start_hz: f32, end_hz: f32, seconds: f32) -> Vec<f32> {
    let frames = (SAMPLE_RATE as f32 * seconds).round() as usize;
    let mut phase = 0.0f32;
    (0..frames)
        .map(|index| {
            let ratio = index as f32 / frames.max(1) as f32;
            let frequency = start_hz + (end_hz - start_hz) * ratio;
            phase += TAU * frequency / SAMPLE_RATE as f32;
            phase.sin() * (1.0 - ratio) * 0.5
        })
        .collect()
}

/// 合成一段快速衰减的打击音效（如命中声）。
fn synth_hit(seconds: f32) -> Vec<f32> {
    let frames = (SAMPLE_RATE as f32 * seconds).round() as usize;
    (0..frames)
        .map(|index| {
            let t = index as f32 / SAMPLE_RATE as f32;
            let envelope = (-t * 18.0).exp();
            let body = (TAU * 660.0 * t).sin() * 0.5 + (TAU * 990.0 * t).sin() * 0.25;
            body * envelope * 0.6
        })
        .collect()
}
