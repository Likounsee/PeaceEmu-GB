# Phase 1 — GBA Core Audit

## Scope

This phase audits and hardens the existing Game Boy Advance emulation core. It does not replace the RustBoyAdvance-NG implementation, add a developer-facing public API, or change the frontend architecture.

The core remains an internal component developed for PeaceEmu. Its existing Rust interfaces are maintained only as needed by the emulator.

## Completed hardening on `main`

- Replaced process-global mutable frame overshoot counters with per-instance state and saturating frame-cycle budgeting.
- Reset the per-instance frame phase when restoring a save state.
- Added explicit `BackupType::None`; it disables cartridge backup memory even when a per-game override exists.
- Hardened cartridge save-file I/O: directory creation, file opening, reading, writing and flushing now report errors through logging instead of panicking. The in-memory save remains usable if persistent storage is unavailable.
- Made backup-save cloning avoid flushing stale buffers into a shared save file.
- Added exact SRAM, Flash and EEPROM save-memory snapshots to save states, including persistent-file restoration and legacy save-state decoding.
- Hardened Flash command handling: unknown or invalid command sequences are ignored safely, invalid chip-ID offsets return `0xff`, sector erases are bounds-checked, and bank selection is constrained by physical backing capacity.
- Hardened EEPROM protocol counters and invalid commands; added DMA3 integration coverage for 512-byte and 8-KiB EEPROMs, ROM-size-dependent mapping and DMA transfers that cross into the mapped EEPROM window.
- Added Sound FIFO wraparound, empty/full, reset and corrupted-state tests. FIFO indices and counts are normalized before ring-buffer access.
- Removed unchecked ARM condition-code and ALU opcode decoding. Condition codes use the explicit `ArmCond::Invalid` fallback, while the 4-bit ALU opcode decoder uses a checked conversion; regression tests cover all 16 encodings for both fields.
- Fixed STOP wakeup handling so the run-limit event is restored after a successful keypad wake. The CPU run loop now uses a safe next-event timestamp accessor instead of dereferencing the scheduler queue with `unreachable_unchecked`.
- Added save-state decoder checks that reject trailing bytes while preserving exact legacy-format compatibility.

## Remaining confirmed audit findings

### High priority

1. **Open-bus writes are unfinished.** The 8-, 16- and 32-bit invalid-address write paths in `sysbus.rs` still contain TODOs. The consulted GBATEK material documents open-bus reads and several write restrictions, but does not define a general CPU data-latch update rule for writes to unmapped regions. Do not infer that a write should update the read latch from the read-side description alone. Keep the current no-target/no-mutation behavior until a hardware trace, test ROM, or stronger hardware reference establishes the expected effect. Reference: [GBATEK — Unpredictable Things](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things).
2. **Thumb open-bus reads remain partially modeled.** The reconstruction is now isolated and covered for IWRAM alignment, BIOS/OAM non-aligned fragments, and the duplicated-prefetch regions. The two-slot CPU pipeline still cannot supply `$+6` for 4-byte-aligned BIOS/OAM instructions; IWRAM `OldLO`/`OldHI` can also be overwritten by a preceding data load. GBATEK documents both cases, and mGBA explicitly notes that its BIOS/OAM fallback does not have `$+6` available. Do not synthesize an extra read in `SysBus`: it would add bus timing and possible side effects. A correct fix requires extending the CPU's fetch/data-bus latch model and testing instruction-fetch timing, save states, and DMA interaction together. References: [GBATEK — Reading from Unused Memory](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things), [mGBA memory.c](https://sources.debian.org/src/mgba/0.8.4%2Bdfsg-2/src/gba/memory.c).

   **Pipeline implementation findings:** `Arm7tdmiCore::step` performs the next instruction fetch and shifts the two-entry pipeline *before* executing the current instruction. At the point a Thumb load instruction runs, the CPU has the current `$+2` and `$+4` fragments available, but not a free `$+6` fragment; obtaining it through `SysBus::read_invalid` would require a real timed fetch and could trigger observable bus/peripheral effects. The CPU now has separate `MemoryInterface::fetch_16` and `fetch_32` hooks with backward-compatible defaults, and pipeline refill/advance paths call those hooks while instruction data loads continue through `load_*`. `Arm7tdmiCore` forwards the fetch hooks to its underlying bus. A hardware-aware bus can now observe instruction fetches separately without changing existing `MemoryInterface` implementers. `SysBus` overrides both instruction-fetch hooks and performs the same aligned bus read with the same cycle accounting as the corresponding data load. CPU data reads now update a separate `cpu_data_bus_latch`; `ldr_word` and `ldr_half` report the CPU-visible post-rotation value back to the bus, while byte/halfword reads retain their width-masked values. Instruction fetches do not overwrite this data latch. The IWRAM Thumb reconstruction uses its low/high halfwords for `OldLO`/`OldHI` when a data-read value is available, and otherwise retains the existing `$+2` pipeline fallback. Tests cover latch selection for aligned/non-aligned IWRAM code, read-width masking, rotated word loads, fetch/data timing parity, and keeping fetches out of the data latch. The latch is persisted in the current save-state layout; both the immediately previous layout (with backup-save snapshot) and the older layout (without it) migrate with an empty latch. DMA remains on its existing independent latch: GBATEK says a DMA transfer may theoretically affect `OldLO`/`OldHI`, but does not define a deterministic lane/value rule, so that interaction is deliberately not guessed. It must also define which access widths and alignments update `OldLO`/`OldHI`, account for DMA clobbering, and serialize any new CPU-visible latch state in `SavedCpuState` with legacy save-state compatibility. The compatibility path is nested: `core/src/gba.rs::LegacySaveState` currently embeds `arm7tdmi::SavedCpuState` directly, so extending that CPU struct would also break decoding of older positional save states unless a separate legacy CPU-state shape and explicit migration are introduced. No third pipeline slot or synthetic fetch has been added: the hardware semantics and save-state migration need to be established first.
3. **Memory mirroring is partially validated.** Regression coverage checks EWRAM and IWRAM byte, halfword and word accesses across physical-memory mirror boundaries. GPU tests now cover PALRAM/OAM 1 KiB mirrors, VRAM's 32 KiB upper-aperture mirror, byte-write restrictions, and consistent CPU/debugger VRAM reads. Additional PPU mapping and access-phase tests remain necessary.
4. ~~Scheduler unchecked access needs an invariant audit.~~ **Resolved:** STOP wakeup now restores the run-limit event, and the CPU run loop reads the next timestamp through a safe `Option`-returning accessor.

### Medium priority

5. **Debugger input polling is incomplete.** `GameBoyAdvance::key_poll` is still empty. This is debugger-only and should not block normal gameplay correctness.
6. **CPU breakpoints are not serialized.** Breakpoint persistence across save-state restore needs a deliberate debugger-state policy.
7. **EEPROM tests still contain a file-backed test shortcut.** The SPI read/write test initializes bytes by mutating the internal save buffer directly. A dedicated in-memory fixture would make this cleaner and avoid filesystem coupling.
8. **Hardware-accuracy coverage is incomplete.** DMA, timers, interrupts, audio, PPU and bus behavior still need a broader set of documented hardware tests and legal homebrew/test-ROM fixtures.

## Validation policy

- Do not claim hardware accuracy from successful compilation alone.
- Keep the upstream implementation intact unless a specific defect is demonstrated.
- Add a regression test with every correctness fix where practical.
- Verify formatting, workspace compilation, workspace tests and the optional debugger feature in CI.
- Cross-platform CI and real-game compatibility testing remain separate release requirements.
