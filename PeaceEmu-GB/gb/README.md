# PeaceEmu GB core

This crate is the shared DMG / Game Boy Color machine implementation, with a dedicated GBA legacy-compatibility hardware profile. It remains separate from the ARM7TDMI GBA core because GBA backward compatibility switches to the GB-family CPU and devices rather than executing GB ROMs as ARM code.

## Playable GhostEngine desktop host

The repository provides a standalone GB/GBC desktop executable and also embeds the same host in the installable `peaceemu-gba-desktop` module. The unified module dispatches `.gba` files to the ARM7TDMI GBA core and `.gb` / `.gbc` files to this SM83 core. GB/GBC games launched through the GBA module default to GBA legacy compatibility mode; the standalone GB/GBC executable defaults to automatic DMG/CGB selection. Both use GhostEngine, poll all eight joypad buttons, present the frame and queue stereo audio through SDL2.

Build and launch the standalone GB/GBC host from the repository root:

```sh
cargo run --release --manifest-path PeaceEmu-GB/desktop/Cargo.toml --bin peaceemu-gb-desktop -- path/to/game.gb
```

Optional startup arguments:

```sh
cargo run --release --manifest-path PeaceEmu-GB/desktop/Cargo.toml --bin peaceemu-gb-desktop -- path/to/game.gbc --model cgb --boot-rom path/to/cgb_boot.bin
cargo run --release --manifest-path PeaceEmu-GB/desktop/Cargo.toml --bin peaceemu-gb-desktop -- path/to/game.gb --model gba --bios path/to/gba_bios.bin
```

- `--model auto|dmg|cgb|cgb-compat|gba` selects automatic detection, original DMG, native CGB, explicit CGB monochrome compatibility, or the GBA's legacy GB-compatibility hardware profile. Auto mode detects DMG/CGB capability from the cartridge header. `cgb` automatically uses monochrome compatibility for DMG-only carts; `cgb-compat` forces that mode even for dual-mode CGB-capable carts and rejects CGB-only carts.
- `--boot-rom <path>` supplies a legally obtained 256-byte DMG or 2304-byte CGB boot ROM. In `cgb-compat` mode, the CGB boot ROM can initialize the title-specific palette RAM and use CGB PPU/register features during startup; those CPU-visible registers lock after FF50, while the PPU retains the loaded colors. Without a boot ROM, compatibility mode uses a neutral grayscale fallback. This option is not accepted with `--model gba`.
- `--bios <path>` is accepted with `--model gba` and supplies a legally obtained 16 KiB GBA BIOS. The host parses the GB/GBC cartridge before BIOS execution, retains its mapper/RAM state while the ARM7TDMI runs, then moves that same cartridge object into the SM83-owned memory bus after the BIOS requests the legacy switch. This is an explicit software ownership transfer; the internal AGB CGB system-ROM phase and electrical bus timing are still approximated by model-specific post-BIOS initialization. No firmware is bundled.
- Default keys: arrows = D-pad, Z = A, X = B, Space = Select, Enter = Start.
- `--keys` accepts eight comma-separated Windows virtual-key codes in D-pad, A, B, Select, Start order.
- Host commands on stdin: `PAUSE`, `RESUME`, `RESET`, `SAVE_STATE`, `LOAD_STATE`, `TOGGLE_TURBO`, `TURBO_SPEED <factor>`, `TURBO_MUTE_AUDIO 0|1`, `FULLSCREEN`, `QUIT`.
- Battery saves and complete save states are stored under the user's PeaceEmu data directory in `saves/gb`, namespaced by ROM fingerprint. Battery data is flushed atomically on exit/reset and periodically during play.
- MBC5 rumble state changes are forwarded as `EVENT|RUMBLE|ON` / `EVENT|RUMBLE|OFF` host events.
- `--help` and `--version` are supported.

The `gba` model presents the 160 × 144 GB image centered in the GBA's 240 × 160 LCD area, with the DMG/CGB hardware feature set selected from the cartridge header. In GBA DMG compatibility mode, the HLE startup seeds a neutral CGB compatibility palette in palette RAM while keeping the CGB palette registers inaccessible to the game; this is a fallback, not the title-specific palette table produced by Nintendo's internal boot ROM. Supplying `--bios <path>` executes a user-provided 16 KiB GBA BIOS until its CGB-mode handoff request; the host transfers the already-parsed GB cartridge and its mapper/RAM state into the SM83-owned bus. The internal AGB CGB system-ROM phase and electrical bus timing are still approximated by model-specific post-BIOS initialization. Without `--bios`, the host retains the skip-BIOS path. The GBA's ARM7TDMI application mode remains a separate core.

