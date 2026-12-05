# Project Status and Complete File Inventory

**Status snapshot:** 2026-12-04  
**Repository:** https://github.com/Likounsee/PeaceEmu-GB  
**Current direction:** GBA emulation backend for PeaceEmu, with GhostEngine as the production presentation frontend.

> This document describes the repository as it exists today. Most of the emulator implementation is imported from RustBoyAdvance-NG; it must not be counted as code newly written by PeaceEmu. Presence of an implementation is not proof of full hardware accuracy or release readiness.

## 1. Overall progress

### Estimated project completion: 15%

This is an estimate against the goal of a reliable, integrated, release-ready PeaceEmu GBA backend—not a measure of how much upstream source code already exists.

| Area | Estimate | Current state |
|---|---:|---|
| Upstream GBA code imported | 100% | RustBoyAdvance-NG CPU, GBA core, GPU/PPU, audio, cartridge and utility crates are present. |
| Repository cleanup and workspace layout | 90% | Root workspace and build configuration exist; CI and dependency/lockfile policy still need final hardening. |
| Source attribution and license separation | 85% | PeaceEmu license and upstream MIT license are separate; dependency license audit remains. |
| Backend build validation | 85% | On commit `1ec796f`, Ubuntu workspace check, full workspace tests and debugger-feature check passed; Windows and macOS jobs were still running/queued at the latest check. The current `main` head includes timer-control reserved-bit fixes; see the latest validation entry below. |
| Hardware accuracy and compatibility validation | 10% | Imported tests exist, but no complete verified ROM compatibility matrix or hardware-accuracy audit is recorded. |
| PeaceEmu internal core integration | 0% | Internal handoff and lifecycle still need to be stabilized for PeaceEmu. |
| GhostEngine integration | 0% | No production integration has been completed. |
| Release packaging and user-facing delivery | 0% | No release-ready package or validated end-to-end flow exists. |

**Why only 15% overall?** The repository already contains a substantial emulator implementation, but it is upstream code. The key PeaceEmu work—auditing and validating it, stabilizing the internal integration boundary, connecting GhostEngine, testing real games and preparing a release—has barely started. The percentage is deliberately conservative.

## Current development checkpoint — 2026-12-03

**Current stage: Phase 1 — GBA core audit and hardware hardening.** The audit is not complete. Phase 2 (stabilizing the PeaceEmu integration boundary and connecting the backend to the frontend) must wait until the core's critical correctness and compatibility gates are sufficiently covered.

### Latest checkpoint — 2026-12-04

- UART follow-up fixes are validated by CI run [47439836430](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47439836430) on commit `2e8b149`: workspace check, workspace tests, and debugger-feature check passed on Ubuntu, Windows, and macOS.
- JOYBUS has a first host-assisted implementation: dedicated controller state, mode-gated register routing, four command handlers, host API, JOYCNT bit-5 IRQ gating, word-only JOYSTAT side effects, and V10 save-state migration. CI run [47443607551](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47443607551) passed workspace check, all workspace tests and debugger-feature check on Ubuntu, macOS and Windows (302 core tests passed on Ubuntu). It remains partial: no bit-level cable timing or real peer integration. See `JOYBUS_AUDIT.md`.
- `JOYBUS_AUDIT.md` records the register/command contract and confirms JOYCNT IRQ-enable bit 5 against both Nintendo's 2001 and 2005 programming manuals. Secondary GBATEK mirrors disagree on bit 6; the implementation will follow the Nintendo manuals and retain regression tests for IRQ gating.
- Phase 1 remains active. Phase 2 has not started. No open pull requests or issues were present at this checkpoint.


Latest work on `main`:
- Routed reads outside the 1 KiB GBA I/O register aperture through the CPU's existing unused-memory/open-bus path instead of the generic zero fallback.
- Added support for the 64 KiB-mirrored `0x04000800` extended WRAM register, including EWRAM wait-state timing, save-state migration, and bit-5 mapping: disabling 256 KiB EWRAM now mirrors the 32 KiB IWRAM backing store with IWRAM timing. Bit-0 WRAM disable/remap and bit-3 CGB boot-ROM behavior remain unresolved; mGBA debug-port registers remain preserved.
- Timer control writes now mask reserved bits and timer control reads return only implemented bits: bits 0–1 and 6–7 on Timer 0, plus bit 2 on Timers 1–3. Regression coverage includes all four timers.
- Interrupt I/O now masks IE/IF to bits 0–13 and IME to bit 0; tests cover reserved bits, IF write-one-to-clear, and IME enable semantics.
- WAITCNT writes/readback now enforce the writable-bit mask `0x5FFF`; POSTFLG writes now honor only bit 0. Added regression tests for both.
- Added 8-, 16- and 32-bit I/O boundary tests and retained the real-CPU Hades timer/FIFO fixture.
- CPU reads from write-only DMA source/destination address registers now follow GBATEK's open-bus rule for byte, halfword and word accesses instead of exposing internal address storage. DMA count reads return zero; control-register reads retain their channel-specific mask. Real-CPU regression tests cover all byte lanes, halfword lanes and word reads. This is separate from the still-unresolved DMA-transfer-to-CPU shared-bus residue timing discrepancy.
- The same audit found PPU register readback leaking internal state for registers documented as write-only: BG scroll/affine parameters, affine reference points, window coordinates, MOSAIC, BLDY and Direct Sound FIFO ports. The SysBus now returns CPU open bus for those halfword/byte reads and for fully write-only 32-bit fragments; regression coverage seeds internal PPU state and checks byte/halfword/word accesses.
- Extended WRAM bit-5 tests cover the disabled mirror's 1-cycle timing, restoration of default 3/6-cycle and fast 2/4-cycle EWRAM timing, and IWRAM Thumb open-bus lane selection while executing from the mirrored window. Commit `02965a7` adds an end-to-end `GameBoyAdvance`/`SysBus` regression test for CPU byte/halfword/word access, IWRAM mirror wraparound, DMA source/destination access, preservation of physical EWRAM, and re-enabling EWRAM. CI run [47286745796](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47286745796) passed on Ubuntu, macOS and Windows, including workspace tests and debugger-feature checks. The full Phase 1 WRAM audit remains open because bit 0's reported disable/remap behavior is ambiguous and lacks a hardware-backed fixture.

Validation:
- Code commit `b06455f`: workspace check, workspace tests and debugger-feature check passed on Ubuntu, Windows and macOS in CI run [47216736816](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47216736816).
- Latest implementation work: `a2a41e3` maps the disabled EWRAM window to IWRAM and switches its timing; `c4d7a5e` reapplies mapping/timing when the low control halfword changes; `93ff1d3` preserves IWRAM Thumb open-bus lanes while executing from the mirrored window. The earlier register-mask test commit is `0d15e15`; documentation was updated through `4a494ed`.
- Timer-control CI run [47217500353](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47217500353): all three platforms passed workspace checks, workspace tests and debugger-feature checks.
- Interrupt-register follow-up CI run [47217916877](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47217916877) was cancelled by the subsequent push; it is not counted as a validation result.
- WAITCNT/POSTFLG CI run [47218514529](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47218514529): macOS workspace check, full workspace tests and debugger-feature check passed; Ubuntu workspace check and tests passed and debugger-feature check was running; Windows workspace check passed and full tests were still running at the last recorded snapshot. The subsequent extended-WRAM mask test commit still requires a fresh CI result.
- Added focused unit coverage for the extended WRAM control register's low/high halfword masks: low `0x002F`, high `0xFF00`. The high mask deliberately preserves undocumented read/write bits 28–31 while discarding unused bits 16–23.
- End-to-end WRAM mapping and write-only DMA 16/32-bit read handling passed the complete three-platform CI run [47286745796](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47286745796). DMA byte-read implementation and regression test (`d78a0d5`, `0b82c1e`) passed workspace check, workspace tests and debugger-feature check on Ubuntu, macOS and Windows in [47287246342](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47287246342).
- PPU write-only register handling (`4491f47`, `9ecf0c4`, `98c9e60`, `3c2d6cb`) has a regression test covering byte/halfword/word reads. The first run exposed an address-mask bug in the new decoder; it was corrected in `3c2d6cb`. The current CI run [47287798866](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47287798866) has passed workspace check/tests/debugger-feature check on Ubuntu, and workspace check/tests on macOS; macOS debugger-feature and Windows jobs were still running at the latest check. No local test run was available.
- No open pull requests or issues; development continues directly on `main`.


