// No console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod app;
mod audio;
mod engine;
mod settings;
mod system;
mod update;
mod view;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("solo=info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--engine-only") {
        let seconds = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(60);
        engine_only(seconds);
        return Ok(());
    }
    if !system::claim_single_instance(app::show_window) {
        return Ok(());
    }
    app::run(args.iter().any(|a| a == "--hidden"))
}

/// Runs without a window and prints what the engine does, for testing.
fn engine_only(seconds: u64) {
    let engine = engine::Engine::start(Default::default());
    for i in 1..=seconds {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let m = engine.take_meters();
        let mean = |f: fn(&solo_dsp::Meters) -> f32| m.iter().map(f).sum::<f32>() / m.len().max(1) as f32;
        println!(
            "{i}s blocks {} mic {:.0} leak {:.0} voice {:.0} out {:.0} play {:.0} | {:?} {:?}",
            m.len(),
            mean(|m| m.mic),
            mean(|m| m.leak),
            mean(|m| m.voice),
            mean(|m| m.out),
            mean(|m| m.playback),
            engine.status(),
            engine.mic_level()
        );
    }
}
