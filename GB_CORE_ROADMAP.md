# Game Boy family core — implementation plan

The `PeaceEmu-GB/gb` crate is the shared machine family for five selectable hardware profiles: native DMG, native CGB, CGB monochrome compatibility, GBA legacy DMG compatibility and GBA legacy CGB compatibility. The desktop host exposes `--model cgb-compat` for explicit monochrome compatibility; automatic selection remains header-driven. It is intentionally separate from the ARM7TDMI GBA core: GBA backwards compatibility switches to GB-family CPU/devices and cannot be implemented by running GB ROMs as ARM code.

## Implemented foundation

- Cartridge header parsing, CGB capability detection and DMG/CGB/CGB-compatibility/GBA-legacy selection; CGB-only ROMs are rejected on forced DMG hardware. GBA legacy mode chooses DMG-compatible or CGB-capable behavior from the ROM header, disables native CGB KEY1 speed switching, and exposes the 240×160 display viewport with the 160×144 GB picture centered.
- Skip-BIOS startup now seeds model-specific SM83 register signatures, DIV phase, JOYP state, STAT/LY, sprite-palette defaults and measured LCD handoff position for all five profiles. GBA legacy mode now models the AGB post-BIOS SM83 register signatures separately from native DMG/CGB startup. The DMG-compatible AGB profile keeps undocumented B/F/H/L values deterministic but does not claim them as verified; the CGB-capable AGB profile uses the documented `AF=1100`, `BC=0100`, `DE=0056`, `HL=000D`, `SP=FFFE`, `PC=0100` signature. The internal AGB CGB system-ROM phase remains HLE/skip-boot, not a real boot-ROM execution. GBA DMG compatibility now seeds the neutral CGB compatibility palette RAM and keeps its CPU-visible palette ports locked; title-specific boot-ROM palettes are not yet reproduced. CGB monochrome compatibility uses CGB CPU signatures with DMG-compatible DE/HL values. The actual DMG/CGB boot ROM can also be supplied externally; its CGB palette registers and full CGB PPU features remain available only while the boot ROM is mapped, then lock at FF50 while the PPU retains the loaded compatibility palettes.
- ROM-only, MBC1, MBC2, MBC3 and MBC5 banking, including MBC5 rumble bank semantics.
- Cartridge RAM banking, MBC2 512 × 4-bit RAM, battery metadata and versioned persistent-data import/export; version-2 battery images are bound to the exact ROM fingerprint (legacy version-1 images remain readable).
- MBC3 RTC advances in O(1) from master-clock cycles (including very large cycle batches), supports halt/day overflow/carry, and persists with battery data.
- Central 16-bit memory decoder, echo RAM, HRAM/OAM, CGB VRAM/WRAM banks and CGB palette RAM/auto-increment.
- SM83 decoder for all 256 base opcodes and all 256 CB-prefixed opcodes; illegal opcodes are reported, with register/ALU/stack/interrupt/EI-delay/HALT-bug/STOP behavior and machine-cycle accounting.
- DIV/TIMA/TMA/TAC timer with falling-edge clocking, overflow reload delay and timer interrupt.
- Scanline PPU foundation: 456 dots/line, 154 lines/frame, mode/STAT/LY/LYC including the line-153 readback quirk, VBlank interrupt, tile backgrounds, window, 8×8/8×16 sprites, DMG palettes, CGB RGB555 palettes and BG/OBJ priority handling. LCDC bit-0 behavior now distinguishes monochrome/compatibility profiles (BG and window disabled) from native CGB/GBA-CGB priority semantics.
- OAM DMA copies one byte every four CPU T-cycles: 640 LCD dots at normal speed and 320 dots at CGB double speed. DMG remains HRAM-only; CGB permits CPU access to the opposite cartridge/WRAM bus for ROM/SRAM-vs-WRAM source pages. VRAM-source combinations remain conservative, CPU interrupt sampling is still deferred for the full transfer, and PPU VRAM/OAM restrictions remain mode-aware.
- CGB GDMA and HBlank DMA block transfers (1–128 blocks), source/destination register progression, cancellation and CPU stall timing.
- DMG/CGB boot ROM overlay mapping, FF50 one-way unmapping and a user-supplied boot ROM startup path.
- Four-channel APU foundation (square 1 + sweep, square 2, wave, noise), frame sequencer, register/DAC/length/envelope handling, fixed-capacity 44.1 kHz stereo sample queue.
- Active-low joypad matrix and edge-triggered interrupt.
- Serial shift register, internal/external clock modes, CGB fast serial mode, a manual two-machine link-edge API and retrieval of completed transmitted bytes for diagnostics/test ROMs.
- CGB KEY1 speed switching through STOP, with PPU/RTC master-dot scheduling.
- Integrated `GameBoy` machine coordinating CPU, timer, PPU, APU, serial, joypad, cartridge RTC and persistence.
- Playable standalone GhostEngine GB/GBC desktop host with ROM/model/boot-ROM selection, eight-button input, frame presentation, SDL2 stereo audio, pause/resume/reset, turbo, fullscreen, battery persistence and complete save-state commands.
- Host frame pacing uses master LCD dots so LCD-off games and CGB double-speed transitions do not distort emulated time.
- Versioned complete-machine save states using bounded binary decoding, ROM/hardware-mode checks and post-decode memory/device invariant validation.
- GitHub Actions validates the GB core and standalone GhostEngine desktop host on Linux, Windows and macOS. Commit `6a21b2b` passed **88/88 unit tests on all three platforms**, Release desktop builds, `--help` startup smoke tests and synthetic 120-frame benchmarks. The synthetic throughput measured **11.77× on Linux, 13.79× on macOS and 15.22× on Windows** on those specific CI runners; these are not commercial-game compatibility results or end-user performance guarantees. The subsequent OAM-DMA interrupt fix at `4b36bc2` passed **89/89 tests** plus Release build, startup smoke test and benchmark on Linux and Windows. The exhaustive 8-bit ALU reference test added at `3b0af3e` raises the suite to **90 tests**; its unit-test step has passed on Linux and Windows, while the latest macOS matrix job is still queued. The full desktop build/benchmark matrix for that latest commit is still running.
- External acceptance harnesses are available: Mooneye and Blargg runners both support forced DMG, CGB, CGB-monochrome and GBA-legacy profiles plus user-supplied DMG/CGB boot ROMs. They avoid following symlinked test directories, validate CLI arguments and report detailed failure/timeout diagnostics. The runners compile in CI, but no external ROM corpus has yet been executed against this core.

