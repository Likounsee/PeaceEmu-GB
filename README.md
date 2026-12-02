# PeaceEmu-GB

**PeaceEmu's Game Boy Advance emulator, rebuilt on RustBoyAdvance-NG.**

PeaceEmu-GB is changing its technical foundation. The previous experimental GBA core is being retired and will not be continued as the emulator's implementation base.

## New foundation

The project will use [RustBoyAdvance-NG](https://github.com/michelhe/rustboyadvance-ng) as its upstream technical foundation. Its code is published under the MIT License. This permits reuse, modification and redistribution when the required copyright and license notices are preserved.

We are not claiming authorship of the upstream emulator. PeaceEmu-GB will be a maintained integration and improvement of that codebase, with clear attribution and a record of upstream-derived components.

**Migration status:** this repository has been cleaned to establish the new direction. The upstream emulator code has not yet been imported into this clean baseline.

## Project approach

- Start from the upstream implementation instead of maintaining the previous experimental core.
- Prefer complete, coherent upstream subsystems over parallel reimplementations.
- Keep the CPU (ARM7TDMI), memory bus, cartridge and backup devices, DMA, timers, interrupts, video, audio and BIOS-related code as the foundation.
- Improve upstream code where measurable correctness, compatibility, performance, safety or maintainability issues are found.
- Preserve upstream copyright notices and the applicable license files for every reused component.
- Audit dependencies and all non-code assets separately before redistribution.

## Frontend and integration

[GhostEngine](https://github.com/Likounsee) is the intended production frontend.

PeaceEmu-GB will expose a clean emulator/backend API for GhostEngine. Upstream frontends and platform-specific UI layers are not part of the target integration:

- SDL2 desktop frontend
- WASM frontend
- Libretro frontend
- terminal frontend
- Android/JNI frontend
- standalone demo runners and unrelated presentation code

The emulator core must remain independent of GhostEngine's rendering and UI implementation.

## Licensing and third-party material

- The PeaceEmu project license remains in [LICENSE](LICENSE).
- The RustBoyAdvance-NG MIT notice is preserved in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). When upstream code is copied or adapted, its copyright and license notice must accompany the reused code or substantial portions.
- The upstream repository's MIT license does **not** automatically grant rights to third-party BIOS images, commercial ROMs, screenshots, artwork, binaries or other separately licensed material.
- Dependencies and vendored components must be audited independently. No unverified BIOS, ROM or asset will be bundled.

## Development priorities

1. Import the upstream core and ARM7TDMI implementation as a coherent, traceable baseline.
2. Remove frontend-only dependencies and isolate the backend API.
3. Build and test the imported baseline on the selected Rust toolchain.
4. Establish regression tests and compare behavior against upstream.
5. Integrate GhostEngine through the backend API.
6. Improve hardware accuracy, compatibility, performance and diagnostics without regressing upstream behavior.

The Rust edition and minimum supported Rust version will follow the requirements of the selected upstream revision. The project is not constrained to its former Rust 1.78 / Edition 2021 setup.

## Upstream

- Repository: https://github.com/michelhe/rustboyadvance-ng
- License: MIT
- Upstream copyright: Copyright (c) 2019 Michel Heily

This project is not an official upstream project and does not imply endorsement or partnership with the upstream author.
