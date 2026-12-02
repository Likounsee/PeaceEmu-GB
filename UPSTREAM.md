# RustBoyAdvance-NG import: source and scope

## Source

- Project: https://github.com/michelhe/rustboyadvance-ng
- Imported reference: `master`
- Exact commit: `1d7ff23a6adb42d803ebd393c3d27d94e4fea15e`
- License: MIT
- Upstream copyright: Copyright (c) 2019 Michel Heily
- Preserved license text: [LICENSE-RUSTBOYADVANCE-NG](LICENSE-RUSTBOYADVANCE-NG)

The upstream code remains attributed to its original author. PeaceEmu-GB does not claim authorship of this implementation and does not imply any partnership, endorsement, or sponsorship by the upstream author or project.

## Retained code

- `PeaceEmu-GB/core/`: GBA core, memory, cartridges, save hardware, DMA, GPU/PPU, audio, timing, debugger, and GDB support.
- `PeaceEmu-GB/arm7tdmi/`: ARM7TDMI CPU core and ARM/Thumb instruction implementations.
- `PeaceEmu-GB/utils/`: shared utilities.

The source files in these three crates form the emulation backend. They are retained as the upstream implementation rather than replaced with a new implementation without a technical reason.

## Excluded components

- SDL2 and minifb frontends.
- WebAssembly frontend.
- Libretro frontend.
- Terminal frontend.
- Android/JNI application and Android Studio project.
- FPS demonstration and standalone desktop applications.
- Screenshots, icons, and frontend-specific graphical assets.
- External submodules and platform-specific controller databases.
- Upstream BIOS and binary ROM files, including benchmark files.
- Fixtures from the `external/gba-tests` submodule, whose redistribution rights are not established here.

These components are either unnecessary for integrating the backend into GhostEngine or have redistribution rights that have not been verified.

## Changes made for this repository

- The `core`, `arm7tdmi`, and `utils` crates are members of a workspace declared by the root `Cargo.toml`.
- Each crate's own manifest remains in its respective directory.
- The Criterion benchmark target that depended on removed benchmark ROMs was removed.
- Examples and dependencies used only by excluded frontends/examples were removed.
- The `gba_tests` module that depends on `external/gba-tests` is not enabled; available internal unit tests remain in place.
- Cargo build configuration and the lockfile are located at the repository root.

The import itself does not claim any intentional functional changes to the CPU, memory, GPU/PPU, audio, cartridges, or timing. Any future functional modifications will be documented separately.

## Target frontend

GhostEngine handles final display presentation. The core GPU/PPU remains because it emulates the GBA video hardware and produces the required frame data. The upstream frontends are not included.

## Licensing

The upstream MIT license is preserved at [LICENSE-RUSTBOYADVANCE-NG](LICENSE-RUSTBOYADVANCE-NG). It does not automatically grant rights to BIOS files, ROMs, assets, or dependencies distributed under separate terms. Dependency license auditing remains a separate task.
