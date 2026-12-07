# PeaceEmu GB core

This crate is the shared DMG / Game Boy Color machine implementation. It is not the ARM7TDMI GBA core and does not implement GBA's physical backward-compatibility mode.

## Minimal host loop

```rust
use peaceemu_gb_core::{GameBoy, JoypadButton, ModelSelection};

let rom = std::fs::read("game.gb")?;
let mut game = GameBoy::from_rom(rom, ModelSelection::Auto)?;
// Or supply a 256-byte DMG / 2304-byte CGB boot ROM:
// let mut game = GameBoy::from_rom_with_boot_rom(rom, ModelSelection::Auto, boot_rom)?;

loop {
    let outcome = game.step()?;
    if outcome.frame_ready {
        let rgba_pixels = game.framebuffer();
        // Present 160 × 144 packed 0xAARRGGBB pixels through the host renderer.
        let _ = rgba_pixels;
    }

    let mut audio = [[0_i16; 2]; 512];
    let count = game.drain_audio_samples(&mut audio);
    // Queue audio[..count] through the host audio backend.

    game.set_button(JoypadButton::A, false);
}
```

The host owns input polling, frame pacing and audio-device scheduling. The core itself does not open a window or audio device.

## Persistence and link cable

- Use `save_persistent_data()` and `load_persistent_data()` for cartridge battery data.
- Use `save_state()` and `load_state()` for complete machine snapshots; state files are versioned and rejected if the ROM or hardware mode differs.
- `from_rom()` starts from a post-boot state; `from_rom_with_boot_rom()` maps a supplied DMG/CGB boot ROM and unmaps it through FF50.
- Use `has_battery()` to decide whether to persist data automatically.
- Use `rumble_enabled()` to forward MBC5 rumble state to the host.
- Two machines can exchange an externally-clocked serial byte by configuring both serial ports for external clock and calling `clock_link_edge(&mut peer)` for each cable edge.

Battery images use a versioned format. Current images include a ROM fingerprint so a save from a different game with the same mapper and RAM size is rejected; legacy version-1 images remain importable.

## Throughput benchmark

Run a release-mode synthetic workload with the PPU and APU active:

```sh
cargo run --release --manifest-path PeaceEmu-GB/gb/Cargo.toml --example throughput
```

This reports a synthetic instruction-loop throughput ratio; it is not a substitute for testing commercial ROMs or measuring the host-integrated frontend.

## Current limitations

This is an actively developed core, not yet a compatibility-complete emulator. See [GB_CORE_ROADMAP.md](../../GB_CORE_ROADMAP.md) for the remaining work: boot ROM conformance tests, full bus-cycle accuracy, a PPU FIFO pipeline, CGB HDMA arbitration edge cases, APU quirks, additional cartridge controllers, public test-ROM suites and PeaceEmu host integration. No full-speed or game-compatibility claim is made until those are measured.