## 2. What the code currently does

### ARM7TDMI CPU crate

The `arm7tdmi` crate provides the GBA's ARM7TDMI processor implementation:

- ARM and Thumb instruction decoding and execution.
- CPU registers, banked registers, CPSR/SPSR and processor modes.
- ALU operations, barrel shifter and exception handling.
- Memory interface and CPU bus-access abstractions.
- Generated ARM and Thumb opcode lookup tables.
- Optional debugger/disassembler and GDB support.

### GBA system core

The `rustboyadvance-core` crate assembles the machine:

- Main GBA state and execution loop.
- System bus and memory map.
- BIOS interface, cartridge loading and save hardware.
- DMA, interrupts, timers, keypad and I/O registers.
- GPU/PPU emulation, video modes, backgrounds, objects, windows and blending.
- Audio controller and audio output interface.
- Event scheduler and cycle timing.
- Save-state serialization and restore.
- Optional debugger and GDB server support.

The internal GPU/PPU is **emulated console hardware**, not the final desktop renderer. It must remain in this backend. GhostEngine will handle presentation of the generated frame data.

### Shared utilities

The `rustboyadvance-utils` crate provides shared helpers and data structures used by the CPU and GBA core.

## 3. What is not complete

1. Audit the imported implementation for correctness, safety, panic paths, performance and compatibility.
2. Audit and stabilize the internal interfaces PeaceEmu needs for ROM loading, input, stepping, frame retrieval, audio, save data and lifecycle management. This is an internal integration boundary, not a public developer API.
3. Integrate that API with GhostEngine without importing an upstream frontend.
4. Define BIOS handling and a legally safe user-supplied BIOS workflow where required.
5. Build a lawful, reproducible test-ROM and homebrew test suite.
6. Verify CPU, memory, cartridge/save, GPU/PPU, audio, DMA, timer and interrupt behaviour.
7. Test a representative set of homebrew and legally obtained games; record compatibility and known issues.
8. Add automated regression tests and stable CI across supported platforms.
9. Audit direct and transitive dependency licenses.
10. Establish release packaging, documentation, versioning and support policy.

## 4. Architecture decisions to preserve

- RustBoyAdvance-NG is the technical base. Do not rewrite its working components without a concrete technical reason.
- Keep the CPU, bus, memory, cartridge, GPU/PPU, audio and timing implementation in the backend.
- GhostEngine is the production presentation frontend. Do not reintroduce SDL2, minifb, WASM, Libretro, terminal or Android frontends into this repository.
- Do not distribute proprietary BIOS images, commercial ROMs, or assets with unclear redistribution rights.
- Keep the upstream MIT copyright and license intact. The upstream author is credited; no official partnership or endorsement is implied.
- The root `LICENSE` applies to original PeaceEmu material. `LICENSE-RUSTBOYADVANCE-NG` applies to the imported upstream code. Third-party dependencies retain their own licenses.

## 5. Complete tracked-file inventory

The inventory below lists every tracked file in the repository at the status snapshot, grouped by responsibility. Directories are not counted as files. The dependency lockfile is listed as one file; its generated package entries are not individual source files.

### Repository root and automation (11 files)

| File | Purpose |
|---|---|
| `.github/workflows/rust-ci.yml` | GitHub Actions workflow for workspace compilation, tests and debugger-feature compilation. |
| `.gitignore` | Excludes generated build output and local files from Git. |
| `Cargo.lock` | Pins the resolved versions of Rust dependencies for reproducible builds. |
| `Cargo.toml` | Root Cargo workspace, crate membership and compilation profiles. |
| `LICENSE` | License text for original PeaceEmu project material. |
| `LICENSE-RUSTBOYADVANCE-NG` | Preserved MIT license and copyright notice for imported RustBoyAdvance-NG code. |
| `README.md` | Main project overview, architecture, build instructions and license summary. |
| `PROJECT_STATUS.md` | Current progress estimate, architecture notes and complete tracked-file inventory. |
| `THIRD_PARTY_NOTICES.md` | Third-party attribution and dependency-license notes. |
| `UPSTREAM.md` | Exact upstream source, imported scope, excluded components and adaptation history. |
| `rust-toolchain.toml` | Selects the stable Rust toolchain. |

### ARM7TDMI CPU crate (19 files)

| File | Purpose |
|---|---|
| `PeaceEmu-GB/arm7tdmi/Cargo.toml` | Package metadata, CPU-crate dependencies and optional debugger feature. |
| `PeaceEmu-GB/arm7tdmi/build.rs` | Generates ARM and Thumb instruction lookup tables at build time. |
| `PeaceEmu-GB/arm7tdmi/src/alu.rs` | ALU opcodes, operand decoding, barrel shifting and arithmetic/logical helpers. |
| `PeaceEmu-GB/arm7tdmi/src/arm/disass.rs` | ARM instruction disassembly support for debugging. |
| `PeaceEmu-GB/arm7tdmi/src/arm/exec.rs` | Execution handlers for ARM instructions. |
| `PeaceEmu-GB/arm7tdmi/src/arm/mod.rs` | ARM instruction formats, decoding and instruction representation. |
| `PeaceEmu-GB/arm7tdmi/src/cpu.rs` | Main ARM7TDMI CPU state, registers, pipeline, stepping and instruction dispatch. |
| `PeaceEmu-GB/arm7tdmi/src/disass.rs` | Shared CPU disassembly support. |
| `PeaceEmu-GB/arm7tdmi/src/exception.rs` | CPU exception vectors, mode changes and IRQ/FIQ handling. |
| `PeaceEmu-GB/arm7tdmi/src/gdb/breakpoints.rs` | GDB breakpoint support. |
| `PeaceEmu-GB/arm7tdmi/src/gdb/mod.rs` | GDB stub integration for the CPU crate. |
| `PeaceEmu-GB/arm7tdmi/src/gdb/target.rs` | GDB target implementation and CPU register/memory access. |
| `PeaceEmu-GB/arm7tdmi/src/lib.rs` | CPU crate module exports, shared types, instruction decoder trait and CPU modes. |
| `PeaceEmu-GB/arm7tdmi/src/memory.rs` | CPU memory interface, bus access types and memory access abstractions. |
| `PeaceEmu-GB/arm7tdmi/src/psr.rs` | Program Status Register (CPSR/SPSR) representation and flag/mode accessors. |
| `PeaceEmu-GB/arm7tdmi/src/simple_memory.rs` | Simple byte-array memory implementation used by tests and examples. |
| `PeaceEmu-GB/arm7tdmi/src/thumb/disass.rs` | Thumb instruction disassembly support. |
| `PeaceEmu-GB/arm7tdmi/src/thumb/exec.rs` | Execution handlers for Thumb instructions. |
| `PeaceEmu-GB/arm7tdmi/src/thumb/mod.rs` | Thumb instruction formats, decoding and instruction representation. |

### GBA system core crate (49 files)

