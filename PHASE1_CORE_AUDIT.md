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
- Modeled independent DMA source-bus latches for all four channels. Unavailable BIOS/low-memory reads reuse the requesting channel's latch, while unmapped I/O source reads expose the CPU's prefetched instruction value. Coverage includes bus-level behavior, all four independent channel latches exercised through real DMA controller transfers (each channel is initialized with a distinct value and then tested with an unavailable BIOS read), and a complete immediate DMA0 transfer from unmapped I/O to EWRAM with the CPU-prefetched opcode reaching the destination. Save states persist all four latches; the previous shared-latch format migrates by copying its value to all four channels, and older formats initialize them to zero.
- Completed signed CPU data-load latch propagation: `LDRSB` and `LDRSH` now publish the sign-extended CPU-visible result after the underlying byte/halfword read, including the odd-address `LDRSH` byte path. Dedicated ARM/Thumb helper tests cover the resulting latch values.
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

   **Pipeline implementation findings:** `Arm7tdmiCore::step` performs the next instruction fetch and shifts the two-entry pipeline before executing the current instruction. The CPU has distinct `MemoryInterface::fetch_16`/`fetch_32` hooks with backward-compatible defaults, and the pipeline refill/advance paths use them. `SysBus.fetch_16` updates only the open-bus halfword lane selected by address bit A1; `fetch_32` updates both lanes. The new `CpuOpenBusLatch` retains `OldLO` and `OldHI` independently, so each Thumb prefetch replaces only its addressed halfword while the other lane survives. CPU data reads update both lanes with width-masked values, and `ldr_word`/`ldr_half` report the CPU-visible post-rotation result after the aligned bus read. The IWRAM Thumb reconstruction combines the just-fetched `$+4` fragment with the opposite retained lane, falling back to the `$+2` pipeline fragment only when that lane has not yet been initialized. Tests cover lane selection and preservation, real Thumb pipeline refill, data-width masking, rotated word loads, fetch/data timing parity, and save-state round trips. The current save-state format persists both lanes; the previous single-word-latch format migrates by splitting its word into low/high halves, while the two older formats migrate with empty lanes.

   **Upstream evidence boundary:** mGBA issue #1575 links the `openbuster.gba` test ROM and reports that Thumb IWRAM data reads/writes can affect the observed open-bus fragments, while each instruction prefetch replaces only one halfword. The mGBA correction commit `6b94a440` changes the ordering of the two IWRAM Thumb fragments, but explicitly leaves prefetch clobbering unmodeled. GBATEK documents that `LDR` data can replace `OldLO`/`OldHI` and that DMA may theoretically alter them, but does not define a deterministic lane/value rule for CPU stores or DMA. The Hades `dma-latch.c` tests confirm per-channel DMA latches and the special unmapped-I/O prefetch case. Its fourth test proposes DMA-to-CPU open-bus propagation but explicitly flags an unresolved real-hardware timing discrepancy around an extra NOP. CPU store-side latch effects and DMA-to-CPU lane clobbering therefore remain unimplemented pending reliable hardware traces or reproducible test-ROM results. References: [mGBA issue #1575](https://github.com/mgba-emu/mgba/issues/1575), [mGBA correction commit](https://github.com/mgba-emu/mgba/commit/6b94a44059f9c6fe1452b92624d76afaba316ab6), [openbuster test ROM](https://github.com/fleroviux/openbuster/releases/download/0.1/openbuster.gba), [Hades DMA latch tests](https://github.com/hades-emu/Hades-Tests/blob/master/source/dma-latch.c). No third pipeline slot or synthetic `$+6` fetch has been added.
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
