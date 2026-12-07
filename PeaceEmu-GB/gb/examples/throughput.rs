use peaceemu_gb_core::{GameBoy,ModelSelection};
use std::time::Instant;

fn main()->Result<(),Box<dyn std::error::Error>> {
    let mut rom=vec![0;0x8000];
    rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
    // NOP; JP $0100 — deterministic CPU workload with a live PPU and APU.
    rom[0x100..0x103].copy_from_slice(&[0x00,0xC3,0x00]);
    rom[0x103]=0x01;
    let mut game=GameBoy::from_rom(rom,ModelSelection::Auto)?;
    game.bus_mut().write(0xFF40,0x91);
    game.bus_mut().write(0xFF47,0xE4);
    game.bus_mut().write(0x8000,0xAA);
    game.bus_mut().write(0x8001,0x55);
    game.bus_mut().write(0xFF26,0x80);
    game.bus_mut().write(0xFF11,0x80);
    game.bus_mut().write(0xFF12,0xF0);
    game.bus_mut().write(0xFF14,0x80);
    game.bus_mut().write(0xFF24,0x77);
    game.bus_mut().write(0xFF25,0x11);

    const FRAMES:u64=120;
    let start=Instant::now();
    for _ in 0..FRAMES {
        let frame_ready=game.run_until_frame(20_000).map_err(|error|std::io::Error::other(format!("{error:?}")))?;
        if !frame_ready {return Err(std::io::Error::other("frame budget exhausted").into());}
        let mut audio=[[0i16;2];1024];
        game.drain_audio_samples(&mut audio);
    }
    let elapsed=start.elapsed().as_secs_f64();
    let simulated=FRAMES as f64/59.7275;
    println!("frames: {FRAMES}");
    println!("wall time: {elapsed:.3}s");
    println!("simulated time: {simulated:.3}s");
    println!("throughput: {:.2}x realtime",simulated/elapsed);
    Ok(())
}
