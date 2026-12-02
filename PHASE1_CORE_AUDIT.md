# Phase 1 — GBA Core Audit

## Scope

This phase audits and hardens the existing Game Boy Advance emulation core. It does not replace the RustBoyAdvance-NG implementation, add a developer-facing public API, or change the frontend architecture.

The core remains an internal component developed for PeaceEmu. Its existing Rust interfaces are maintained only as needed by the emulator.

## Changes now committed on `main`

- Replaced the process-global mutable frame overshoot counters in `GameBoyAdvance::frame` and the debugger's interruptible frame loop with per-instance state.
- Used saturating arithmetic for frame-cycle budgeting so an unexpected cycle count cannot cause unsigned underflow.
- Added unit tests for frame budget carry and overshoot boundary handling.
- Reset the per-instance frame phase when restoring a save state; the current serialized format does not yet store this host-side pacing value.
- Added an explicit `BackupType::None` option. It disables cartridge backup memory even when a per-game save override exists.
- Kept automatic detection as the default: SRAM, Flash and EEPROM games receive persistent `.sav` files; games with no detected save hardware remain without an external save file.
- Added regression tests for no-save, undetected and SRAM file-creation behavior.
- Updated project status and README to describe the internal-only integration and conditional save-file behavior.

## Confirmed audit findings

### High priority

1. **Save-file I/O can panic.** `BackupFile::new`, `flush`, and byte writes use `unwrap()` for file creation, opening, reading, seeking and writing. A read-only directory, full disk, permission change or damaged save file can panic the emulator. Fixing this properly requires propagating I/O errors through cartridge/save-device construction and flush operations; replacing each `unwrap` locally would hide failures.
2. **EWRAM/IWRAM bounds are not explicitly checked.** `sysbus.rs` contains a TODO for bounds checks. Address masking currently implements memory mirroring, so the hardware mapping must be documented and tested before changing the masks.
3. **Open-bus behavior is incomplete.** Several invalid bus writes and debug reads still have TODO placeholders. These are hardware-accuracy issues and need documented expected values and regression tests before implementation.
4. **Flash command handling can panic.** Invalid command sequences and reads of unsupported chip-ID offsets use `panic!`. The expected hardware response should be established before changing emulation behavior.

### Medium priority

5. **Unsafe bus access needs a focused review.** The system bus uses unchecked cycle-table indexing and a raw pointer bridge to I/O devices. Their invariants should be documented and tested; unsafe code should only be retained where a measured or architectural reason exists.
6. **Debugger placeholders remain.** The optional debugger's `key_poll` is empty, and CPU breakpoints are not included in serialized CPU state. These should be handled separately from normal gameplay correctness.
7. **Audio FIFO coverage is missing.** The FIFO source still contains a TODO requesting tests. Add focused wraparound, empty/full and sample-order tests before changing its implementation.
8. **EEPROM tests use file-backed storage as a test shortcut.** The existing test mutates the internal save buffer through a workaround. A test-only in-memory fixture would make those tests deterministic and avoid touching the filesystem.

## Validation policy

- Do not claim hardware accuracy from successful compilation alone.
- Keep the upstream implementation intact unless a specific defect is demonstrated.
- Add a regression test with every correctness fix where practical.
- Verify workspace formatting, compilation, tests and the optional debugger feature in CI.
- Cross-platform CI and real-game compatibility testing remain separate release requirements.
