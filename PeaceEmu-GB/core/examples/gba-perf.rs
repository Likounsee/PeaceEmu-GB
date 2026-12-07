//! Reproducible, ROM-driven benchmark for the GBA emulation core.
//!
//! This measures the emulator core (CPU, memory, timers, PPU and APU) without
//! a windowing backend or real audio device. It deliberately requires the
//! caller to provide their own ROM and BIOS.

use rustboyadvance_core::prelude::{
    DynAudioInterface, GameBoyAdvance, GamepakBuilder, NullAudio,
};
use std::path::PathBuf;
use std::time::Instant;

const NOMINAL_FRAME_RATE: f64 = 59.7275;
const DEFAULT_MEASURED_FRAMES: usize = 600;
const DEFAULT_WARMUP_FRAMES: usize = 120;
const BIOS_SIZE: usize = 16 * 1024;

fn usage() -> &'static str {
    "Usage: cargo run --release -p rustboyadvance-core --example gba-perf -- <rom.gba> <bios.bin> [measured-frames] [warmup-frames]"
}

fn parse_frame_count(value: Option<&String>, default: usize, name: &str) -> Result<usize, String> {
    let Some(value) = value else {
        return Ok(default);
    };

    let count = value
        .parse::<usize>()
        .map_err(|_| format!("{name} must be a positive integer"))?;
    if count == 0 {
        return Err(format!("{name} must be greater than zero"));
    }
    Ok(count)
}

fn run() -> Result<(), String> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if !(2..=4).contains(&args.len()) {
        return Err(usage().to_owned());
    }

    let rom_path = PathBuf::from(&args[0]);
    let bios_path = PathBuf::from(&args[1]);
    if !rom_path.is_file() {
        return Err(format!("ROM does not exist or is not a regular file: {}", rom_path.display()));
    }
    if !bios_path.is_file() {
        return Err(format!("BIOS does not exist or is not a regular file: {}", bios_path.display()));
    }

    let bios = std::fs::read(&bios_path)
        .map_err(|error| format!("Could not read BIOS {}: {error}", bios_path.display()))?;
    if bios.len() != BIOS_SIZE {
        return Err(format!(
            "Invalid GBA BIOS size: expected {BIOS_SIZE} bytes, got {}",
            bios.len()
        ));
    }

    let measured_frames =
        parse_frame_count(args.get(2), DEFAULT_MEASURED_FRAMES, "measured-frames")?;
    let warmup_frames =
        parse_frame_count(args.get(3), DEFAULT_WARMUP_FRAMES, "warmup-frames")?;

    // Benchmarking must never create or modify a game's persistent .sav file.
    let cartridge = GamepakBuilder::new()
        .file(&rom_path)
        .without_backup_to_file()
        .build()
        .map_err(|error| format!("Could not load ROM: {error}"))?;
    let audio: DynAudioInterface = NullAudio::new();
    let mut gba = GameBoyAdvance::new(bios.into_boxed_slice(), cartridge, audio);

    for _ in 0..warmup_frames {
        gba.frame();
    }

    let start = Instant::now();
    for _ in 0..measured_frames {
        gba.frame();
    }
    let elapsed = start.elapsed();
    let elapsed_seconds = elapsed.as_secs_f64();
    if elapsed_seconds <= 0.0 {
        return Err("Benchmark timer returned a zero-duration measurement".to_owned());
    }

    // Read a result after timing to make the final emulated state observable
    // and provide a lightweight reproducibility marker for the same ROM/run.
    let framebuffer_checksum = gba
        .get_frame_buffer()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, pixel| {
            (hash ^ u64::from(*pixel)).wrapping_mul(0x0000_0100_0000_01b3)
        });

    let fps = measured_frames as f64 / elapsed_seconds;
    let realtime_factor = fps / NOMINAL_FRAME_RATE;
    println!("PeaceEmu GBA core benchmark");
    println!("ROM: {}", rom_path.display());
    println!("Warm-up frames: {warmup_frames}");
    println!("Measured frames: {measured_frames}");
    println!("Elapsed: {:.3} s", elapsed_seconds);
    println!("Emulated frame rate: {:.2} FPS", fps);
    println!("Real-time factor: {:.2}x (1.00x = native GBA speed)", realtime_factor);
    println!("Framebuffer checksum: {framebuffer_checksum:016x}");
    println!("Scope: core only; excludes GhostEngine presentation and device audio output");

    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(2);
    }
}
