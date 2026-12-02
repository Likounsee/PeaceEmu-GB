# Upstream source and attribution

PeaceEmu-GB incorporates source code from **RustBoyAdvance-NG**.

- Upstream: https://github.com/michelhe/rustboyadvance-ng
- Imported ref: `master`
- Imported commit: `1d7ff23a6adb42d803ebd393c3d27d94e4fea15e`
- Upstream license: MIT
- Copyright: Copyright (c) 2019 Michel Heily
- License text: [LICENSE](LICENSE)

The upstream MIT permission notice is preserved in this directory. The imported source remains attributed to its original author; PeaceEmu-GB does not claim authorship of that upstream implementation.

## Imported components

- `core/`
- `arm7tdmi/`
- `utils/`
- Workspace lockfile and relevant build metadata

## Deliberate exclusions

The following upstream content is not included because it is not part of the GhostEngine-hosted backend:

- SDL2, minifb, WASM, Libretro, terminal and Android/JNI frontends.
- Android Studio project and platform application assets.
- FPS demo application.
- Upstream screenshots and application icons.
- Bundled BIOS and ROM binaries, including benchmark fixtures.
- Git submodules and external platform-specific controller databases.

The `core/src/gba_tests.rs` integration test module is not included in this import because it uses ROM files from the `external/gba-tests` submodule. The individual ROM assets require a separate redistribution-rights review. The emulator's in-source unit tests remain part of the imported source.

## Local integration adjustments

- The workspace manifest lists only `core`, `arm7tdmi` and `utils`.
- The Criterion benchmark target and its ROM-dependent fixtures were removed from the core manifest.
- The ARM7TDMI example-only `simple_logger` development dependency was removed with the examples.
- No changes were made to the upstream CPU, memory, GPU, audio, cartridge or timing implementation as part of this import.

The MIT license applies to the upstream code, not automatically to separately licensed third-party assets or dependencies. Dependency licensing remains subject to a separate audit.