| File | Purpose |
|---|---|
| `PeaceEmu-GB/core/Cargo.toml` | GBA-core package metadata, dependencies and optional debugger feature. |
| `PeaceEmu-GB/core/overrides.yaml` | Per-game compatibility override configuration. |
| `PeaceEmu-GB/core/src/bios.rs` | GBA BIOS abstraction and BIOS memory access. |
| `PeaceEmu-GB/core/src/cartridge/backup/backup_file.rs` | Persistence and file handling for cartridge backup/save data. |
| `PeaceEmu-GB/core/src/cartridge/backup/eeprom.rs` | EEPROM save-device emulation. |
| `PeaceEmu-GB/core/src/cartridge/backup/flash.rs` | Flash save-device emulation. |
| `PeaceEmu-GB/core/src/cartridge/backup/mod.rs` | Shared backup-memory/save-device definitions. |
| `PeaceEmu-GB/core/src/cartridge/builder.rs` | Cartridge construction and Game Pak configuration. |
| `PeaceEmu-GB/core/src/cartridge/gpio.rs` | Cartridge GPIO interface and peripheral signals. |
| `PeaceEmu-GB/core/src/cartridge/header.rs` | GBA ROM header parsing and metadata. |
| `PeaceEmu-GB/core/src/cartridge/loader.rs` | ROM input loading and cartridge initialization. |
| `PeaceEmu-GB/core/src/cartridge/mod.rs` | Cartridge model, Game Pak interfaces and module exports. |
| `PeaceEmu-GB/core/src/cartridge/rtc.rs` | Cartridge real-time clock emulation. |
| `PeaceEmu-GB/core/src/debugger/command.rs` | Debugger command definitions and command execution. |
| `PeaceEmu-GB/core/src/debugger/mod.rs` | Interactive debugger implementation and public debugger API. |
| `PeaceEmu-GB/core/src/debugger/palette_view.rs` | Debugger palette inspection view. |
| `PeaceEmu-GB/core/src/debugger/parser.rs` | Debugger command parsing. |
| `PeaceEmu-GB/core/src/debugger/tile_view.rs` | Debugger tile inspection view. |
| `PeaceEmu-GB/core/src/dma.rs` | DMA channels, transfer scheduling and DMA notifications. |
| `PeaceEmu-GB/core/src/gba.rs` | Top-level Game Boy Advance machine, execution loop, save states, frame stepping and debugger hooks. |
| `PeaceEmu-GB/core/src/gdb_support.rs` | GDB server integration for the complete GBA machine. |
| `PeaceEmu-GB/core/src/gdb_support/event_loop.rs` | GDB server event-loop handling. |
| `PeaceEmu-GB/core/src/gdb_support/gdb_thread.rs` | GDB server thread lifecycle and request handling. |
| `PeaceEmu-GB/core/src/gdb_support/memory_map.rs` | GDB-visible memory map description. |
| `PeaceEmu-GB/core/src/gdb_support/target.rs` | GDB target interface for the emulated GBA. |
| `PeaceEmu-GB/core/src/gpu/layer.rs` | Background/object layer pixel composition helpers. |
| `PeaceEmu-GB/core/src/gpu/mod.rs` | GPU/PPU state, video timing, registers, VRAM/palette/OAM access and frame generation. |
| `PeaceEmu-GB/core/src/gpu/mosaic.rs` | Mosaic effect register and pixel-processing support. |
| `PeaceEmu-GB/core/src/gpu/regs.rs` | Display, background, window and blending register definitions. |
| `PeaceEmu-GB/core/src/gpu/render.rs` | Internal GPU renderer module declarations and viewport helpers. |
| `PeaceEmu-GB/core/src/gpu/render/bitmap.rs` | Bitmap video mode rendering. |
| `PeaceEmu-GB/core/src/gpu/render/obj.rs` | Sprite/object rendering. |
| `PeaceEmu-GB/core/src/gpu/render/text.rs` | Tile-based text background rendering. |
| `PeaceEmu-GB/core/src/gpu/rgb15.rs` | GBA 15-bit color representation and conversion helpers. |
| `PeaceEmu-GB/core/src/gpu/sfx.rs` | GPU pixel effects, blending and related special effects. |
| `PeaceEmu-GB/core/src/gpu/window.rs` | Window regions and layer visibility flags. |
| `PeaceEmu-GB/core/src/interrupt.rs` | Interrupt flags, controller and interrupt signalling. |
| `PeaceEmu-GB/core/src/iodev.rs` | GBA I/O registers and integration of hardware devices. |
| `PeaceEmu-GB/core/src/keypad.rs` | Keypad input register and button-state handling. |
| `PeaceEmu-GB/core/src/lib.rs` | GBA-core crate exports, module wiring, error types and prelude definitions used by the internal emulator integration. |
| `PeaceEmu-GB/core/src/mgba_debug.rs` | mGBA-compatible debug output support. |
| `PeaceEmu-GB/core/src/overrides.rs` | Parsing and applying per-game compatibility overrides. |
| `PeaceEmu-GB/core/src/sched.rs` | Cycle/event scheduler coordinating CPU, GPU, DMA, timers and audio. |
| `PeaceEmu-GB/core/src/sound/dsp.rs` | Audio digital signal processing helpers. |
| `PeaceEmu-GB/core/src/sound/fifo.rs` | Audio FIFO buffers used by GBA sound channels. |
| `PeaceEmu-GB/core/src/sound/interface.rs` | Audio output interfaces and null/simple audio backends. |
| `PeaceEmu-GB/core/src/sound/mod.rs` | GBA audio processing unit and sound-channel controller. |
| `PeaceEmu-GB/core/src/sysbus.rs` | System memory map, bus routing, wait states and memory access timing. |
| `PeaceEmu-GB/core/src/timer.rs` | Hardware timers, prescalers, overflow and timer interrupts. |

### Shared utilities crate (3 files)

| File | Purpose |
|---|---|
| `PeaceEmu-GB/utils/Cargo.toml` | Shared utilities package metadata and dependencies. |
| `PeaceEmu-GB/utils/src/elf.rs` | ELF parsing/loading helpers used by debugging support. |
| `PeaceEmu-GB/utils/src/lib.rs` | Shared utility types, pointer wrappers, file helpers and common macros. |

**Inventory total: 82 files.** This count is the number of tracked files described in the tables above; directories are not included.

## 6. Build and CI status

The CI workflow runs:

1. `cargo check --workspace`
2. `cargo test --workspace`
3. `cargo check -p rustboyadvance-core --features debugger`

The CI workflow includes workspace compilation, the complete workspace test suite and the optional debugger-feature check. The recent hardening batch added regression coverage for cartridge save snapshots, EEPROM DMA window detection, corrupted Sound FIFO state and all ARM condition-code encodings.

Latest CI observations:
- Run [47144715687](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47144715687): Windows and Ubuntu succeeded; macOS was cancelled.
- Run [47182116003](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47182116003), for commit `31a5a57`: still in progress at the last check; Ubuntu and macOS jobs were cancelled when a newer push arrived, while Windows was still running.
- Run [47182125049](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47182125049), for commit `d5f3301`: pending at the last check.

Do not claim the latest changes are fully validated until the CI run for the current `main` head completes successfully.

Workflow: https://github.com/Likounsee/PeaceEmu-GB/actions

## 7. Recommended development order

1. Get a clean CI run and stabilize the root workspace/lockfile.
2. Audit the upstream core and document known limitations without rewriting it unnecessarily.
3. Stabilize the internal core lifecycle and data handoff used by PeaceEmu.
4. Add legal test ROM/homebrew fixtures and automated regression coverage.
5. Integrate the backend with GhostEngine's frame, input and audio interfaces.
6. Verify save/load, timing, audio and video against real test cases.
7. Complete dependency-license review and release packaging.

Update this document whenever repository structure, implementation status or integration progress materially changes.


## Follow-up audit — 2026-12-04

