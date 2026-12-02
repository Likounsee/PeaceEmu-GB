# PeaceEmu-GB — RustBoyAdvance-NG backend

This directory contains the RustBoyAdvance-NG Game Boy Advance emulator core imported as the emulation backend for PeaceEmu-GB.

## Upstream source

- Repository: https://github.com/michelhe/rustboyadvance-ng
- Imported revision: `1d7ff23a6adb42d803ebd393c3d27d94e4fea15e`
- License: MIT
- Copyright: Copyright (c) 2019 Michel Heily

See [UPSTREAM.md](UPSTREAM.md) for the import scope, attribution, exclusions and local integration changes. The upstream MIT license is preserved in [LICENSE](LICENSE).

## Workspace layout

- `core/`: GBA machine, memory map, cartridge and backup devices, BIOS interface, video hardware, audio, DMA, timers, interrupts and debugger support.
- `arm7tdmi/`: ARM7TDMI CPU core and ARM/Thumb instruction execution.
- `utils/`: shared upstream utility crate.
- `Cargo.toml` / `Cargo.lock`: reduced workspace and pinned dependency resolution.
- `rust-toolchain.toml`: stable Rust toolchain selection.

## Build and test

Requirements: Rust 1.88 or newer, Edition 2024.

Run from this directory:

```sh
cargo check --workspace --locked
cargo test --workspace --locked
cargo check -p rustboyadvance-core --features debugger --locked
```

These commands are also run by the repository's GitHub Actions workflow.

## Integration boundary

This is the emulator backend, not a standalone user-facing application. It excludes upstream SDL2, WASM, Libretro, terminal and Android/JNI frontends. GhostEngine is the intended host frontend; a PeaceEmu-owned adapter/API will connect the two without importing upstream presentation layers.

The GBA GPU/PPU implementation is retained because it emulates the console's video hardware and generates frame data required by games. GhostEngine remains responsible for final presentation.

No commercial ROM, proprietary Nintendo BIOS, screenshot, artwork or unverified binary asset is bundled here.
