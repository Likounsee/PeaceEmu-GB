# PeaceEmu-GB

**Game Boy Advance emulation backend for PeaceEmu and GhostEngine.**

This project is based on [RustBoyAdvance-NG](https://github.com/michelhe/rustboyadvance-ng), imported from commit `1d7ff23a6adb42d803ebd393c3d27d94e4fea15e`. The upstream emulator core is the technical foundation of this backend; this is not an independent rewrite.

## Repository layout

- `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`: root Rust workspace and build configuration.
- `PeaceEmu-GB/core/`: GBA system core, cartridges, memory, DMA, GPU/PPU, audio, scheduling, and debugger.
- `PeaceEmu-GB/arm7tdmi/`: ARM7TDMI CPU, ARM/Thumb instructions, registers, and memory interface.
- `PeaceEmu-GB/utils/`: shared utilities.
- `PeaceEmu-GB/desktop/`: PeaceEmu desktop host using GhostEngine for the window/presentation/input lifecycle and SDL2 for host audio.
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

- The upstream SDL2/minifb frontends and their original window/rendering loops.
- WebAssembly frontend.
- Libretro integration.
- Terminal frontend.
- Android/JNI application and Android Studio project.
- FPS demonstration and standalone desktop applications.
- Screenshots, icons, and application-specific graphical assets.
- External submodules and frontend-specific controller databases.
- BIOS and binary ROM files shipped with the upstream repository, including benchmark ROMs.
- External GBA test fixtures provided through the `external/gba-tests` submodule.

Examples and dependencies used only by the excluded upstream applications were also removed, as was the former Criterion benchmark target that depended on the removed ROMs. The `gba_tests` module, which depends on those external fixtures, is not enabled. Unit tests already present in the source code were retained. The separate ROM-driven core performance example uses only caller-supplied ROM and BIOS files; it does not bundle test content.

See [UPSTREAM.md](UPSTREAM.md) for the import details. No commercial ROMs or proprietary BIOS images are distributed.

## Build and test

Requirements: stable Rust (Rust 1.88 or newer).

Run from the repository root:

```sh
cargo check --workspace
cargo test --workspace
cargo check -p rustboyadvance-core --features debugger
cargo check --manifest-path PeaceEmu-GB/desktop/Cargo.toml
cargo test --manifest-path PeaceEmu-GB/desktop/Cargo.toml
```

GitHub Actions runs the workspace and GBA-module checks automatically.

### Run the GhostEngine desktop host

The desktop host requires a user-supplied GBA ROM and a legally obtained 16 KiB GBA BIOS. From the repository root:

```sh
cargo run --release --manifest-path PeaceEmu-GB/desktop/Cargo.toml -- path/to/game.gba --bios path/to/bios.bin
```

Optional controller mapping uses ten comma-separated virtual-key codes in this order: A, B, Select, Start, Right, Left, Up, Down, R, L. Defaults are Z, X, Space, Enter, arrow keys, S and A. The host uses GhostEngine for window presentation and input/fullscreen events; SDL2 provides audio output, with silent fallback if no audio device is available.

### Save-state safety and compatibility

Desktop save states are stored separately per ROM content fingerprint, so two ROMs with the same filename do not overwrite each other's states. New state files are written through a same-directory temporary file and atomically replaced, including the Windows replacement path. Desktop file reads are capped at 16 MiB before bytes reach the core decoder, preventing unbounded allocation from oversized local state files.

New snapshots do not embed host cartridge-save paths. Restoring a state rebinds cartridge persistence to the currently loaded ROM's active .sav file, rather than trusting a path contained in the state. Legacy state-file locations are used only when no ROM-specific state exists, and older serialized core layouts remain supported.

## Measuring GBA core performance

A ROM-driven benchmark is available without bundling copyrighted games or BIOS files. It runs the CPU, memory, timers, PPU and APU for a fixed number of frames, using a null host-audio device and no window. It does not create or modify a cartridge `.sav` file.

From the repository root, provide a ROM and a legally obtained 16 KiB GBA BIOS:

```sh
cargo run --release -p rustboyadvance-core --example gba-perf -- path/to/game.gba path/to/bios.bin 600 120
```

The final two arguments are the measured frame count and warm-up frame count (both optional; defaults are 600 and 120). The reported real-time factor compares measured core FPS with the nominal 59.7275 Hz GBA frame rate: `1.00x` means the core keeps up with native speed. This is a core-only measurement; GhostEngine presentation and physical audio-device overhead are excluded. Compare runs using the same ROM, BIOS, build profile and machine conditions.

## GhostEngine integration

A first GhostEngine host is implemented in `PeaceEmu-GB/desktop/`. It drives the GBA core, forwards input, presents the 240×160 framebuffer, coordinates frame pacing and fullscreen through GhostEngine, and connects the core's audio stream to an SDL2 host device. This is a functional integration boundary, not yet proof of release readiness or full integration into the parent PeaceEmu application. Remaining work includes broader game compatibility validation, host lifecycle stress testing, packaging, and end-to-end testing with real ROMs and BIOS files supplied by the user.

## Licensing

The original PeaceEmu project material is covered by the root [LICENSE](LICENSE). The imported RustBoyAdvance-NG code remains attributed to its original author and is covered by the upstream MIT license in [LICENSE-RUSTBOYADVANCE-NG](LICENSE-RUSTBOYADVANCE-NG). These are separate licenses for separate parts of the repository. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party attribution and dependency-license notes.