The PPU write-only register audit found one omitted halfword: `BLDALPHA` at I/O offset `0x0052` is documented write-only, but was absent from `io_register_is_write_only`. Commit `9c66763` adds it to the CPU open-bus decode and adds a focused regression test that also verifies the adjacent `BLDCNT` register at `0x0050` remains readable and `BLDY` at `0x0054` remains write-only. This is a narrow correction to the Phase 1 I/O audit, not a Phase 1 completion claim.

At the time of this update, the latest previously completed CI run is [47288028275](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47288028275), which passed on the PPU readback regression commit `3e856ba`. The new `BLDALPHA` commit requires its own CI run. No local test execution was available in this environment.

Current branch remains `main`; no pull requests or issues are open. Phase 1 remains active; Phase 2 has not started. Overall project estimate remains 15% because this focused register correction does not change the larger compatibility and integration gates.


The follow-up review also checked 32-bit accesses spanning readable and write-only registers. A word read at `0x04000050` contains readable `BLDCNT` in its lower half and write-only `BLDALPHA` in its upper half; it must not return the upper register's internal state. Commit `fedb9a0` makes this mixed word return zero and adds a regression test for the classification. The new code commit requires its own CI result; no local tests were run.


## Correction to the BLDALPHA audit — 2026-12-04

The register access table in `core/src/iodev.rs` marks `BLDALPHA` (`0x04000052`) as R/W, not write-only. The temporary classification introduced in commit `9c66763` and the mixed-width zero-return special case in `fedb9a0` were based on an incorrect assumption and have been reverted in `82de8f5`. A regression test now explicitly verifies that both `BLDCNT` and `BLDALPHA` remain readable while `BLDY` remains write-only. Treat `9c66763` and `fedb9a0` as superseded; CI for the corrective commit is pending. No local tests were run.


## HALTCNT readback audit — 2026-12-04

A register-map sweep found another write-only I/O location not covered by the generic halfword ranges: `HALTCNT` at byte address `0x04000301`. The adjacent `POSTFLG` byte at `0x04000300` is readable. Commit `8fbfa5f` adds the HALTCNT byte address to the SysBus write-only predicate and a regression test that distinguishes the two adjacent bytes. This targets byte reads; mixed-width accesses spanning POSTFLG/HALTCNT still require explicit hardware-rule verification before adding special behavior. CI is pending and no local test run was available.


## Phase 1 follow-up — I/O read decoder — 2026-12-04

The Rust CI failure on `8fbfa5f` was traced to an extra closing brace in the 32-bit SysBus I/O read branch, not to a platform-specific issue. Commit `866d5e8` corrected it; CI run [47289301170](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47289301170) passed the workspace check, full workspace tests and debugger-feature check on Ubuntu, macOS and Windows.

Commit `34589ed` adds focused coverage distinguishing fully write-only 32-bit I/O words from mixed words and cleans up the 8/16/32-bit I/O read branch formatting. The POSTFLG/HALTCNT mixed-width behavior remains deliberately unresolved pending hardware documentation or test evidence. Its CI run is queued; local tests were not run.

Phase 1 remains active; Phase 2 has not started. No open PRs or issues were present at this update. Do not raise the overall project estimate above 15% based solely on these narrow audit and validation corrections.


## Phase 1 follow-up — unused I/O gap — 2026-12-04

A further register-map audit found that the unused I/O range `0x04000110–0x0400011F` was incorrectly treated as mapped because the decoder accepted the entire 1 KiB I/O aperture. Reads therefore returned the device layer's generic zero value instead of CPU open bus. The gap between `TM3CNT_H` and the serial interface now routes through the existing open-bus path. End-to-end CPU/SysBus tests cover byte, halfword and word reads and each byte lane; the neighboring timer control readback is checked against its hardware mask.

