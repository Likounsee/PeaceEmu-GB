# PeaceEmu-GB

**Game Boy, Game Boy Color, GBA legacy-compatibility and Game Boy Advance emulation backend for PeaceEmu and GhostEngine.**

This project is based on [RustBoyAdvance-NG](https://github.com/michelhe/rustboyadvance-ng), imported from commit `1d7ff23a6adb42d803ebd393c3d27d94e4fea15e`. The upstream emulator core is the technical foundation of this backend; this is not an independent rewrite.

## Repository layout

- `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`: root Rust workspace and build configuration.
- `PeaceEmu-GB/core/`: upstream-derived GBA system core, cartridges, memory, DMA, GPU/PPU, audio, scheduling, and debugger.
- `PeaceEmu-GB/gb/`: separate Rust DMG/CGB machine core, including SM83 CPU, cartridge mappers, PPU, APU, timer, DMA, joypad, serial and save-state support.
- `PeaceEmu-GB/desktop/src/gb_host.rs`: shared GhostEngine GB/GBC host, used by both the standalone GB executable and the unified installable console module.
- `PeaceEmu-GB/arm7tdmi/`: ARM7TDMI CPU, ARM/Thumb instructions, registers, and memory interface.
- `PeaceEmu-GB/utils/`: shared utilities.
- `.github/workflows/`: automated builds and tests.
- `LICENSE`: license for original PeaceEmu project material.
- `LICENSE-RUSTBOYADVANCE-NG`: the original MIT license for the imported RustBoyAdvance-NG code.
- `UPSTREAM.md` and `THIRD_PARTY_NOTICES.md`: source provenance, import scope, and attributions.

Each crate keeps its own `Cargo.toml` because those manifests define that crate's dependencies and build features. Only the workspace manifest is located at the repository root.

## What was imported

The following emulation components were retained from RustBoyAdvance-NG:

- **ARM7TDMI**: ARM and Thumb instruction execution, registers, exceptions, and memory bus.
- **GBA core**: machine state, memory, cartridges, EEPROM/Flash saves, RTC, and DMA.
- **GPU/PPU**: video hardware emulation, display registers, bitmap/tile modes, layer composition, and frame data generation.
- **Audio and timing**: audio emulation components and cycle/event scheduling.
- **Debugger and GDB**: debugging infrastructure included in the upstream core.
- **Utilities**: shared support code used by the crates.

The internal GPU/PPU is required to emulate the console's video hardware. It remains part of the backend even though **GhostEngine is responsible for final graphical presentation**. The upstream graphical frontends are therefore not needed.

Cartridge save files (`.sav`) are created only when the ROM is detected or configured to use SRAM, Flash, or EEPROM. Games without cartridge save memory do not produce external save files. The explicit `none` save type disables cartridge save memory even when a game override exists.

## What was excluded

The following upstream components were intentionally left out because they do not belong in the backend embedded in PeaceEmu:

- SDL2 and minifb frontends.
- WebAssembly frontend.
- Libretro integration.
- Terminal frontend.
- Android/JNI application and Android Studio project.
- FPS demonstration and standalone desktop applications.
- Screenshots, icons, and application-specific graphical assets.
- External submodules and frontend-specific controller databases.
- BIOS and binary ROM files shipped with the upstream repository, including benchmark ROMs.
- External GBA test fixtures provided through the `external/gba-tests` submodule.

Examples and dependencies used only by those excluded applications were also removed, as was the former Criterion benchmark target that depended on the removed ROMs. The `gba_tests` module, which depends on those external fixtures, is not enabled. Unit tests already present in the source code were retained. The separate ROM-driven core performance example uses only caller-supplied ROM and BIOS files; it does not bundle test content.

See [UPSTREAM.md](UPSTREAM.md) for the import details. No commercial ROMs or proprietary BIOS images are distributed.

## Game Boy / Game Boy Color

The shared DMG/CGB implementation is an independent core. The installable `peaceemu-gba-desktop` executable now dispatches `.gba` ROMs to the ARM7TDMI core and `.gb` / `.gbc` ROMs to the GB-family core. GB/GBC games launched through the GBA module default to GBA legacy compatibility mode: the cartridge header selects DMG-compatible or CGB-capable behavior and the 160 × 144 image is centered in the 240 × 160 GBA LCD viewport. The GBA BIOS startup/handoff and BIOS splash are not executed yet; GB/GBC games start directly at the cartridge entry point.

Launch a GB or GBC ROM in the GhostEngine desktop host:

```sh
cargo run --release --manifest-path PeaceEmu-GB/desktop/Cargo.toml --bin peaceemu-gb-desktop -- path/to/game.gb
```

Optional arguments include `--model auto|dmg|cgb|gba` and `--boot-rom <path>` for a user-supplied legal DMG/CGB boot ROM. The boot-ROM option is not available in GBA legacy mode. See [the GB/GBC core guide](PeaceEmu-GB/gb/README.md) for controls, persistence and host commands.

## Build and test

Requirements: stable Rust (Rust 1.88 or newer).

Run from the repository root:

```sh
cargo check --workspace
cargo test --workspace
cargo check -p rustboyadvance-core --features debugger
cargo test --manifest-path PeaceEmu-GB/gb/Cargo.toml --all-targets
cargo check --manifest-path PeaceEmu-GB/desktop/Cargo.toml --bin peaceemu-gb-desktop
```

GitHub Actions runs these checks automatically.

## Measuring GBA core performance

A ROM-driven benchmark is available without bundling copyrighted games or BIOS files. It runs the CPU, memory, timers, PPU and APU for a fixed number of frames, using a null host-audio device and no window. It does not create or modify a cartridge `.sav` file.

From the repository root, provide a ROM and a legally obtained 16 KiB GBA BIOS:

```sh
cargo run --release -p rustboyadvance-core --example gba-perf -- path/to/game.gba path/to/bios.bin 600 120
```

The final two arguments are the measured frame count and warm-up frame count (both optional; defaults are 600 and 120). The reported real-time factor compares measured core FPS with the nominal 59.7275 Hz GBA frame rate: `1.00x` means the core keeps up with native speed. This is a core-only measurement; GhostEngine presentation and physical audio-device overhead are excluded. Compare runs using the same ROM, BIOS, build profile and machine conditions.

## GhostEngine integration

GhostEngine is the intended production frontend. The GBA backend and the separate GB/GBC core both expose machine execution, input, video, audio and persistence APIs. The installable `peaceemu-gba-desktop` executable dispatches by ROM extension, so the existing PeaceEmu module manager can launch GBA, GB and GBC games through one installation. GB/GBC launches default to the GBA legacy hardware profile and start directly at the cartridge entry point; executing the GBA BIOS startup/handoff and reproducing its title-specific palette selection remain follow-up accuracy work. The standalone `peaceemu-gb-desktop` binary remains available for development and direct DMG/CGB selection.

## Licensing

The original PeaceEmu project material is covered by the root [LICENSE](LICENSE). The imported RustBoyAdvance-NG code remains attributed to its original author and is covered by the upstream MIT license in [LICENSE-RUSTBOYADVANCE-NG](LICENSE-RUSTBOYADVANCE-NG). These are separate licenses for separate parts of the repository. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party attribution and dependency-license notes.