This is a playable integration layer, not a claim of full game compatibility. Timing and compatibility acceptance still depends on the external hardware test ROM suites listed in the roadmap.

The installed PeaceEmu console module uses the same GB host automatically when the selected ROM has a `.gb` or `.gbc` extension. It defaults to GBA legacy compatibility mode and retains the GBA module's existing installation/update path; no separate GB module download is required. The unified executable is built with:

```sh
cargo build --release --manifest-path PeaceEmu-GB/desktop/Cargo.toml --bin peaceemu-gba-desktop
```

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
- Two machines can exchange an externally-clocked serial byte by configuring both serial ports for external clock and calling `clock_link_edge(&mut peer)` for each cable edge. `take_serial_output_byte()` retrieves the last completed outgoing byte from the internal-clock serial port, enabling serial-driven diagnostics and test ROMs.

Battery images use a versioned format. Current images include a ROM fingerprint so a save from a different game with the same mapper and RAM size is rejected; legacy version-1 images remain importable.

## Throughput benchmark

Run a release-mode synthetic workload with the PPU and APU active:

```sh
cargo run --release --manifest-path PeaceEmu-GB/gb/Cargo.toml --example throughput
```

This reports a synthetic instruction-loop throughput ratio; it is not a substitute for testing commercial ROMs or measuring the host-integrated frontend.

## External Mooneye acceptance suite

The repository does not redistribute third-party test ROMs. Clone/build the Mooneye test ROMs separately, then point the runner at the directory containing the resulting `.gb` / `.gbc` files:

```sh
cargo run --release --manifest-path PeaceEmu-GB/gb/Cargo.toml --example mooneye_suite -- <rom-directory> [instruction-budget] [--model auto|dmg|cgb|cgb-compat|gba] [--boot-rom <path>]
```

The runner searches subdirectories recursively without following directory symlinks, and uses the Mooneye success signature in CPU registers B/C/D/E/H/L (3/5/8/13/21/34). The default budget is 10 million instructions per ROM. Use `--model` to run a model-specific subset against a forced hardware profile; `--boot-rom` supplies a legally obtained 256-byte DMG or 2304-byte CGB boot ROM for tests that exercise the real startup path. GBA legacy mode rejects this option because its startup path uses the AGB BIOS/internal CGB system-ROM sequence instead. Timeouts report the final PC, CPU registers and captured serial diagnostics; a timeout is always a failure, never a pass.

## Blargg serial-output test runner

For Blargg-style test ROMs that print `Passed` or `Failed` over the Game Boy serial port, use:

```sh
cargo run --release --manifest-path PeaceEmu-GB/gb/Cargo.toml --example blargg_suite -- <rom-directory> [instruction-budget] [--model auto|dmg|cgb|cgb-compat|gba] [--boot-rom <path>]
```

The runner recursively scans the supplied directory without following directory symlinks, captures transmitted serial bytes, and reports PASS, FAIL or TIMEOUT per ROM. Its default budget is 10 million CPU instructions. Use `--model` for model-specific validation and `--boot-rom` with a legally obtained DMG/CGB boot ROM when the test requires startup execution; GBA legacy mode rejects this option because it uses the AGB BIOS/internal CGB system-ROM startup sequence. It does not download or redistribute test ROMs; provide a legally obtained test set. This runner complements, rather than replaces, the Mooneye register-signature runner.

## Current limitations

This is an actively developed core, not yet a compatibility-complete emulator. See [GB_CORE_ROADMAP.md](../../GB_CORE_ROADMAP.md) for the remaining work: boot ROM conformance tests, exact PPU bus arbitration and sub-dot fetch phases (line-boundary mode/STAT and the LY=153 dot-4 coincidence edge are modeled), CGB HDMA arbitration edge cases, APU quirks, additional cartridge controllers, public test-ROM suites and PeaceEmu host integration. No full-speed or game-compatibility claim is made until those are measured.
