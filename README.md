# PeaceEmu-GB

**A Game Boy Advance emulator backend for PeaceEmu, based on RustBoyAdvance-NG.**

PeaceEmu-GB uses [RustBoyAdvance-NG](https://github.com/michelhe/rustboyadvance-ng) as its emulation foundation. The former experimental GBA core has been retired; this repository now keeps the upstream-derived implementation isolated in [`PeaceEmu-GB/`](PeaceEmu-GB/).

## Repository layout

- [`PeaceEmu-GB/`](PeaceEmu-GB/) — Rust workspace containing the GBA core, ARM7TDMI CPU and shared utilities.
- [`.github/workflows/`](.github/workflows/) — GitHub Actions build and test automation.
- [`LICENSE`](LICENSE) — license for original PeaceEmu project material.
- [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) — third-party attribution and licensing notes.

## Build and test

Requirements: Rust 1.88 or newer (stable toolchain; Edition 2024).

From the repository root:

```sh
cd PeaceEmu-GB
cargo check --workspace --locked
cargo test --workspace --locked
cargo check -p rustboyadvance-core --features debugger --locked
```

The same checks run automatically through GitHub Actions on pushes and pull requests.

## Frontend boundary

[GhostEngine](https://github.com/Likounsee) is the intended production frontend. This repository provides the emulation backend; it does not include upstream SDL2, WASM, Libretro, terminal or Android/JNI applications. A PeaceEmu-owned adapter/API will form the integration boundary with GhostEngine.

The core's internal GBA video hardware emulation is retained. It models the console's PPU and produces emulated frame data; it is not a desktop frontend or a replacement for GhostEngine's presentation layer.

## Upstream and licensing

The imported RustBoyAdvance-NG revision, exact source scope, exclusions and local changes are recorded in [`PeaceEmu-GB/UPSTREAM.md`](PeaceEmu-GB/UPSTREAM.md). Its MIT license is kept beside the imported source at [`PeaceEmu-GB/LICENSE`](PeaceEmu-GB/LICENSE).

The root [`LICENSE`](LICENSE) applies to original PeaceEmu project material. It does not replace third-party licenses or claim ownership of upstream code. See [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) and review dependency licenses independently. No commercial ROMs, proprietary BIOS images or unverified binary assets are bundled.