## Remaining work before calling the emulator complete

1. **CPU correctness**: validate instruction flags, bus timing, interrupt edge cases and undocumented hardware behavior against Mooneye, blargg and SameSuite ROMs. The decoder covers the opcode space, but instruction-level machine-cycle accounting is not yet a fully bus-cycle-accurate CPU.
2. **Boot ROM validation**: validate real DMG/CGB boot sequences and every model-specific post-boot register/IO side effect. Boot ROM overlay mapping and FF50 unmapping are implemented; actual Nintendo boot ROM conformance remains unverified.
3. **PPU fidelity**: replace the scanline renderer with a FIFO/pixel-fetch pipeline; current mode-3 duration is an approximation, not cycle-accurate. Implement window/sprite fetch stalls, OAM corruption, LCD startup/shutdown quirks, LY=153 behavior and CGB compatibility edge cases.
4. **CGB DMA fidelity**: validate GDMA/HDMA (FF51–FF55) timing, LCD-off behavior, cancellation edge cases and bus arbitration against hardware tests.
5. **APU fidelity**: validate channel timing, sweep/envelope edge cases, wave RAM access rules, DAC behavior, high-pass filtering and frame sequencer timing against reference tests.
6. **Cartridges**: add remaining mapper families and peripherals (e.g. MMM01, MBC6, MBC7, HuC1/HuC3, camera/EEPROM devices) where supported ROM requirements justify them; add RTC wall-clock synchronization policy and robust persistence migration.
7. **Host integration**: the installable `peaceemu-gba-desktop` binary dispatches `.gba` to the ARM7TDMI core and `.gb` / `.gbc` to the GB-family core; GB/GBC launches default to the GBA legacy profile. Remaining work includes the full PeaceEmu module protocol and the GBA BIOS-driven GB startup path.
8. **GBA legacy compatibility**: the GBA core now validates externally supplied 16 KiB BIOS images and models the physical GB-cartridge detect input on WAITCNT bit 15. It also preserves DISPCNT bit 3 and exposes a BIOS-gated handoff signal when HALTCNT stops the ARM7TDMI. The combined desktop host can now accept `--model gba --bios <path>` and execute a user-supplied 16 KiB GBA BIOS until that signal is observed. The GB cartridge is parsed before the BIOS phase and its mapper/RAM object is moved into the SM83 bus only after the ARM7TDMI handoff. Still missing: the AGB CGB system-ROM phase, electrical cartridge-bus timing and GBA-specific palette behavior. Without `--bios`, the host retains the existing skip-BIOS startup.
9. **Acceptance testing**: execute real Mooneye and Blargg ROM suites (including model-specific subsets), add SameSuite and per-game smoke tests, capture frame/audio regressions and repeat release benchmarks on Windows/Linux/macOS. Harness presence is not a substitute for passing ROM results.

## Performance targets

- No heap allocation in CPU instruction, PPU dot, timer or audio sample hot paths.
- Fixed-size buffers and integer cycle accounting.
- Fast mapper/address dispatch without locks in the emulation thread.
- Release/LTO benchmark against 1× real-time at 59.7275 Hz on supported targets.
- Turbo mode must run unthrottled and audio must not block emulation.

“Full speed” is a measured acceptance criterion, not a claim made before reference-suite validation and host integration exist.
