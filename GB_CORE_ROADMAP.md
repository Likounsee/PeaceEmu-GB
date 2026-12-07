# Game Boy family core — implementation plan

The `PeaceEmu-GB/gb` crate is the single shared machine family for DMG, CGB and CGB monochrome compatibility mode. It is intentionally separate from the ARM7TDMI GBA core: GBA backwards compatibility switches to GB-compatible hardware and cannot be implemented by running GB ROMs on the GBA CPU.

## Implemented foundation

- Cartridge header parsing, CGB capability detection and DMG/CGB/CGB-compatibility selection; CGB-only ROMs are rejected on forced DMG hardware.
- ROM-only, MBC1, MBC2, MBC3 and MBC5 banking, including MBC5 rumble bank semantics.
- Cartridge RAM banking, MBC2 512 × 4-bit RAM, battery metadata and versioned persistent-data import/export; version-2 battery images are bound to the exact ROM fingerprint (legacy version-1 images remain readable).
- MBC3 RTC advances in O(1) from master-clock cycles (including very large cycle batches), supports halt/day overflow/carry, and persists with battery data.
- Central 16-bit memory decoder, echo RAM, HRAM/OAM, CGB VRAM/WRAM banks and CGB palette RAM/auto-increment.
- SM83 decoder for all 256 base opcodes and all 256 CB-prefixed opcodes; illegal opcodes are reported, with register/ALU/stack/interrupt/EI-delay/HALT-bug/STOP behavior and machine-cycle accounting.
- DIV/TIMA/TMA/TAC timer with falling-edge clocking, overflow reload delay and timer interrupt.
- Scanline PPU foundation: 456 dots/line, 154 lines/frame, mode/STAT/LY/LYC including the line-153 readback quirk, VBlank interrupt, tile backgrounds, window, 8×8/8×16 sprites, DMG palettes, CGB RGB555 palettes and BG/OBJ priority handling.
- OAM DMA copy and 640 T-cycle CPU stall; CPU VRAM/OAM restrictions during PPU modes.
- CGB GDMA and HBlank DMA block transfers (1–128 blocks), source/destination register progression, cancellation and CPU stall timing.
- DMG/CGB boot ROM overlay mapping, FF50 one-way unmapping and a user-supplied boot ROM startup path.
- Four-channel APU foundation (square 1 + sweep, square 2, wave, noise), frame sequencer, register/DAC/length/envelope handling, fixed-capacity 44.1 kHz stereo sample queue.
- Active-low joypad matrix and edge-triggered interrupt.
- Serial shift register, internal/external clock modes, CGB fast serial mode and a manual two-machine link-edge API.
- CGB KEY1 speed switching through STOP, with PPU/RTC master-dot scheduling.
- Integrated `GameBoy` machine coordinating CPU, timer, PPU, APU, serial, joypad, cartridge RTC and persistence.
- Playable standalone GhostEngine GB/GBC desktop host with ROM/model/boot-ROM selection, eight-button input, frame presentation, SDL2 stereo audio, pause/resume/reset, turbo, fullscreen, battery persistence and complete save-state commands.
- Host frame pacing uses master LCD dots so LCD-off games and CGB double-speed transitions do not distort emulated time.
- Versioned complete-machine save states using bounded binary decoding, ROM/hardware-mode checks and post-decode memory/device invariant validation.
- GitHub Actions workflow runs the GB-core test suite. GitHub Actions validated **83 tests with 0 failures** at commit `cee4693` (2026-12-07). Ubuntu and Windows both passed all **83 tests**, built the actual Release GhostEngine GB/GBC desktop executable and passed its `--help` startup smoke test. The synthetic Release benchmark measured **16.14× on Ubuntu** and **8.95× on Windows** for 120 frames; these are runner-specific synthetic results, not game-ROM compatibility or end-user performance. macOS validation remains pending.

## Remaining work before calling the emulator complete

1. **CPU correctness**: validate instruction flags, bus timing, interrupt edge cases and undocumented hardware behavior against Mooneye, blargg and SameSuite ROMs. The decoder covers the opcode space, but instruction-level machine-cycle accounting is not yet a fully bus-cycle-accurate CPU.
2. **Boot ROM validation**: validate real DMG/CGB boot sequences and every model-specific post-boot register/IO side effect. Boot ROM overlay mapping and FF50 unmapping are implemented; actual Nintendo boot ROM conformance remains unverified.
3. **PPU fidelity**: replace the scanline renderer with a FIFO/pixel-fetch pipeline; current mode-3 duration is an approximation, not cycle-accurate. Implement window/sprite fetch stalls, OAM corruption, LCD startup/shutdown quirks, LY=153 behavior and CGB compatibility edge cases.
4. **CGB DMA fidelity**: validate GDMA/HDMA (FF51–FF55) timing, LCD-off behavior, cancellation edge cases and bus arbitration against hardware tests.
5. **APU fidelity**: validate channel timing, sweep/envelope edge cases, wave RAM access rules, DAC behavior, high-pass filtering and frame sequencer timing against reference tests.
6. **Cartridges**: add remaining mapper families and peripherals (e.g. MMM01, MBC6, MBC7, HuC1/HuC3, camera/EEPROM devices) where supported ROM requirements justify them; add RTC wall-clock synchronization policy and robust persistence migration.
7. **Host integration**: connect ROM loading, input, framebuffer, audio queue, rumble, battery files and complete save-state APIs to PeaceEmu's module protocol.
8. **Acceptance testing**: run the complete public test-ROM suites, per-game smoke tests, frame/audio regression tests and release benchmarks on Windows/Linux/macOS.

## Performance targets

- No heap allocation in CPU instruction, PPU dot, timer or audio sample hot paths.
- Fixed-size buffers and integer cycle accounting.
- Fast mapper/address dispatch without locks in the emulation thread.
- Release/LTO benchmark against 1× real-time at 59.7275 Hz on supported targets.
- Turbo mode must run unthrottled and audio must not block emulation.

“Full speed” is a measured acceptance criterion, not a claim made before reference-suite validation and host integration exist.
