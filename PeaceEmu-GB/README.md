# PCMUGB — RustBoyAdvance-NG core

This directory contains the upstream RustBoyAdvance-NG Game Boy Advance emulator core integrated into PeaceEmu-GB.

## Upstream source

- Repository: https://github.com/michelhe/rustboyadvance-ng
- Imported revision: `1d7ff23a6adb42d803ebd393c3d27d94e4fea15e`
- License: MIT
- Copyright: Copyright (c) 2019 Michel Heily

See [UPSTREAM.md](UPSTREAM.md) for the import scope, attribution and intentional exclusions.

## Layout

- `core/`: GBA machine, memory map, cartridge, BIOS interface, video, audio, DMA, timers, interrupts and debugger support.
- `arm7tdmi/`: ARM7TDMI CPU core and ARM/Thumb instruction execution.
- `utils/`: shared upstream utility crate.
- `Cargo.toml`: reduced workspace containing only the three crates required for the emulator backend.

## Build

From this directory:

```sh
cargo check --workspace
cargo test --workspace
```

The workspace requires Rust 1.88 or newer and Edition 2024, as specified by the upstream crates.

## Integration boundary

This is the emulator backend. It does not include upstream SDL2, WASM, Libretro, terminal or Android/JNI frontends. GhostEngine is the intended host frontend and will integrate through a PeaceEmu-owned adapter/API outside this upstream source snapshot.

No commercial ROM, proprietary Nintendo BIOS, screenshot, artwork or unverified binary asset is bundled here.