Relevant commits: [d077803](https://github.com/Likounsee/PeaceEmu-GB/commit/d077803aff2ac7d2c969a88402278a0e1337fe4d), [315ac7b](https://github.com/Likounsee/PeaceEmu-GB/commit/315ac7b7a04b242a5cea7a4a77a829423f024e71), [34210f0](https://github.com/Likounsee/PeaceEmu-GB/commit/34210f09856070910959c2d7754500a9217d1533), [31fecae](https://github.com/Likounsee/PeaceEmu-GB/commit/31fecae8c0069ee857fe7b94994b6b0b4083a2d6). Hardware basis: [GBATEK — unused/write-only I/O reads](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things).

The CI run for the earlier SOUNDBIAS/Wave RAM commit `42571f4` was still pending at the last check, with no jobs exposed by the workflow API. The new I/O-gap changes are covered by CI run [47291200313](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47291200313): Ubuntu workspace check, full workspace tests and debugger-feature check have passed; macOS workspace check passed and tests are running; Windows checkout passed and workspace check is running. The cross-platform run is not yet complete. No local tests were run. Phase 1 remains active; Phase 2 has not started; overall project estimate remains 15%.



## Phase 1 follow-up — DMA handling of unused I/O gap — 2026-12-04

The CPU open-bus fix for `0x04000110–0x0400011F` exposed a second inconsistency: DMA's internal-I/O source classifier still considered that gap mapped. DMA reads could return the expected prefetch value through the generic bus fallback but incorrectly overwrite the channel's retained source-data latch. The DMA classifier now excludes the same gap and routes it through the explicit CPU-prefetch path. End-to-end tests cover word reads, both halfword lanes and preservation of the DMA latch.

Relevant commits: [3f3a18a](https://github.com/Likounsee/PeaceEmu-GB/commit/3f3a18a815c43d6b54e268aa07a20f6fdfd1be0a), [092276f](https://github.com/Likounsee/PeaceEmu-GB/commit/092276fdca2ff91a07865aa5205c61ed046abef7). Hardware map reference: [gbadoc register map](https://gbadev.net/gbadoc/registers.html).

The CI run triggered by the latest code commit is being checked separately; no local tests were run. Phase 1 remains active; Phase 2 has not started.



## Phase 1 follow-up — systematic documented I/O holes — 2026-12-04

Extended the earlier `0x110–0x11F` fix into a shared register-map decoder. The following explicitly unused GBA I/O ranges now use CPU open bus: `0xA8–0xAF`, `0xE0–0xFF`, `0x110–0x11F`, `0x12C–0x12F`, `0x138–0x13F`, `0x142–0x14F`, `0x15A–0x1FF`, `0x206–0x207`, `0x20A–0x2FF`, and `0x302–0x3FF`. The prototype-only IR register at `0x136` remains outside this list.

The shared decoder is used by both CPU reads and DMA source classification. Tests cover CPU 8/16/32-bit reads and lane selection, adjacent mapped registers, DMA reads from representative gaps, and preservation of DMA channel latches.

Hardware basis: [GBATEK I/O Map](https://mgba-emu.github.io/gbatek/) and [gbadoc register map](https://gbadev.net/gbadoc/registers.html). Code commits: [4f8bd3c](https://github.com/Likounsee/PeaceEmu-GB/commit/4f8bd3c879e83c9eaeac3baf8ad6561353c4b677), [8000e4f](https://github.com/Likounsee/PeaceEmu-GB/commit/8000e4f8fc5eaf24a66ca8e36967d543ec47a0d0), [c447a8b](https://github.com/Likounsee/PeaceEmu-GB/commit/c447a8bcd96cc4f3e361eb990966790dc123899e), [5a94487](https://github.com/Likounsee/PeaceEmu-GB/commit/5a944870cf260448c31e52ac6232cd27a5f742a7), [6f5c49d](https://github.com/Likounsee/PeaceEmu-GB/commit/6f5c49de567e8afa5270ae86a3b319b2851cfda1), [7a8d266](https://github.com/Likounsee/PeaceEmu-GB/commit/7a8d26656f031e04d1943e653cc33bb447194fb2).

CI for the current batch is pending/in progress and must be checked before declaring validation. No local tests were run. Phase 1 remains active; Phase 2 has not started.



## Phase 1 correction — I/O read semantics and CI — 2026-12-04

The broad I/O-hole pass was refined after inspecting both the GBATEK read rules and mGBA's explicit I/O read switch. The slots `0x136`, `0x142`, `0x15A` and `0x206` return zero in the reference implementation and are no longer routed through CPU open bus. Additional confirmed open-bus holes around MOSAIC/BLDY and SOUNDBIAS/Wave RAM are now included. The decoder also distinguishes 32-bit mixed reads: a readable lower halfword remains readable while an unused or write-only upper halfword contributes zero. MOSAIC readback is preserved; BLDY remains write-only.

Tests cover CPU and DMA paths, all CPU access widths, byte lanes, zero-return slots, DMA latch preservation, and mixed-width reads. CI run [47292145422](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292145422) failed three tests whose expectations were stale after the register-map refinement. The affected cases were corrected; run [47292651334](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292651334) was cancelled by newer pushes. The latest code batch is not yet CI-validated. No local tests were run.

Phase 1 remains active; Phase 2 has not started. The overall estimate remains 15%.



## Phase 1 — latest I/O test correction — 2026-12-04

The final register-map refinement added the video/sound holes `0x4E–0x4F`, `0x56–0x5F`, and `0x8C–0x8F`, while keeping mGBA's explicit zero-return slots `0x136`, `0x142`, `0x15A` and `0x206` mapped. The reserved I/O tail byte `0x3FF` is no longer treated as mapped by the DMA classifier. CPU and DMA tests cover the updated cases.

CI run [47292782958](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292782958) failed due to a duplicate test function declaration (E0428), not a runtime assertion. The duplicate was removed in commit [d295560](https://github.com/Likounsee/PeaceEmu-GB/commit/d295560a5f4df417f3308ab4d4d952682dda5482). Follow-up CI [47292957786](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292957786) is pending. No local tests were run; Phase 1 remains active and Phase 2 has not started.



## Phase 1 checkpoint — I/O decoder and next hardware gaps — 2026-12-04

The I/O decoder now aligns reads according to access width: byte/halfword accesses use their containing halfword, while word reads use the lower halfword of the aligned word. This fixes unaligned cases such as a halfword read at `0xA7` and word reads at `0x0206`, and preserves correct prefetch lane selection for open-bus CPU/DMA accesses. The zero-return exceptions `0x136`, `0x142`, `0x15A` and `0x206` remain distinct from true open-bus gaps.

CI runs [47292957786](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292957786) and [47293227915](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47293227915) exposed stale test expectations for unaligned bus accesses; those were corrected in the latest commits. In [47293340320](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47293340320), Ubuntu has passed workspace check, tests and debugger-feature check; macOS workspace check passed and tests are running; Windows is still pending. No local tests were run.

The register audit also confirms two remaining Phase 1 gaps: `REG_GREENSWAP` is only declared and is not connected to GPU state/pixel output; the SIO/serial register block has no serial device or transfer implementation. Phase 1 remains active; Phase 2 has not started; overall estimate remains 15%.


## Current checkpoint — GreenSwap hardware register — 2026-12-04

**Phase 1 remains active; Phase 2 has not started.** The previously missing GBA GreenSwap register is now implemented on `main`:
- `0x04000002` reads/writes bit 0 and ignores reserved bits.
- The GPU swaps only the 5-bit green channel between each adjacent even/odd pixel pair after final BG/OBJ composition. Red, blue, source layers and non-paired pixels remain unchanged.
- The state is included in the current save-state format without changing the serialized GPU layout; SaveStateV6 and older formats migrate with GreenSwap off.
- Regression coverage includes register masking, channel isolation/pairing, and save-state round-trip restoration.

Code commits: [8b1d88f](https://github.com/Likounsee/PeaceEmu-GB/commit/8b1d88f3f2189402429c202d7cf1172b9632faa6), [c7b0e27](https://github.com/Likounsee/PeaceEmu-GB/commit/c7b0e27849b38d86cb9b24fb404156869ce6a944), [83a89b7](https://github.com/Likounsee/PeaceEmu-GB/commit/83a89b74d3cf50e9f2e27db6e314d6de8c014c5c), [9ff8f84](https://github.com/Likounsee/PeaceEmu-GB/commit/9ff8f84678e8e33942889af0933ee4a371ab35c9).

The SIO/serial register block (normal, multiplayer, UART, GPIO and JOYBUS modes) remains a Phase 1 gap. The next work is a hardware-mode inventory and a serial-device state/transfer design, with external-peer behavior kept distinct from local emulation. The overall project estimate remains 15%; this focused PPU register addition does not justify a broader percentage increase.

CI for the GreenSwap code batch has not yet completed across all three operating systems. No local test run was available. No PRs or issues are open; development remains directly on `main`.


## Next Phase 1 subsystem — SIO/serial

The GreenSwap register is implemented, but Phase 1 remains incomplete. The next substantial subsystem is SIO. The audit found the serial IRQ bit already exists, but there is no serial controller state, no serial scheduler event/handler, and the SIODATA/SIOMULTI/SIOCNT register declarations remain commented out. RCNT and JOYBUS constants exist without a corresponding device implementation.

The hardware has six distinct modes: normal 8-bit, normal 32-bit, multiplayer 16-bit, UART, general-purpose GPIO and JOYBUS. These modes share register addresses but have different semantics; implementation will use a dedicated serial controller and mode-specific handlers. Normal internal-clock transfers can be validated locally with idle-high SI behavior when no peer is attached. External-clock transfers must wait for actual clock edges. Multiplayer/UART/GPIO/JOYBUS must not be approximated as normal-mode loopback. A frontend-independent link endpoint will be a separate later integration boundary.

Hardware references and the detailed implementation constraints are recorded in `PHASE1_CORE_AUDIT.md`. Phase 2 remains blocked until the core audit and critical hardware gates are sufficiently complete. Overall project estimate remains 15%.


## Current Phase 1 checkpoint — normal SIO transfer engine — 2026-12-04

The first normal-mode SIO implementation is on `main`:
- Register decoding for SIODATA8, SIODATA32, SIOCNT and RCNT.
- Normal 8-bit/32-bit transfers with both documented internal clock rates and scheduler completion events.
- No-peer receive behavior uses idle-high SI (all received bits are one); external-clock transfers wait for real peer clock edges.
- Start-bit clearing and optional serial IRQ are implemented.
- Serial state has its own versioned save-state field; the immediately previous save-state layout is migrated explicitly.
- Tests cover register windows, timing, 8-bit IRQ completion, 32-bit fast completion without IRQ, external-clock persistence and mode guards.

This is only the first SIO slice. Multiplayer, UART, GPIO pin semantics, JOYBUS and peer-to-peer clock/data exchange remain Phase 1 work. Phase 2 remains blocked. Overall project estimate remains 15%.

CI for commit `6e44ac3` has passed workspace check, full tests and debugger-feature check on Ubuntu; macOS/Windows were still in progress at the time this note was written. The preceding code slice (`9764d7e`) passed all three platforms. No local Cargo run was available. Development remains directly on `main`, with no open PRs or issues.


## Phase 1 checkpoint — SIO normal modes and GPIO input — 2026-12-04

SIO progress on `main` now includes normal 8-bit/32-bit transfers and a first GPIO implementation:
- Normal 8/32-bit mode register decoding, internal clock rates, scheduler completion, idle-high no-peer receive values, start-bit clearing and optional serial IRQ.
- External-clock normal transfers remain pending until an external clock source is integrated.
- GPIO RCNT directions and pin levels are modeled. Disconnected inputs are pulled high; `GameBoyAdvance::set_serial_gpio_inputs` lets a host/link adapter drive pins. Enabled SI high-to-low transitions request serial IRQ.
- External electrical pin levels are host state and reset to pulled-high when restoring a save state; internal RCNT and serial state are saved separately with legacy migration.
- Tests cover normal 8/32-bit transfers, external-clock pending behavior, save-state persistence, GPIO direction/readback and SI falling-edge IRQ.

The full CI run for commit `d55e9b0` passed workspace checks, all tests and debugger-feature checks on Ubuntu, macOS and Windows. CI: [47426043782](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47426043782).

Multiplayer, UART and JOYBUS remain unimplemented; GPIO still needs full external-device validation. Phase 1 is not complete and Phase 2 has not started. Overall project estimate remains 15%.


## Latest Phase 1 checkpoint — GPIO save-state boundary — 2026-12-04

Added an end-to-end regression test proving that GPIO RCNT mode and IRQ configuration survive save/load while host-provided external pin levels reset to disconnected pull-up defaults. The test exercises the public GameBoyAdvance and SysBus interfaces rather than private controller fields. Code commit: b0166d4.

The preceding GPIO implementation commit d55e9b0 passed the complete CI matrix on Ubuntu, macOS and Windows (workspace check, tests and debugger-feature check). The new regression test still requires CI validation. No local Cargo run was available. Phase 1 remains in progress; multiplayer, UART, JOYBUS and peer/link exchange remain outstanding. Phase 2 has not started. The conservative overall project estimate remains 15%.


## Latest Phase 1 SIO correction — 2026-12-04

Fixed incomplete I/O dispatch for the multiplayer serial data window: SIOMULTI2 and SIOMULTI3 (0x124/0x126) now reach SerialController along with SIOMULTI0/1. Added a regression test for all four receive slots in multiplayer mode without connected peers. Commits: dd3c6e7 and a81badd. This is register-window coverage, not a complete multiplayer transfer implementation. CI validation is pending and no local Cargo run was available. Phase 1 remains active; Phase 2 remains unstarted. Overall project estimate stays at 15%.


## Phase 1 checkpoint — multiplayer terminal status — 2026-12-04

The latest SIO follow-up corrects multiplayer-mode SIOCNT status handling: disconnected SI and SD input lines are modeled pulled high and exposed as read-only status bits; attempted writes cannot alter them. A focused regression test was added in commit [d89ad14](https://github.com/Likounsee/PeaceEmu-GB/commit/d89ad140c8feb730ace731657b24a409ffcaa82f), with the audit detail recorded in [PHASE1_CORE_AUDIT.md](PHASE1_CORE_AUDIT.md).

This does not complete multiplayer serial transfers or the SIO subsystem. Multiplayer payload exchange, player IDs, synchronized peer timing, UART and JOYBUS remain Phase 1 work. Phase 2 remains blocked. Overall project estimate remains 15%; this narrow register correction does not justify changing the project-level percentage. CI for the new code commit is not yet confirmed.


## Phase 1 checkpoint — multiplayer SIO register semantics — 2026-12-04

Two additional SIO register-level gaps are now covered on `main`:
- Multiplayer SIOCNT reads expose disconnected SI/SD input pins as pulled-high, read-only status bits; attempts to write those status bits or the read-only ID/error fields do not affect readback ([d89ad14](https://github.com/Likounsee/PeaceEmu-GB/commit/d89ad140c8feb730ace731657b24a409ffcaa82f)).
- The shared `0x0400012A` register now has a separate 16-bit `SIOMLT_SEND` latch in multiplayer mode, while normal 8-bit mode retains its own `SIODATA8` byte latch ([301c382](https://github.com/Likounsee/PeaceEmu-GB/commit/301c38246665fb4909a949c732a671f19927f883)).

Regression tests cover both behaviors. The serial state remains isolated in the outer versioned save-state payload, leaving legacy nested `IoDevices` serialization unchanged. These changes do not implement multiplayer transfer synchronization or a link endpoint. UART and JOYBUS are also still outstanding. Phase 1 remains active, Phase 2 remains blocked, and the overall project estimate remains 15%. CI for the latest code commit is pending.


## Phase 1 checkpoint — multiplayer idle semantics and save-state safety — 2026-12-04

The SIO multiplayer register audit has been extended beyond basic address decoding:
- Corrected disconnected SIOCNT status to SI=1 (child/non-parent) and SD=0 (no complete ready chain); the earlier note claiming both high was inaccurate and is superseded by the detailed correction in [PHASE1_CORE_AUDIT.md](PHASE1_CORE_AUDIT.md).
- SIOMULTI0..3 now have independent 16-bit read/write storage; SIOMLT_SEND remains independent of normal 8-bit SIODATA8.
- A disconnected child cannot start a transfer through the read-only slave Start/Busy bit, avoiding a permanently busy controller with no scheduled completion.
- Added SaveStateV8 migration for the prior serialized SerialController layout and an integration round-trip test for the multiplayer send and four receive registers.

Relevant code commits: [e48ae58](https://github.com/Likounsee/PeaceEmu-GB/commit/e48ae58e34f85a05f825e53a4ca66b1e4c8246b8), [0fd9e7b](https://github.com/Likounsee/PeaceEmu-GB/commit/0fd9e7b3903dc91d3b11f42f1e72e289c32e0621), [89b0841](https://github.com/Likounsee/PeaceEmu-GB/commit/89b084121faf9016f7047c1b1690b4698eeb93f9), [d2de70e](https://github.com/Likounsee/PeaceEmu-GB/commit/d2de70e2f4fb080033511734652eb36cb150482c), [7d35400](https://github.com/Likounsee/PeaceEmu-GB/commit/7d35400a43297be6e8a1965bc52aa48b63cc0e0f).

The full multiplayer cable protocol and synchronized multi-instance link endpoint remain unimplemented; UART and JOYBUS remain outstanding. Phase 1 stays active, Phase 2 stays blocked, and the global estimate remains 15%. CI for the latest code changes is pending; no completion claim is made before all platforms finish.


## Phase 1 checkpoint — multiplayer host endpoint — 2026-12-04

The backend now has an explicit host integration boundary for multiplayer SIO. The host can inject SI/SD readiness and player identity, observe the parent send word and busy state, mark child consoles busy, and deliver synchronized four-player receive words. Completion updates the four SIOMULTI registers, player ID/error status, clears busy, and requests the serial IRQ when enabled. External link status is intentionally not persisted and must be reattached after loading a save state.

Two-console integration tests exercise parent/child role status, the child busy transition, receive-word distribution, and IRQ completion. This is not yet a cycle-accurate cable implementation: host orchestration, transfer timing, disconnect/error edge cases, and stress tests remain open. UART and JOYBUS are still unimplemented. Phase 1 remains active; Phase 2 remains blocked; overall estimate remains 15%. CI for the latest code commit is pending.


## Phase 1 follow-up — multiplayer slave busy semantics — 2026-12-04

A further SIOCNT correctness issue was fixed: a child/slave's Start/Busy bit is read-only, so rewriting SIOCNT control/IRQ bits with Start=0 must not cancel an in-flight parent-driven receive. The controller now preserves the slave busy state until the host endpoint completes the transfer. The two-console test covers this sequence. See [PHASE1_CORE_AUDIT.md](PHASE1_CORE_AUDIT.md) and commits [5875cf4](https://github.com/Likounsee/PeaceEmu-GB/commit/5875cf455eec203431096c6cf1ba4ccb64f4814c), [221708f](https://github.com/Likounsee/PeaceEmu-GB/commit/221708f749e1d33e5ffc2f2bef8d2b324531ae77).


## Phase 1 follow-up — multiplayer save-state status

Multiplayer player ID and communication-error status now survive save/load because they are hardware-visible results of a completed transfer. External SI/SD line levels remain host-owned and reset to disconnected defaults on restore. A new SaveStateV9 migration preserves compatibility with the immediately previous receive-slot layout; SaveStateV8 migration remains in place. The round-trip test verifies send/receive data, player ID, error status, and external-line reset. See [PHASE1_CORE_AUDIT.md](PHASE1_CORE_AUDIT.md) and commits [1d6e827](https://github.com/Likounsee/PeaceEmu-GB/commit/1d6e827d4c8e93dc5b355db1e61b68cb9be4ab03), [cb0bafc](https://github.com/Likounsee/PeaceEmu-GB/commit/cb0bafcf0fc0a1aa0d2456473d30bf9e34707225), [70d6ab3](https://github.com/Likounsee/PeaceEmu-GB/commit/70d6ab3a8cc6912db99ae72b3f253629c5d8fdc7).


## Latest checkpoint — 2026-12-04 — multiplayer test correction and UART audit

- Current development remains **Phase 1: GBA core audit and hardware hardening**. Phase 2 has not started; the multiplayer link timing/protocol, UART, JOYBUS, broad compatibility matrix and remaining hardware validation still block the Phase 1 exit criteria.
- Fixed three multiplayer regression fixtures that wrote the shared SIOMLT_SEND/SIODATA8 address before selecting multiplayer mode in SIOCNT. The hardware register is mode-dependent, so the fixtures now select multiplayer mode first, write the local send word, then start the parent transfer. Commit: [5e549d5](https://github.com/Likounsee/PeaceEmu-GB/commit/5e549d52fa3d3a1aa8677c2ba7ab95b01d52c796).
- CI run [47431879949](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47431879949) passed workspace check, full workspace tests and debugger-feature check on Ubuntu, macOS and Windows.
- Added the UART hardware audit and implementation contract to [PHASE1_CORE_AUDIT.md](PHASE1_CORE_AUDIT.md), based on the Nintendo AGB Programming Manual §13.3 and GBATEK. UART remains unimplemented; no runtime behavior is claimed.
- The overall project estimate remains **15%**. The test-fixture correction and documentation audit improve confidence and reduce uncertainty, but do not yet justify increasing the hardware-accuracy or integration completion estimates.
- Development continues directly on `main`; no new branches or pull requests were created. The repository currently has no open pull requests or issues.


## Phase 1 follow-up — initial UART runtime layer — 2026-12-04

The UART work has moved beyond the hardware-only audit. The serial controller now has separate UART data registers, four-byte TX/RX FIFOs, FIFO status, overrun/frame-error state, SIOCNT error read-to-clear, baud/data-width/parity configuration, CTS gating, host byte transport methods and save-state round-trip coverage. Byte-wide SIODATA8 access was made side-effect-safe, and FIFO mode must be entered after selecting UART mode with FIFO disabled.

This is an initial host-assisted UART layer, **not cycle-accurate UART**: frame bit generation/sampling, parity calculation, baud-timed scheduler edges and full pin-level integration remain outstanding. The full audit and implementation limitations are recorded in [PHASE1_CORE_AUDIT.md](PHASE1_CORE_AUDIT.md).

Commits: [7e1f998](https://github.com/Likounsee/PeaceEmu-GB/commit/7e1f9980924ce91d4cbb0efd2f3b10e6ecd8acca), [23f85d2](https://github.com/Likounsee/PeaceEmu-GB/commit/23f85d2a29396868b5ed63b453b38fa39acd471b), [3008d3b](https://github.com/Likounsee/PeaceEmu-GB/commit/3008d3b677010592bd0680a972ac897ee0928846), [98de71a](https://github.com/Likounsee/PeaceEmu-GB/commit/98de71abf2f14dfeccac5d26bccc126d2ed677a8), [f60fcda](https://github.com/Likounsee/PeaceEmu-GB/commit/f60fcda401d53105ddeed7e79c8a7afa42514c92), [a0b2e8b](https://github.com/Likounsee/PeaceEmu-GB/commit/a0b2e8b4376ccd8b825f5f548e363eee16497a77), [5ef8e30](https://github.com/Likounsee/PeaceEmu-GB/commit/5ef8e304e9916fce1a84d4d122b6f1c3faf06a17).

CI run [47433760986](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47433760986) is pending with no jobs assigned yet. No validation is claimed for this UART batch until a complete CI run passes. Phase 1 remains active; Phase 2 remains blocked; overall estimate remains 15%.


## Phase 1 checkpoint — UART mode foundation validated — 2026-12-04

The initial UART runtime layer is now committed and passes the full three-platform CI. It models the separate UART SIOCNT mode, non-FIFO TX/RX holding registers, bounded four-byte TX/RX FIFOs, status/full-empty behavior, RX overrun and frame-error flags, read-to-clear error status, 7/8-bit masking, baud/parity configuration, CTS gating, TX in-flight completion, FIFO threshold IRQ behavior, byte-wide SIODATA8 access and UART FIFO save-state round trips. Host transport methods expose byte dequeue/receive and CTS/configuration to the frontend adapter.

A mode-decode defect was caught by CI and corrected: SIOCNT bits 12–13 select UART, and bit 7 must remain intact as the 7/8-bit data-width selector. The final validation run [47435255379](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47435255379) is green on Ubuntu, Windows and macOS, with **291 core tests passed and 0 failed** on each platform, plus workspace and debugger-feature checks.

UART remains **partially implemented**, not cycle-accurate: core-side SC/SI bit sampling/generation, baud-derived scheduler events, parity generation/validation, complete pin-level peer integration and disconnect timing remain outstanding. Multiplayer cable synchronization and JOYBUS are also still open. See [PHASE1_CORE_AUDIT.md](PHASE1_CORE_AUDIT.md) for the exact implemented boundary and remaining work.

The project remains in **Phase 1**. Phase 2 has not started. Overall estimate remains **15%** because the validated UART register/FIFO layer is only one part of hardware fidelity, and broad ROM compatibility and frontend integration remain unproven.


## UART follow-up: TX and mode-transition correctness

A second UART hardening pass corrected the lifetime of the non-FIFO send-full flag, prevented multiple bytes from being dequeued while one frame is in flight, and enforced Nintendo's requirement that both UART send and receive enables be cleared before leaving UART mode. RCNT mode changes are now guarded too, and UART bit 7 is preserved during RCNT writes. New regression tests cover these transitions and in-flight save-state restoration.

This follow-up is committed on `main`. Although the immediate CI run for the final test commit [3cd284b](https://github.com/Likounsee/PeaceEmu-GB/commit/3cd284bcd13afeae0867098af33594af518e0d8e) failed, the later full CI run [47443607551](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47443607551) passed on Ubuntu, Windows and macOS at commit `3cc20f7`, which includes these UART changes. UART remains host-assisted and not cycle-accurate; Phase 1 remains active, Phase 2 remains blocked, and the overall estimate stays at 15% pending full hardware and compatibility validation.


## Phase 1 follow-up — JOYBUS data-byte order — 2026-12-05

Added a regression assertion for the non-zero JOYBUS Data Read payload: a JOY_TRANS value of `0x12345678` must be returned as `78 56 34 12`, following the byte sequence in Nintendo's JOYBUS transfer table. The test uses the word-write path so it also checks the send-status flag in the response before the command clears it. The inverse Data Write mapping was already covered.

Code commit: [31e6e4b](https://github.com/Likounsee/PeaceEmu-GB/commit/31e6e4bc633ac3fb1bb94cbf1caad4312d69a8f7). The byte-order test is validated by CI run [47444530583](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47444530583), green on Ubuntu, macOS and Windows. A further Type/Status Request test was added in commit [51e19be](https://github.com/Likounsee/PeaceEmu-GB/commit/51e19be478933d587209670f0ccd69117b0f7f8f); CI run [47445733661](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47445733661) subsequently passed on Ubuntu, Windows and macOS. A follow-up test now also verifies that the host API rejects commands outside JOYBUS mode (commit `1fa5dc4`); its CI run [47446070259](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47446070259) passed workspace check, full workspace tests and debugger-feature check on Ubuntu, Windows and macOS. Phase 1 remains active; Phase 2 has not started. The overall project estimate remains 15%.


## Phase 1 follow-up — debugger keypad polling — 2026-12-05

Implemented the previously empty debugger-only `GameBoyAdvance::key_poll`: it now samples the frontend-updated KEYINPUT state through the existing KEYCNT rising-edge IRQ detector. A regression test verifies that a configured keypad IRQ is raised once on the press edge and is not raised again while the key remains held.

Code commits: [398a2fe](https://github.com/Likounsee/PeaceEmu-GB/commit/398a2fecdd3d6ad466ebf20a18b4caf2cf785921) and [5192980](https://github.com/Likounsee/PeaceEmu-GB/commit/5192980e32d4d8613161cd8359b886ad93525aea). CI run [47446658247](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47446658247) passed workspace check, all workspace tests and debugger-feature compilation on Ubuntu, Windows and macOS. The workflow has now been strengthened with an explicit `cargo test -p rustboyadvance-core --features debugger` step (commit [11bfeab](https://github.com/Likounsee/PeaceEmu-GB/commit/11bfeab9d6e20c9eed31af7f30208b7ed592ed4f)) so the feature-gated keypad regression is actually executed. CI run [47446990801](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47446990801) passed workspace check, default tests, debugger-feature compilation and debugger-feature tests on Ubuntu, Windows and macOS. The debugger-feature test suite reported 308 core tests passed and 0 failed on each platform; the new keypad-polling regression is confirmed in all three logs. Phase 1 remains active; Phase 2 has not started.


## Phase 1 checkpoint — EEPROM test isolation — 2026-12-05

- Reworked EEPROM tests to generate per-test temporary save paths using a process ID plus an atomic counter. The helper removes stale paths before use, avoiding collisions between repeated/parallel test runs.
- Removed the misleading TODO from the EEPROM protocol test: it already seeds a `BackupFile::new(size, None)` in-memory backing store, so no filesystem-backed initialization API was needed. Removed the no-op flush from that fixture.
- Commit [a08d264](https://github.com/Likounsee/PeaceEmu-GB/commit/a08d264aae02a8ec344373aa254dec24c55257dc).
- CI run [47527636322](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47527636322) passed workspace check, workspace tests, debugger-feature check and debugger-feature tests on Ubuntu, macOS and Windows. Each platform reported 303 default core tests and 308 debugger-feature core tests passing, with zero failures.
- A follow-up style-only commit [afe6c17](https://github.com/Likounsee/PeaceEmu-GB/commit/afe6c17c815224f71561913871375d086c88ae11) removed four redundant parentheses around JOYBUS register patterns. It changes no behavior and has not had a separate CI run.
- Phase 1 remains active; Phase 2 has not started. The unresolved CPU/DMA open-bus hardware rules and bit-level UART/link timing still require authoritative hardware traces or reproducible tests. Overall project estimate remains 15%.


## Phase 1 checkpoint — CPU breakpoint save-state policy — 2026-12-05

Clarified that hardware/GDB breakpoints belong to the debugger session rather than the emulated machine. Loading a save state into an existing CPU retains its active breakpoint configuration; constructing a fresh CPU from a save state starts without breakpoints. Removed the misleading TODO that implied they should be serialized and added a regression test for both paths. Commit: [5e1e0d0](https://github.com/Likounsee/PeaceEmu-GB/commit/5e1e0d0d10f832c28240ed8c6b5fff6eec231b61). CI validation is pending. The EEPROM fixture cleanup from [a08d264](https://github.com/Likounsee/PeaceEmu-GB/commit/a08d264aae02a8ec344373aa254dec24c55257dc) is also reflected as resolved in the phase 1 audit. Phase 1 remains active; Phase 2 has not started; overall project estimate remains 15%.


## Phase 1 checkpoint — debugger register decoding — 2026-12-05

Completed the debugger register-name TODO: all ARM registers now accept their numeric names `r0` through `r15`, while the existing ABI aliases `fp`, `ip`, `sp`, `lr` and `pc` remain supported. Parsing no longer allocates a temporary vector for each lookup. Added tests for every numeric register, all aliases, and malformed/out-of-range names. Commit: [424e2a9](https://github.com/Likounsee/PeaceEmu-GB/commit/424e2a9a12db22d85b8048ac3bd726beda44cad7). CI validation is pending.


## Phase 1 checkpoint — PPU brightness coefficient clamp — 2026-12-05

Fixed a PPU arithmetic edge case in both brightness increase and decrease: BLDY's 5-bit EVY field is clamped to the hardware maximum of 16 before interpolation, preventing values 17..=31 from underflowing the complementary coefficient. Added a regression test covering every out-of-range value for both effects.

Code commit: [f7fb566](https://github.com/Likounsee/PeaceEmu-GB/commit/f7fb566b43dee5fcb6c60c868c8f696f9f125645). CI run [47529265541](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47529265541) passed workspace check, full workspace tests, debugger-feature check and debugger-feature tests on Ubuntu, Windows and macOS. Phase 1 remains active; Phase 2 has not started. The overall estimate remains 15% because this is one targeted PPU correction, not broad ROM compatibility evidence.


## Phase 1 checkpoint — OBJ 8bpp tile-number alignment — 2026-12-05

Corrected OBJ tile-base calculation for 8bpp sprites: 2D mapping ignores tile-number bit 0 and aligns the base down to an even tile number, while 1D mapping preserves the supplied 32-byte tile index. Both normal and affine OBJ rendering use the shared calculation. Added a regression test that verifies the different address rules with distinct tile data.

Code commits: [6ec3bc9](https://github.com/Likounsee/PeaceEmu-GB/commit/6ec3bc9c2640c35931dd676050ca8262e7d772df), [ae61128](https://github.com/Likounsee/PeaceEmu-GB/commit/ae6112880e11a2d1499b4e8215a3f65d0f8d9413). CI run [47529690099](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47529690099) is queued/pending. The earlier run [47529673673](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47529673673) was cancelled/superseded before completion, so validation is not claimed yet. Phase 1 remains active; Phase 2 has not started; overall estimate remains 15%.


## Phase 1 checkpoint — OBJ scanline rendering budget — 2026-12-05

Added hardware-based OBJ evaluation limits. Each visible scanline has a 1226-cycle OBJ budget normally and 954 cycles when DISPCNT bit 5 disables OBJ processing during H-Blank. Normal sprites cost their horizontal pixel width; affine sprites cost 10 plus twice their horizontal bounding-box width. Affine double-size sprites use the doubled bounding box. Vertically intersecting off-screen objects still consume budget, and once the next OAM entry cannot fit, later entries are not rendered. The calculation is performed in OAM order.

Added regression tests for off-screen sprite budget consumption, both H-Blank modes, budget exhaustion, normal/affine 8bpp tile alignment, and cycle costs matching Nintendo's table. Hardware basis: Nintendo AGB Programming Manual v1.22, §6.3.1, pp.59–60: https://mutantstargoat.com/~nuclear/tmp/gba_prog_manual.pdf#page=59.

Implementation commits: [76173be](https://github.com/Likounsee/PeaceEmu-GB/commit/76173bed98ef23281382e500951b18e72d74ffbb), [4001796](https://github.com/Likounsee/PeaceEmu-GB/commit/4001796887d68b36c6bf0fd2b244a35684800e21), [a7d5881](https://github.com/Likounsee/PeaceEmu-GB/commit/a7d58812e558f5c7fdff5e922e5c1d4597416f2e). CI validation of the combined source is pending. Phase 1 remains active; Phase 2 has not started; overall project estimate remains 15%.
