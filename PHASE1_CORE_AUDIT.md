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

   **mGBA DMA-to-CPU open-bus reference model (source-level trace):** The current upstream `src/gba/memory.c` `GBALoadBad` path returns the shared `gba->bus` when DMA is active or when the CPU PC has advanced from the captured `dmaPC` by exactly one instruction (ARM: 4 bytes, Thumb: 2 bytes); otherwise it returns instruction prefetch. In `src/gba/dma.c`, `GBADMAUpdate` captures `dmaPC` when it schedules the active DMA, while `GBADMAService` marks DMA active, transfers through a per-channel `info->latch`, and copies the transferred value into the shared `gba->bus`. This is a materially richer model than copying one channel latch into `CpuOpenBusLatch`: it has two distinct states (per-channel retained DMA source latch and shared bus residue), a DMA-start PC, and an instruction-distance qualification. Hades DMA latch test 4 is consistent with investigating this path, but its extra-NOP hardware discrepancy means the PC/timing boundary still needs to be characterized before porting it. Relevant source: [mGBA memory.c](https://github.com/mgba-emu/mgba/blob/master/src/gba/memory.c) and [mGBA dma.c](https://github.com/mgba-emu/mgba/blob/master/src/gba/dma.c); hardware-oriented test: [Hades dma-latch.c](https://github.com/hades-emu/Hades-Tests/blob/master/source/dma-latch.c). Treat mGBA as a concrete implementation reference, not as the hardware specification. The shared DMA bus residue and DMA-start PC are now modeled and persisted independently, with unit coverage for the one-instruction PC-distance predicate. Next validate the exact visibility window against Hades and a hardware-backed oracle before connecting this state to CPU invalid reads. Do not merge this state into the four per-channel source latches.

**Shared DMA bus state groundwork:** PeaceEmu now keeps a global 32-bit DMA bus residue separately from the four per-channel source latches and the CPU's `OldLO`/`OldHI` lanes. Each completed DMA store records the transferred value; 16-bit transfers replicate the halfword across both lanes, matching the current mGBA `GBADMAService` behavior. When a scheduler event transitions DMA from idle to pending, the CPU PC is captured independently. The save-state format persists this residue and PC, while the immediately previous current format migrates with a zero residue and no captured PC. A pure predicate and tests characterize mGBA's exact one-instruction PC delta (ARM +4, Thumb +2), including wraparound. **This is infrastructure and a testable reference model only:** `read_invalid` does not yet consume the shared residue, because Hades test 4 still has an unresolved hardware timing discrepancy around an extra NOP. The CPU visibility rule is intentionally not enabled until that boundary is validated.

**CPU store-side lane audit:** The current `MemoryInterface::store_8`, `store_16`, and `store_32` paths add their normal bus cycles and dispatch to `write_8`/`write_16`/`write_32`, but do not update `CpuOpenBusLatch`. This is a real modeling omission relative to the qualitative observation in mGBA issue #1575 that IWRAM Thumb data reads/writes can affect the open-bus fragments. The available issue description and GBATEK text do not specify a reproducible mapping from each store width/address/value to OldLO/OldHI, nor whether the value is the CPU write-data value, an aligned/rotated bus value, or a pipeline-dependent fragment. Therefore this audit confirms the missing store-side hook, not the correct hardware semantics. Keep the implementation unchanged until a test ROM with source and expected hardware output isolates byte/halfword/word stores, address alignment, and the subsequent invalid read. Do not simply mirror the read-side `update_word` behavior for all stores.

   **Upstream evidence boundary:** mGBA issue #1575 links the `openbuster.gba` test ROM and reports that Thumb IWRAM data reads/writes can affect the observed open-bus fragments, while each instruction prefetch replaces only one halfword. The mGBA correction commit `6b94a440` changes the ordering of the two IWRAM Thumb fragments, but explicitly leaves prefetch clobbering unmodeled. GBATEK documents that `LDR` data can replace `OldLO`/`OldHI` and that DMA may theoretically alter them, but does not define a deterministic lane/value rule for CPU stores or DMA. The Hades `dma-latch.c` tests confirm per-channel DMA latches and the special unmapped-I/O prefetch case. Its fourth test proposes DMA-to-CPU open-bus propagation but explicitly flags an unresolved real-hardware timing discrepancy around an extra NOP. CPU store-side latch effects and DMA-to-CPU lane clobbering therefore remain unimplemented pending reliable hardware traces or reproducible test-ROM results. References: [mGBA issue #1575](https://github.com/mgba-emu/mgba/issues/1575), [mGBA correction commit](https://github.com/mgba-emu/mgba/commit/6b94a44059f9c6fe1452b92624d76afaba316ab6), [openbuster test ROM](https://github.com/fleroviux/openbuster/releases/download/0.1/openbuster.gba), [Hades DMA latch tests](https://github.com/hades-emu/Hades-Tests/blob/master/source/dma-latch.c). No third pipeline slot or synthetic `$+6` fetch has been added.
**Timer/FIFO DMA-to-CPU open-bus trace (Hades test 4):** The test source is now inspected instruction by instruction. It configures DMA1 in special-timing/repeat mode with fixed source and destination, points the destination at FIFO A, starts Timer 0 at `0xFFFF`, executes four NOPs (with a fifth NOP explicitly marked as hardware/emulator-sensitive), then performs an ARM `LDR` from unmapped I/O at `0x04000FF0`. The expected value is the source word `0xFEEDC0DE`. In PeaceEmu's current call graph, TimerOverflow is handled by `GameBoyAdvance::handle_events`, which lets the timer notify the DMA controller; the DMA channel then calls `dma_load_32` for the source and `dma_store_32` for FIFO A. The source read updates that channel's DMA latch, while the FIFO write goes through the generic I/O write path and does not update `CpuOpenBusLatch`. The subsequent CPU invalid read goes through `read_invalid`, which currently returns the CPU prefetch-derived value and does not consult the new shared DMA residue. The transfer now records its residue independently; CPU visibility remains intentionally disabled pending hardware timing validation. This establishes a concrete implementation gap against the *proposed* DMA-to-CPU propagation behavior, but it does not yet establish a safe hardware correction: the Hades test itself explicitly reports a real-hardware discrepancy depending on the extra NOP, and its comment describes the expected bus value as a hypothesis. Do not bridge the DMA and CPU latches or change timing until that sequence is reproduced on hardware or supported by an independent, timing-specific hardware trace. The source fixture is [Hades `dma-latch.c`](https://github.com/hades-emu/Hades-Tests/blob/master/source/dma-latch.c); the broader IWRAM lane evidence remains [mGBA issue #1575](https://github.com/mgba-emu/mgba/issues/1575). 

3. **Memory mirroring is partially validated.** Regression coverage checks EWRAM and IWRAM byte, halfword and word accesses across physical-memory mirror boundaries. GPU tests now cover PALRAM/OAM 1 KiB mirrors, VRAM's 32 KiB upper-aperture mirror, byte-write restrictions, and consistent CPU/debugger VRAM reads. Additional PPU mapping and access-phase tests remain necessary.
4. ~~Scheduler unchecked access needs an invariant audit.~~ **Resolved:** STOP wakeup now restores the run-limit event, and the CPU run loop reads the next timestamp through a safe `Option`-returning accessor.

### Medium priority

5. ~~Debugger keypad polling is incomplete.~~ **Resolved at the core polling boundary:** `GameBoyAdvance::key_poll` now samples the frontend-updated KEYINPUT state through the same rising-edge checker used by normal emulation, so debugger polling raises an enabled KEYCNT IRQ immediately and does not duplicate it on the next run slice. The frontend remains responsible for supplying key state. A debugger-feature regression test was added. The CI workflow now includes a dedicated `cargo test -p rustboyadvance-core --features debugger` step so this test is executed on all three platforms. CI run [47446990801](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47446990801) passed workspace check, default workspace tests, debugger-feature compilation and debugger-feature core tests on Ubuntu, macOS and Windows. The debugger-feature test run reports **308 core tests passed, 0 failed** on each platform; the new `debugger_key_poll_raises_keypad_irq_once_per_condition_edge` test is present in all three job logs.
6. ~~CPU breakpoints are not serialized.~~ **Resolved by explicit policy and regression coverage:** hardware/GDB breakpoints are debugger-session configuration, not emulated machine state, so they are intentionally excluded from save states. Restoring a save state into an existing CPU preserves its current breakpoint configuration; constructing a fresh CPU from a save state starts with no breakpoints. The stale TODO implying that breakpoints should be serialized was removed. Test: `hardware_breakpoints_are_debugger_session_state_not_save_state`.
7. ~~EEPROM test fixture cleanup.~~ **Resolved:** the EEPROM SPI protocol test seeds the existing in-memory `BackupFile::new(size, None)` backing store directly, with no filesystem dependency. The misleading TODO and no-op flush were removed. The three persistent-file fixtures use unique process/counter-based temporary paths. See the 2026-12-05 EEPROM checkpoint below.
8. **Hardware-accuracy coverage is incomplete.** DMA, timers, interrupts, audio, PPU and bus behavior still need a broader set of documented hardware tests and legal homebrew/test-ROM fixtures.

## Validation policy

- Do not claim hardware accuracy from successful compilation alone.
- Keep the upstream implementation intact unless a specific defect is demonstrated.
- Add a regression test with every correctness fix where practical.
- Verify formatting, workspace compilation, workspace tests and the optional debugger feature in CI.
- Cross-platform CI and real-game compatibility testing remain separate release requirements.

**DMA-start PC capture timing (scheduler audit):** Immediate-start DMA captures `self.cpu.pc` in the CPU memory-interface path while the CNT_H enable write is processed, before the three-cycle activation delay. The later `DmaActivateChannel` event preserves that write-time PC. For Timer0 → Direct Sound FIFO DMA, `GameBoyAdvance::handle_events` samples the PC after dispatching `TimerOverflow` and running `Timers::handle_overflow_event`, which refills the FIFO and queues the DMA request. This is a callback-dispatch PC, not necessarily the PC at the nominal timer deadline. mGBA's `GBADMAUpdate` records `dmaPC` when scheduling an active DMA request; the FIFO callback path also samples from the timer/audio event handler. Keep these timing paths distinct: immediate DMA is write-time, while timed FIFO DMA is event-dispatch-time. Do not connect `dma_start_pc` to CPU open-bus reads until the instruction-executing Hades fixture establishes the PC delta at the invalid load.

**Instruction-executing Hades FIFO fixture:** `timer_fifo_dma_executes_real_arm_nops_before_invalid_io_load` executes the Hades assembly setup from IWRAM: literal loads for TM0CNT and `0x04000FF0`, MOV of the reload value, STRH of the reload, MOV #0x80, STRH to enable Timer0, then four or five NOPs and the invalid LDR. The test uses the real CPU pipeline, timer callback, FIFO DMA controller and transfer path. After the first FIFO request is queued, the fixture disables Timer0 to isolate one burst; this is deliberate instrumentation and not a byte-for-byte reproduction of the continuously running timer. It asserts the dispatch PC lies in the actual instruction sequence and records the invalid-load pipeline PC. The address `0x04000FF0` is outside the documented 1 KiB I/O register window (`0x04000000..=0x040003FF`). Previously, the system bus sent it to `IoDevices::read_16` and inherited the generic zero fallback. The system bus now detects accesses outside the ordinary I/O aperture and routes them through `read_invalid`, preserving CPU prefetch-based open bus. The undocumented mGBA debug-port aperture at `0x04000800` remains explicitly decoded, including its 64 KiB alias. The decoder tests cover 8/16/32-bit aperture boundaries and debug-port preservation. This is only the unused-address path: write-only registers inside the 1 KiB aperture still use their register-specific behavior, and the shared DMA residue is not yet exposed to CPU reads. GBATEK says a wholly unused/write-only 32-bit fragment behaves like unused memory, while a fragment with a readable lower halfword returns zero. The fixture still disables Timer0 after the first FIFO request to isolate one burst, so it does not claim Hades #4 passes.

### IWRAM open-bus data residue

PeaceEmu now keeps a dedicated 32-bit IWRAM data-bus residue, separate from the CPU's two prefetch/data halfword lanes and the four DMA source latches / shared DMA bus. IWRAM byte accesses replace only the addressed byte; halfword accesses replace only the selected halfword; word accesses replace the full residue. CPU instruction fetches, CPU data reads/writes, and DMA reads/writes to IWRAM update this state. Thumb open-bus reconstruction while executing in IWRAM consumes this dedicated residue for its OldLO/OldHI fragments.

This model follows the independently studied behavior described by the OpenBuster investigation and the implementation approach documented in JGenesis, without copying its code:
- mGBA issue #1575 reports that Thumb IWRAM data reads/writes can affect open-bus values because instruction prefetch overwrites only a halfword lane: https://github.com/mgba-emu/mgba/issues/1575
- mGBA's original fix changes the IWRAM Thumb fragment ordering, but does not model the full byte-preserving data residue: https://github.com/mgba-emu/mgba/commit/6900d130ae1fc082ac98c53213a4d31b1f9928fb
- JGenesis added a distinct iwram_open_bus latch, updates only the accessed bits for byte/halfword transactions, and reports that this passes all OpenBuster ROM tests: https://github.com/jsgroth/jgenesis/commit/fab6e2ccc60e492dd68b7f1e927b0829a6d80195

The PeaceEmu regression tests currently cover lane-preserving CPU stores, instruction fetches, CPU data reads, DMA reads/writes, non-IWRAM isolation, and save-state roundtrip/migration. The OpenBuster ROM itself has **not** yet been executed by PeaceEmu; do not treat these targeted tests as proof that the full ROM passes. Save-state format V6 stores the new residue; the previous V5 layout migrates with a zero-initialized IWRAM residue.

**Clarification after comparing the actual mGBA call sites:** For the Hades Timer0 → FIFO DMA case, PeaceEmu's capture is effectively at FIFO-request queue time, not a later CPU instruction boundary. `handle_events` dispatches `TimerOverflow`, the timer handler refills the FIFO and queues DMA, and `handle_events` samples `self.cpu.pc` immediately after that handler returns, before another CPU instruction can execute. In mGBA, the FIFO refill path in `audio.c` sets the DMA event and calls `GBADMAUpdate` synchronously from the same timer/audio callback; `GBADMAUpdate` samples `cpu->gprs[ARM_PC]`. Both therefore sample the PC at callback dispatch, although both may be late relative to the nominal timer deadline. The earlier wording that implied PeaceEmu sampled after the FIFO queue point was too strong and is corrected here.

A separate, real mismatch remains for **immediate-start DMA**: mGBA calls `GBADMAUpdate` while processing the DMA control-register write and records PC before the three-cycle start delay. PeaceEmu currently captures PC when the delayed `DmaActivateChannel` event is dispatched. Do not conflate this immediate-start difference with Hades #4, which is a timer-triggered FIFO DMA case. The Hades follow-up should execute the actual four/five NOP sequence and log the PC at the timer callback, DMA queue, first DMA unit, and invalid CPU load before changing any behavior.

**Immediate-start DMA PC capture corrected:** CPU writes that transition a DMA CNT_H register from disabled to enabled with timing mode NOW now capture the CPU PC in the memory-interface write path, before the hardware's three-cycle activation delay. The later DmaActivateChannel event no longer overwrites that write-time PC. The regression test verifies the three-cycle delay and proves that a changed PC at dispatch does not replace the original PC. Timer/VBlank/HBlank/FIFO requests continue to capture at their event callback queue point.


**Unused I/O address routing corrected:** The bus now distinguishes the 1 KiB hardware I/O aperture from unmapped addresses in the 0x04000000 page. Reads outside the aperture use CPU open bus, while the mGBA debug-port range remains separately decoded. Regression tests cover byte, halfword and word boundaries plus debug-port preservation. This does not yet model mixed readable/write-only 32-bit fragments within the aperture, nor DMA-to-CPU residue visibility. Reference: [GBATEK — Reading from Unused or Write-Only I/O Ports](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things).


**Extended WRAM wait-state register:** The 32-bit register at `0x04000800` is decoded and mirrored every 64 KiB. Its upper wait-state nibble updates EWRAM halfword/word cycle costs (default `0xD` remains 3/6 cycles). Encoding `0xF` is a hardware lock-up setting; this implementation retains the previous finite timing rather than overflowing the scheduler. The register is stored outside the serialized `IoDevices` layout and added to the current save-state envelope; the immediately previous format migrates with hardware default `0x0D000020`. **Still incomplete:** WRAM disable/swap behavior and undocumented bits are not implemented.

References: [GBATEK — GBA System Control](https://mgba-emu.github.io/gbatek/#gba-system-control); [mGBA I/O implementation](https://github.com/mgba-emu/mgba/blob/master/src/gba/io.c).


## Additional work — extended WRAM wait-state register

The register at `0x04000800` is a 32-bit I/O register mirrored at offsets ending in `0x0800` every 64 KiB across the I/O address region. PeaceEmu now decodes both halfwords, retains documented writable bits, and applies the upper wait-state nibble to EWRAM cycle tables. The hardware default `0x0D000020` preserves the existing 3-cycle halfword / 6-cycle word EWRAM timing; `0x0E000020` selects 2/4 cycles. The `0xF` encoding is documented as a lock-up setting; until the scheduler can represent a bus lock, the implementation retains the previous finite timing rather than overflowing cycle arithmetic.

The extended register value is kept out of the serialized `IoDevices` layout and appended to the current save-state envelope. The previous current layout is decoded as `SaveStateV6` and migrates with hardware default `0x0D000020`. Regression coverage exercises the base address, 64 KiB mirrors, EWRAM cycle changes, lock-up fallback and save-state round trip.

**Known incomplete behavior:** bit 0 (disable/remap of the 32 KiB and 256 KiB WRAM windows) and bit 3 (CGB boot-ROM behavior) are retained in the register but do not yet alter address decoding. GBATEK notes a possible swap of the low 32 MiB and WRAM address windows for bit 0, while also describing WRAM as disabled; this needs a hardware-backed test before choosing a mapping. Bit 5 is now implemented: when clear, the EWRAM address window mirrors the 32 KiB IWRAM backing store and uses IWRAM timing; when set, normal 256 KiB EWRAM and the selected wait-state timing are restored. DMA accesses use the same bus mapping because they pass through the shared read/write methods. This remains partial and does not close the Phase 1 memory-map audit.


## Timer register read/write masks

The `TMxCNT_H` control registers now mask reserved bits on writes and reads. Timers 1–3 retain bits 0–2 and 6–7 (`0x00C7`); Timer 0 retains only bits 0–1 and 6–7 (`0x00C3`) because count-up/cascade mode is explicitly unused on TM0. This also prevents stale reserved-bit values in legacy save states from leaking through register reads. Regression coverage writes all bits to all four timer controls and checks the per-timer masks. This closes a register-level correctness gap; it does not change timer scheduling or overflow timing. Reference: [GBATEK — GBA Timers](https://mgba-emu.github.io/gbatek/#gba-timers).


## Interrupt control register masks

The interrupt I/O register decoder now enforces the hardware bit layout: `IE` and `IF` expose only IRQ bits 0–13 (`0x3FFF`), and `IME` responds only to bit 0. Previously, any nonzero value written to IME enabled master interrupts, and reserved IE bits could be retained and read back. Regression coverage verifies reserved-bit masking, IF write-one-to-clear behavior, and that writing `0x0002` to IME does not enable IRQs while `0x8001` enables only bit 0. This is a register-level fix and does not change interrupt scheduling or exception entry.

Reference: [GBATEK — Interrupt Control](https://mgba-emu.github.io/gbatek/#gba-interrupt-control).


## WAITCNT and POSTFLG register masks

The GBA `WAITCNT` decoder now stores only writable GBA bits 0–12 and 14 (`0x5FFF`). Bit 13 is unused and bit 15 is a read-only cartridge-type signal; on a normal GBA it is not writable. Readback also applies the writable mask so stale serialized values cannot expose reserved bits. The `POSTFLG` write path now consumes only bit 0 instead of treating any nonzero halfword as true; byte and halfword writes are covered. Regression tests exercise reserved WAITCNT bits and POSTFLG values with only reserved bits set.

References: [GBATEK — WAITCNT](https://mgba-emu.github.io/gbatek/#gba-system-control), [GBATEK — POSTFLG](https://mgba-emu.github.io/gbatek/#gba-system-control).




## Extended WRAM control register bit masks

The `0x04000800` register's low halfword retains bits 0–3 and 5 (`0x002F`): bit 0 is associated with WRAM remapping/disable behavior, bits 1–3 are undocumented/read-write fields, bit 4 is unused, and bit 5 controls the 256 KiB EWRAM mapping. The high halfword retains bits 8–15 (`0xFF00`), corresponding to register bits 24–31: bits 24–27 select EWRAM wait states, while bits 28–31 are undocumented but documented as read/write-able. Bits 16–23 are unused.

The implementation now names and unit-tests these low/high halfword masks independently. This is a register-storage/readback guarantee only: the low control bits still do not remap or disable memory. GBATEK describes the intended mapping, while mGBA's issue #1276 explicitly notes that its wait-state implementation did not add low-bit remapping. Do not infer the exact address routing from the stored register value alone; implement it only with dedicated bus mapping tests covering CPU and DMA accesses, BIOS protection, aliases, and save-state restore.

References: [GBATEK — Internal Memory Control](https://mgba-emu.github.io/gbatek/#gba-system-control), [mGBA issue #1276](https://github.com/mgba-emu/mgba/issues/1276).


## Extended WRAM enable mapping (bit 5)

The extended memory-control register's bit 5 selects whether the 256 KiB EWRAM window is enabled. When clear, accesses in `0x02000000–0x02FFFFFF` now read/write the 32 KiB IWRAM backing store using the IWRAM mirror mask; when set, they use the EWRAM backing store and the wait-state nibble. The EWRAM cycle-table entries switch to one-cycle IWRAM timing while the mirror is active and are recalculated from the wait-state nibble when EWRAM is re-enabled. The same mapping is used by CPU and DMA because both paths use the shared bus read/write implementation. IWRAM open-bus residue tracking also treats the disabled-EWRAM window as IWRAM, including selecting the IWRAM Thumb `OldLO`/`OldHI` lanes when executing from the mirrored EWRAM address window.

Regression tests cover the bit-5 enable predicate, IWRAM Thumb open-bus lane selection, and timing transitions (disabled 1/1 cycles, default enabled 3/6 cycles, fast enabled 2/4 cycles). An end-to-end `GameBoyAdvance`/`SysBus` regression test now covers CPU 8/16/32-bit reads and writes, 32 KiB IWRAM mirror wraparound, DMA source/destination accesses, preservation of physical EWRAM and re-enabling EWRAM. It passed the full three-platform CI run [47286745796](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47286745796). Broader WRAM remapping tests remain necessary.

Bit 0 remains deliberately unresolved: GBATEK describes it as disabling both WRAM windows and includes an endrift note about swapping `0x00000000–0x01FFFFFF` with `0x02000000–0x03FFFFFF` while retaining BIOS protection. Those descriptions are not sufficiently precise to implement safely without a hardware-backed test. Bit 3 is documented as disabling the CGB boot ROM; its GBA relevance also remains unverified.

References: [GBATEK — Internal Memory Control](https://mgba-emu.github.io/gbatek/#gba-system-control), [GBATEK archived technical notes](https://archive.ph/Ws1cO).


## End-to-end validation added — 2026-12-04

Commit `02965a7` adds `disabled_ewram_routes_cpu_and_dma_accesses_to_iwram_backing` to the real `GameBoyAdvance` test fixture. It verifies that, with extended WRAM control bit 5 clear, CPU byte/halfword/word stores and loads through the EWRAM window reach the IWRAM backing bytes; the mapping wraps at the 32 KiB IWRAM boundary throughout the EWRAM page; DMA stores and loads use the same mapping; and physical EWRAM contents remain unchanged. Re-enabling bit 5 restores access to the independent EWRAM backing store. This closes the previous gap where only helper predicates and timing tables were tested. It does not validate the unresolved bit-0 remap/disable behavior or establish real-hardware fidelity for undocumented WRAM control bits.

Validation status for this test: GitHub Actions run [47286553511](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47286553511) was started for Ubuntu, macOS and Windows. All three jobs were still in progress at the time this note was written; do not treat the test as passing until the run completes.


## Write-only DMA I/O reads — 2026-12-04

GBATEK's “Reading from Unused or Write-Only I/O Ports” rule says that a fully write-only 32-bit fragment behaves like unused memory, while a 32-bit read whose lower halfword is readable returns zero. The DMA source/destination address registers are write-only, DMA count registers read as zero, and DMA control halfwords remain readable. The system-bus CPU read path now applies these rules to the DMA register block: 16-bit reads from SAD/DAD use the CPU's existing open-bus reconstruction, 32-bit reads beginning at SAD/DAD use the same open-bus path, and reads beginning at CNT_L return zero. CNT_H reads retain the existing per-channel reserved-bit mask. This prevents CPU reads from leaking the DMA controller's internal SAD/DAD register storage.

Regression test `cpu_reads_from_write_only_dma_address_registers_use_open_bus` exercises both SAD and DAD, both halfword lanes, word reads, and zero-valued CNT_L reads using the real CPU prefetch state. This does **not** solve DMA transfer residue becoming visible to CPU reads; the Hades timer/FIFO timing discrepancy remains unresolved, so the shared DMA residue is still deliberately not connected to CPU open-bus reads.

Reference: [GBATEK — Reading from Unused or Write-Only I/O Ports](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things).


## DMA I/O byte-read semantics — 2026-12-04

The CPU byte-read path previously bypassed the DMA-specific I/O read decoder, even though halfword and word reads had already been corrected. As a result, byte reads from write-only DMA source/destination registers could expose the controller's internal address storage. The byte-read path now applies the same register classes: SAD/DAD byte reads select the corresponding byte from the CPU's open-bus value (including the address lane rotation), CNT_L reads zero, and CNT_H byte reads apply the channel-specific read mask before selecting the low/high byte. DMA3 retains its extra Game Pak DRQ read bit.

Regression test `cpu_byte_reads_from_write_only_dma_registers_use_open_bus` covers all four byte lanes of DMA0 SAD/DAD, both CNT_L bytes, both CNT_H bytes for DMA0 and DMA3, and the respective control masks. CI run [47287246342](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47287246342) passed workspace check, workspace tests and debugger-feature check on Ubuntu and macOS; Windows was still running at the latest status update. The earlier 16/32-bit DMA I/O handling passed all three platforms in run [47286745796](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47286745796).

Hardware basis: GBATEK states that accesses smaller than 32 bits are obtained from the 32-bit open-bus value by address-dependent rotation and width extraction, and that a fully write-only I/O word such as DMA SAD behaves like unused memory. See [GBATEK — Unpredictable Things](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things) and [GBATEK — DMA registers](https://oafc.anod.cc/man).


## PPU write-only register reads — 2026-12-04

The I/O register map in `iodev.rs` labels the following PPU registers as write-only, but `IoDevices::read_16` previously returned their internal state: BG0–BG3 horizontal/vertical offsets, BG2/BG3 affine matrix coefficients and reference-point halves, WIN0H/WIN1H/WIN0V/WIN1V, MOSAIC and BLDY. The Direct Sound FIFO A/B ports are also write-only. The SysBus now intercepts those reads before they reach the device implementation and returns the CPU's address-lane-selected open-bus value. Fully write-only 32-bit fragments are also handled as open bus: the paired BG scroll/affine/window words, MOSAIC plus its unused upper halfword, BLDY plus its unused upper halfword, and FIFO A/B words.

Regression test `cpu_reads_from_write_only_video_registers_use_open_bus` seeds PPU internal BG state and exercises 8-, 16- and 32-bit reads. The initial CI run found that the decoder compared masked 24-bit addresses against full 32-bit addresses; the comparison was corrected to use the I/O aperture's low 16-bit offset in commit `3c2d6cb`. CI run [47287798866](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47287798866) has passed workspace check/tests/debugger-feature check on Ubuntu, and workspace check/tests on macOS; remaining jobs were still in progress at the time of this update.

Hardware basis: the register map's W/RW access annotations and GBATEK's rule for fully write-only I/O words. See [GBATEK I/O map](https://oafc.anod.cc/man) and [GBATEK — Unpredictable Things](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things).

## Extended WRAM control bit 0 — research result, not implemented

The latest source comparison does not provide enough evidence to implement bit 0 safely. The current GBATEK fork describes it as disabling both 32 KiB and 256 KiB WRAM, with accesses becoming empty/prefetch, but adds an endrift note that it swaps the `0x00000000–0x01FFFFFF` and `0x02000000–0x03FFFFFF` windows while retaining BIOS protection. The older archived GBATEK text omits that swap note and describes only disable/empty-prefetch. The public mGBA implementation evidence located for the extended register covers EWRAM wait-state control, not a confirmed bit-0 address decoder. These descriptions conflict on the resulting address map, and there is no hardware trace or independent implementation/test fixture to settle it.

Decision: keep bit 0 stored/readable but do not change memory routing. A correct implementation requires a test ROM or hardware trace that distinguishes (a) open-bus/empty memory, (b) a swap of low address windows, (c) BIOS protection, and (d) behavior with bit 5 independently enabled/disabled. References: [current GBATEK fork](https://mgba-emu.github.io/gbatek/#gba-system-control), [archived GBATEK](https://archive.ph/Ws1cO), [mGBA memory control implementation](https://github.com/mgba-emu/mgba/blob/master/src/gba/io.c).


## PPU write-only readback follow-up — BLDALPHA

A review against the GBA register access table found that `0x04000052` (`BLDALPHA`) is marked write-only, but was missing from the SysBus write-only halfword decoder. The adjacent `BLDCNT` register at `0x04000050` remains readable, while `BLDY` at `0x04000054` is write-only. Commit `9c66763` adds the missing `0x0052` case and a regression test asserting all three classifications. The existing per-width SysBus read paths consult this shared halfword predicate, so the correction applies to byte and halfword reads and to mixed 32-bit reads through their constituent halfwords.

Reference: [gbadoc GBA register map — affine/window/effects registers](https://github.com/gbadev-org/gbadoc/blob/main/content/registers.md), which explicitly labels BLDALPHA as write-only.

CI validation for `9c66763` is pending; do not treat this correction as validated until its push workflow completes.


A further width-specific gap was found after adding the BLDALPHA halfword rule: a 32-bit read at `0x04000050` bypassed the halfword predicate and called `IoDevices::read_32` directly, exposing the internal BLDALPHA value in the upper half. Commit `fedb9a0` adds `io_word_read_returns_zero` for the case where the low halfword is readable and the high halfword is write-only, and applies it before the device read. The unit test covers the BLDCNT/BLDALPHA boundary and confirms the other tested word classes are not misclassified. CI validation is pending.


## Correction: BLDALPHA access mode

The previous follow-up note incorrectly stated that `BLDALPHA` at `0x04000052` is write-only. The repository's own register map at `core/src/iodev.rs` line 493 labels it `R/W`, consistent with the read implementation in `IoDevices::read_16`. The write-only decoder must therefore not mask this register. Commits `9c66763` and `fedb9a0` temporarily introduced an incorrect write-only classification and a mixed-word zero path based on it; commit `82de8f5` removes both behaviors and adds a test asserting that `BLDCNT` and `BLDALPHA` are readable while `BLDY` remains write-only. The earlier BLDALPHA write-only conclusions above are superseded. The latest correction's CI is pending.


## HALTCNT write-only byte read

The I/O register map labels `POSTFLG` at `0x04000300` as one-byte R/W and `HALTCNT` at `0x04000301` as one-byte W. The previous write-only predicate covered the PPU/FIFO halfword regions and omitted this isolated byte register. Commit `8fbfa5f` adds offset `0x0301` to `io_register_is_write_only`; the existing SysBus byte-read path then returns the CPU open-bus value instead of calling `IoDevices::read_8`. A focused test ensures POSTFLG remains readable and HALTCNT is classified write-only. Reads spanning both bytes at wider widths are not specially altered pending confirmation of the hardware's mixed-width rule.


## I/O word-read decoder validation — 2026-12-04

The CI failure on commit `8fbfa5f` was a Rust parse error in the `SysBus::read_32` I/O branch: an extra closing delimiter remained after the write-only-word guard. Commit `866d5e8` corrected the control flow. CI run [47289301170](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47289301170) then passed workspace check, workspace tests and debugger-feature check on Ubuntu, macOS and Windows.

The next audit step clarifies the distinction between fully write-only 32-bit words and mixed words. Commit `34589ed` reformats the 8/16/32-bit I/O read branches and adds a regression test for the exact set currently classified by `io_word_is_write_only`. It explicitly leaves the POSTFLG/HALTCNT mixed byte word unclassified pending hardware evidence. CI for `34589ed` is queued at the time of this note; no local test run was available.


## Unused I/O gap — timer-to-serial boundary — 2026-12-04

The I/O decoder previously treated every address inside the 1 KiB I/O aperture as mapped. That caused the unused halfword range `0x04000110–0x0400011F`, between the timer registers (ending at `TM3CNT_H = 0x0400010E`) and the serial interface (starting at `0x04000120`), to fall through to `IoDevices::read_16`'s generic zero result. GBATEK documents that reads from wholly unused I/O words behave like unused memory and expose the CPU prefetch/open-bus value.

Commit `d077803` excludes this gap from mapped I/O reads. Commit `315ac7b` adds a real `GameBoyAdvance`/CPU/SysBus regression covering 8-, 16- and 32-bit accesses and the low/high byte lanes for the four aligned words in the gap. Commit `34210f0` keeps the adjacent `TM3CNT_H` register covered with its `0x00C7` read mask; commit `31fecae` extends the end-to-end test to all four byte lanes. The register decoder also checks that the preceding timer control and following serial register addresses remain mapped.

Hardware basis: [GBATEK — Reading from Unused or Write-Only I/O Ports](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things), which describes open-bus behavior for wholly unused 32-bit I/O fragments.

This is one confirmed gap only. Other reserved holes inside the I/O aperture still need a systematic register-map audit; do not infer that the entire 1 KiB aperture is populated. CI run [47291200313](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47291200313) is validating the code changes. Ubuntu has passed workspace check, full workspace tests and debugger-feature check. macOS has passed workspace check and is running workspace tests; Windows has passed checkout and is running workspace check. The cross-platform run is not yet complete. No local test execution was available.



## DMA classification of the timer-to-serial I/O gap — 2026-12-04

A follow-up cross-path audit found that the CPU I/O decoder and the DMA source-address classifier did not share the same knowledge of the unused `0x04000110–0x0400011F` gap. CPU reads correctly used open bus after the previous fix, but DMA still classified the gap as an internal mapped-I/O source. Consequently, a DMA read reached the CPU-prefetch fallback only later in the generic read path and incorrectly updated that channel's retained source-data latch.

Commit `3f3a18a` excludes this gap from DMA's internal-source classification. It therefore takes the existing unmapped-I/O CPU-prefetch path, preserving the requesting channel's DMA latch. Commit `092276f` adds end-to-end SysBus tests for 32-bit and both 16-bit lanes, verifies the expected CPU-prefetch value, and verifies that the DMA channel latch remains unchanged. The decoder unit test also checks both ends of the gap and the resulting open-bus classification.

The authoritative register map lists timers beginning at `0x04000100`, serial hardware beginning at `0x04000120`, and no register block in between: [gbadoc register map](https://gbadev.net/gbadoc/registers.html). GBATEK's GBA memory map also marks the I/O address range above the mapped registers as unused: [GBATEK](https://mgba-emu.github.io/gbatek/).

CI for these commits has been triggered by the push and must be checked before considering the lot validated. No local test execution was available.



## Systematic GBA I/O hole map — 2026-12-04

The earlier timer-to-serial correction revealed that the decoder's broad `0x04000000–0x040003FF` acceptance still treated several other explicitly unused register slots as mapped. The GBA register table marks these gaps unused: `0xA8–0xAF`, `0xE0–0xFF`, `0x110–0x11F`, `0x12C–0x12F`, `0x138–0x13F`, `0x142–0x14F`, `0x15A–0x1FF`, `0x206–0x207`, `0x20A–0x2FF`, and `0x302–0x3FF`. The table also identifies the valid register blocks around those gaps. See [GBATEK I/O Map](https://mgba-emu.github.io/gbatek/) and [gbadoc register map](https://gbadev.net/gbadoc/registers.html).

A shared `io_register_is_unused` decoder now drives both CPU I/O-read mapping and DMA internal-source classification. This prevents a CPU/DMA disagreement where DMA could treat a reserved register slot as real internal I/O and mutate its source latch. The prototype-only IR slot at `0x136` is intentionally not classified as unused because the source describes it as a legacy prototype register rather than a standard unused slot.

The new tests exercise CPU byte/halfword/word reads from representative gaps, check all byte lanes, and verify adjacent implemented registers remain readable. DMA tests cover representative word/halfword reads across the documented holes and verify the requesting channel's retained data latch is preserved.

The latest code commit is `7a8d266`; its CI run must complete across all three operating systems before this batch is considered validated. No local test execution was available.



## Correction — I/O holes, zero-return slots and mixed-width reads — 2026-12-04

The first systematic-hole pass overgeneralized several entries in the register map. In particular, it classified `0x142`, `0x15A` and `0x206` as open bus. The mGBA reference implementation explicitly returns zero for those halfword reads (and for prototype IR at `0x136`); they therefore remain mapped to the device's zero fallback rather than the CPU-prefetch path. This is reference behavior, not a claim that mGBA is the hardware specification. See [mGBA GBA I/O read switch](https://sources.debian.org/src/mgba/0.8.4%2Bdfsg-2/src/gba/io.c/) and the [GBATEK unused/write-only I/O rules](https://mgba-emu.github.io/gbatek/#gba-unpredictable-things).

The current open-bus ranges are now limited to the documented unused slots: `0x4E–0x4F`, `0x56–0x5F`, `0x8C–0x8F`, `0xA8–0xAF`, `0xE0–0xFF`, `0x110–0x11F`, `0x12C–0x2F`, `0x138–0x13F`, `0x144–0x14F`, `0x15C–0x1FF`, `0x20A–0x2FF`, and `0x302–0x3FF`. The zero-return slots `0x136`, `0x142`, `0x15A` and `0x206` are kept mapped. The table's explicit readback behavior takes precedence over treating every “Not used” label identically.

The same pass corrected mixed-width handling. A 32-bit I/O read is classified by its lower halfword; when that lower fragment is readable and the upper halfword is unused or write-only, the upper half contributes zero instead of forcing the entire word to open bus or exposing a write-only register's internal value. MOSAIC at `0x4C` remains readable for this behavior; BLDY at `0x54` remains write-only. Tests now cover MOSAIC, BLDALPHA/BLDY, WAITCNT/unused, POSTFLG/HALTCNT, zero-return slots, and CPU/DMA reads across the reserved ranges.

The first CI attempt for the broad pass, [47292145422](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292145422), failed three regression tests because the test vectors still treated zero-return slots and the reserved I/O tail as mapped/open-bus opposites incorrectly. Those expectations were corrected in commits `6da8f7a` through `d3d7f38`; the follow-up run [47292651334](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292651334) was cancelled by subsequent pushes. The latest code commit `d3d7f38` has no confirmed completed CI run yet. No local tests were run.



## Final corrections to this I/O batch — 2026-12-04

The follow-up review refined the documented open-bus list further. Additional true unused gaps around video and sound are now included: `0x4E–0x4F`, `0x56–0x5F`, and `0x8C–0x8F`. The zero-return exceptions `0x136`, `0x142`, `0x15A` and `0x206` remain mapped; DMA tests verify that those reads return zero and update the DMA data latch accordingly. The DMA internal-source unit test no longer treats the reserved tail byte `0x3FF` as a mapped register.

The latest CI run [47292782958](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292782958) failed because the same zero-read test had been inserted twice, causing Rust error E0428. The duplicate was removed in [d295560](https://github.com/Likounsee/PeaceEmu-GB/commit/d295560a5f4df417f3308ab4d4d952682dda5482). New CI run [47292957786](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292957786) is pending; this code batch is not validated until that run completes successfully. No local tests were run.



## Current checkpoint — aligned I/O access semantics and remaining core gaps — 2026-12-04

A further hardware-width audit corrected the I/O decoder to classify byte/halfword accesses using their containing aligned halfword and word accesses using the lower halfword of the aligned word. This matters for unaligned CPU reads: e.g. a halfword at `0xA7` belongs to the `0xA6` FIFO-B register, while a word read at `0x0206` aligns to the readable WAITCNT word at `0x0204`. Tests now distinguish aligned words whose lower halfword is unused from unaligned word accesses that align onto a readable or write-only lower halfword. CPU and DMA open-bus tests also select the correct byte/halfword lane from the address.

CI history for this correction:
- [47292957786](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47292957786) exposed three test assumptions: unaligned DMA word reads at `0x4E`, an invalid BLDALPHA/BLDY unaligned-word expectation, and the `0xA7` halfword alignment check.
- [47293227915](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47293227915) exposed one stale expectation for a 32-bit read at `0x0206`, which aligns to the readable WAITCNT word at `0x0204`.
- The affected tests and alignment logic were corrected in commits `60dfc3a`, `96cc9e5`, `fd1979f`, `80a1b41`, and `f87e72d`.

Current CI run [47293340320](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47293340320): Ubuntu workspace check, workspace tests and debugger-feature check have passed; macOS workspace check passed and tests are running; Windows is still waiting for its workspace check. The cross-platform run is not yet complete. No local test execution was available.

The next Phase 1 hardware gaps found during the register sweep are not being silently treated as implemented: `REG_GREENSWAP` is declared but has no I/O read/write dispatch or GPU pixel effect, and the SIO/serial register block has no serial device state or transfer engine in `IoDevices`. These need separate hardware-accurate work, including save-state design and external-link behavior, before Phase 1 can be considered complete.


## Phase 1 follow-up — GreenSwap register and final pixel output — 2026-12-04

Implemented the GBA GreenSwap register at `0x04000002`:
- Reads expose bit 0; writes retain bit 0 and ignore bits 1–15.
- The GPU applies the swap after final BG/OBJ composition, exchanging only the green channel of each adjacent even/odd pixel pair. It does not alter source layer colors or red/blue components.
- The output format uses expanded 5-bit channels (`Rgb15::to_rgb24` shifts each channel left by three), so the green mask is `0x0000F800`; bits 8–10 remain part of blue and must not be swapped.
- The runtime flag is excluded from the nested GPU serialization layout and stored as a separate trailing field in the current save-state format. The previous SaveStateV6 and all older formats migrate with GreenSwap disabled. A round-trip test verifies register readback and persistence.
- Tests cover register masking, adjacent-pair channel exchange, and save-state restoration.

Relevant commits: [8b1d88f](https://github.com/Likounsee/PeaceEmu-GB/commit/8b1d88f3f2189402429c202d7cf1172b9632faa6), [c7b0e27](https://github.com/Likounsee/PeaceEmu-GB/commit/c7b0e27849b38d86cb9b24fb404156869ce6a944), [83a89b7](https://github.com/Likounsee/PeaceEmu-GB/commit/83a89b74d3cf50e9f2e27db6e314d6de8c014c5c), [9ff8f84](https://github.com/Likounsee/PeaceEmu-GB/commit/9ff8f84678e8e33942889af0933ee4a371ab35c9).

Hardware basis: [GBATEK — Green Swap](https://mgba-emu.github.io/gbatek/#4000002h-undocumented-green-swap-rw). This behavior is a final-output operation after BG/OBJ mixing. The SIO/serial block remains unimplemented and is the next major Phase 1 subsystem to audit and implement. No Phase 2 integration work has started.

CI for this code batch is still running/queued and must pass on Ubuntu, macOS and Windows before this work is considered validated. No local Cargo tests were available in the remote editing environment.


## Phase 1 serial-port audit — implementation boundary — 2026-12-04

The next major hardware gap is the serial communication block. The current source confirms:
- `Interrupt::SerialCommunication` and IF bit 7 already exist, so the IRQ destination is present.
- The scheduler has no serial-transfer event, and the GBA event loop has no serial event handler.
- `IoDevices` has no serial controller state. The SIODATA/SIOMULTI/SIOCNT register declarations at `0x120–0x12A` remain commented out; RCNT/JOYCNT/JOY data constants exist, but there is no corresponding read/write device implementation.
- The register-map decoder intentionally keeps zero-return and unused slots distinct; the serial register aperture must be added as mapped hardware, not by weakening the unused-gap handling.

Hardware mode selection is controlled jointly by RCNT bits 14–15 and SIOCNT bits 12–13:
- RCNT bit 15 clear + SIOCNT 00: normal 8-bit serial.
- RCNT bit 15 clear + SIOCNT 01: normal 32-bit serial.
- RCNT bit 15 clear + SIOCNT 10: 16-bit multiplayer serial (up to four units).
- RCNT bit 15 clear + SIOCNT 11: UART.
- RCNT top bits 10: general-purpose four-pin GPIO.
- RCNT top bits 11: JOYBUS.

Normal-mode SIOCNT bit 7 starts a transfer and is cleared by hardware on completion; bit 14 requests the serial IRQ. The 8-/32-bit data registers are shared with the multiplayer and UART mappings. The Nintendo AGB programming manual specifies full-duplex shifting, MSB-first output, and input sampling on the opposite clock edge. GBATEK documents the normal-mode clock choices (256 kHz and 2 MHz) and the separate external-clock/slave behavior. An internal-clock transfer with no connected peer sees the idle-high SI line; an external-clock transfer must not be completed by an invented local timer because it depends on incoming clock edges.

Design constraints for implementation:
1. Add a dedicated serial controller/state machine, not scattered register fields in `IoDevices`.
2. Add a scheduler event for normal-mode completion and route it through the GBA event loop; append new event variants so historical event discriminants remain stable.
3. Keep the existing serial IRQ bit 7 and signal it only when the hardware mode's transfer-completion condition is met and IRQ enable is set.
4. Model no-peer idle-line behavior separately from an actual connected peer. A later link endpoint must exchange bits/words and clock edges between emulator instances without making the core depend on a frontend.
5. Implement multiplayer, UART, GPIO and JOYBUS as distinct mode handlers; do not pretend they are all ordinary 8/32-bit loopback.
6. Preserve save-state compatibility by storing new serial state in a versioned outer save-state field, as done for GreenSwap and extended WRAM state, rather than silently changing the nested legacy `IoDevices` wire layout.
7. Test register masks/readback, mode transitions, internal/external clock behavior, transfer completion timing, IRQ gating, peer/no-peer behavior and save-state migration.

References: [GBATEK communication ports](https://mgba-emu.github.io/gbatek/), [Nintendo AGB Programming Manual — Communication Functions](https://mutantstargoat.com/~nuclear/tmp/gba_prog_manual.pdf), [mGBA SIO implementation](https://sources.debian.org/src/mgba/0.8.4%2Bdfsg-2/src/gba/sio.c). mGBA is an implementation reference, not a substitute for hardware documentation. No SIO runtime behavior has been claimed implemented by this audit.


## Phase 1 implementation — normal SIO 8-bit/32-bit modes — 2026-12-04

The first executable slice of the serial controller is now implemented:
- SIODATA8 (0x0400012A), SIODATA32 lower/upper (0x04000120/0x04000122), SIOCNT (0x04000128), and RCNT (0x04000134) are decoded by the I/O device.
- SIOCNT masks reserved/read-only bits and reports SI high while no peer is connected. RCNT writes abort any in-flight normal transfer; GPIO/JOYBUS selection does not accidentally start the normal-mode engine.
- Normal 8-bit and 32-bit transfers support internal clock selection at 256 kHz (64 CPU cycles/bit) and 2 MHz (8 cycles/bit). Start bit 7 clears on completion. If SIOCNT IRQ-enable bit 14 is set, the existing serial IRQ source (IF bit 7) is raised.
- With no connected peer, SI floats high and completed receive data is all ones. External-clock mode remains busy until actual external clock edges arrive; it is not given a fabricated completion timer.
- Multiplayer and UART modes are deliberately not passed through the normal transfer engine. GPIO and JOYBUS are not implemented yet.
- The serial runtime state is stored as a separate field in the current outer save-state format. SaveStateV7 exactly represents the previous format and migrates with a default serial controller; earlier formats continue through their existing migration chain. The scheduler event variant was appended so older serialized event discriminants remain stable.

Regression coverage now includes register/data-window selection, normal internal-clock timing, 8-bit completion and IRQ, 32-bit fast completion without IRQ, external-clock pending behavior across save/load, and preventing GPIO/JOYBUS RCNT modes from entering the normal transfer engine.

CI for commit [6e44ac3](https://github.com/Likounsee/PeaceEmu-GB/commit/6e44ac3e1d931b0e9f97fb6ded4e86d4c39dc2f8) has passed workspace check, full workspace tests, and debugger-feature check on Ubuntu. macOS and Windows jobs are still running at the time of this checkpoint. The previous complete CI run for the initial normal-SIO slice, commit [9764d7e](https://github.com/Likounsee/PeaceEmu-GB/commit/9764d7efdf8e65b8ed1891d9010f218b7109f3b7), passed all three platforms.

Remaining SIO work: implement GPIO pin direction/state semantics, multiplayer transfer behavior and IDs, UART framing/FIFOs/IRQ behavior, JOYBUS registers/protocol, and a frontend-independent peer/link endpoint that can supply external clock edges and exchanged data. No Phase 2 work has started.


## Phase 1 GPIO mode — RCNT pin semantics and SI falling-edge IRQ — 2026-12-04

The GPIO portion of RCNT is now partially implemented:
- In GPIO mode (`RCNT[15:14] = 10`), bits 4–7 select input/output direction for SC, SD, SI and SO; bits 0–3 expose the effective pin levels; bit 8 enables SI falling-edge IRQ.
- Output pins read their RCNT output latch. Input pins read externally supplied levels. With no attached peripheral, external inputs default high via internal pull-ups.
- `GameBoyAdvance::set_serial_gpio_inputs` exposes a host/link-adapter input point. The core raises the existing SerialCommunication interrupt only on an enabled high-to-low SI transition while SI is configured as input and GPIO mode is active.
- External electrical pin levels are intentionally not serialized as console hardware state; loading a save state restores disconnected inputs to pulled-high defaults. The RCNT direction/output latch and SIO controller state remain in the versioned serial save-state payload.
- Normal serial transfer start is kept separate from GPIO and JOYBUS modes. JOYBUS remains a distinct mode and is not treated as GPIO.

Regression tests cover GPIO direction/pin readback, disconnected pull-ups, external SI falling-edge IRQ, no IRQ on rising edges, and RCNT mode separation. CI for [d55e9b0](https://github.com/Likounsee/PeaceEmu-GB/commit/d55e9b07985ee7296d4218e6ea07796eb00a2f2d) passed workspace check, full workspace tests and debugger-feature check on Ubuntu, macOS and Windows ([run 47426043782](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47426043782)).

Remaining SIO work is still substantial: multiplayer transfer and player IDs, UART framing/FIFOs/status/IRQ, JOYBUS protocol and registers, and a link endpoint that exchanges clock edges and data between emulated consoles. GPIO pin input is now host-drivable, but there is not yet a complete peer/link protocol. No Phase 2 work has started.


## Phase 1 GPIO save-state boundary regression — 2026-12-04

Added an end-to-end GameBoyAdvance regression test for the ownership boundary between emulated GPIO state and host-provided electrical pin levels. The test configures GPIO mode with SI falling-edge IRQ enabled, drives an external SI-low level, saves and restores the console, and verifies that the restored disconnected port reads all four input pins high through the RCNT bus register while retaining GPIO mode and IRQ configuration. This locks down the documented policy that RCNT hardware state is serialized but host/link-adapter input levels are not.

The test is committed in b0166d4. CI validation is pending for the new test commit; no local Cargo run was available. This is a focused Phase 1 regression improvement, not completion of the serial subsystem. Multiplayer, UART, JOYBUS and external peer/link timing remain open. Phase 2 remains blocked.


## Phase 1 multiplayer SIO register-window correction — 2026-12-04

The multiplayer receive-register aperture is now fully routed through SerialController. The existing dispatch previously included only the normal 32-bit lower/upper addresses (0x120/0x122), so the additional multiplayer slots at 0x124/0x126 fell through to the generic unimplemented-I/O path even though the controller already had a multiplayer-mode read branch for the full 0x120–0x126 range. Read and write dispatch now cover the contiguous SIOMULTI0–3 window, and a regression test checks all four slots in multiplayer mode with no connected peers.

Commits: dd3c6e7 (dispatch correction), a81badd (regression test). This fixes register routing only; it does not claim multiplayer transfer, player-ID, or link-peer behavior is implemented. CI is pending; no local Cargo run was available.


## Phase 1 multiplayer SIOCNT terminal status — 2026-12-04

The multiplayer-mode SIOCNT read path now treats SI-Terminal (bit 2) and SD-Terminal (bit 3) as read-only electrical status rather than exposing bit 3 as a writable control latch. With no attached cable/link endpoint, both disconnected input pins are modeled pulled high; the unit therefore reads SI=1 (slave-side indication) and SD=1 (idle/ready line). Writes attempting to clear either status bit do not change the readback. The read-only multiplayer ID/error fields remain zero until a transfer/link implementation supplies meaningful values.

Regression test: `multiplayer_si_and_sd_terminal_bits_are_read_only_pulled_up_status`. Implementation commit: [d89ad14](https://github.com/Likounsee/PeaceEmu-GB/commit/d89ad140c8feb730ace731657b24a409ffcaa82f).

Evidence: [GBATEK multiplayer SIOCNT definition](https://mgba-emu.github.io/gbatek/#sio-multi-player-mode) and Nintendo AGB Programming Manual, Communication Functions, pp. 139–140. This is only the disconnected pin-status baseline; multiplayer word shifting, player-ID assignment, peer synchronization, and completion behavior remain unimplemented. CI for this code commit has not yet been confirmed.


## Phase 1 multiplayer SIOMLT_SEND register — 2026-12-04

The shared data register at `0x0400012A` now has a distinct multiplayer-mode view: reads and writes access a 16-bit `SIOMLT_SEND` latch, while normal 8-bit mode continues to access the low byte of `SIODATA8`. Switching between the two modes preserves each mode's data latch instead of aliasing the values. The new latch is part of the separately versioned outer `SerialController` save-state payload; historical save-state formats that predate serial state continue to migrate through the existing default-controller path.

Regression test: `multiplayer_send_register_is_distinct_from_normal_8_bit_data`. Implementation commit: [301c382](https://github.com/Likounsee/PeaceEmu-GB/commit/301c38246665fb4909a949c732a671f19927f883).

This completes the local register view only. Multiplayer shift/transfer scheduling, connected peer exchange, receive-word population and player-ID assignment remain unimplemented. CI for this code commit is pending.


## Correction and extension — multiplayer idle state and receive registers — 2026-12-04

The earlier checkpoint above incorrectly described both SI and SD as pulled high when no link endpoint is connected. The hardware reference distinguishes them: SI-Terminal=1 means this unit is a child/non-parent, while SD-Terminal=1 means all connected GBAs are ready. With no connected peer, the current disconnected baseline is therefore SI=1 and SD=0. The multiplayer SIOCNT read path now returns only bit 2 set and masks bit 3 as read-only status. Reference: [GBATEK, SIO Multi-Player Mode](https://mgba-emu.github.io/gbatek/#sio-multi-player-mode), which states that SD is high only when all GBAs are in multiplayer mode and that SI identifies the parent/child role.

The four SIOMULTI0..3 registers now have independent 16-bit read/write backing values in multiplayer mode rather than always reading FFFF and discarding writes. They initialize to FFFF, matching the idle/no-data bus value. A disconnected unit is a child (SI high), so writes to the read-only slave Start/Busy bit do not create a phantom active transfer or schedule a completion event. SIOMLT_SEND remains separate from the normal 8-bit SIODATA8 latch.

Save-state compatibility: adding the four receive slots changes the serialized SerialController payload. A dedicated SaveStateV8 decoder now migrates the immediately previous save-state layout, initializing the newly modeled slots to FFFF. The current save-state round trip also has an integration test covering SIOMLT_SEND and all four receive slots.

Implementation commits: [e48ae58](https://github.com/Likounsee/PeaceEmu-GB/commit/e48ae58e34f85a05f825e53a4ca66b1e4c8246b8), [89b0841](https://github.com/Likounsee/PeaceEmu-GB/commit/89b084121faf9016f7047c1b1690b4698eeb93f9), [7d35400](https://github.com/Likounsee/PeaceEmu-GB/commit/7d35400a43297be6e8a1965bc52aa48b63cc0e0f). Regression coverage includes independent slot read/write, disconnected child start behavior, corrected SI/SD status, previous save-state migration, and current save-state round trip. Full CI is pending.


## Host link-endpoint boundary for multiplayer transfers — 2026-12-04

The SIO backend now exposes a host-facing multiplayer endpoint contract without embedding a process-global cable implementation into the emulated hardware core:
- `GameBoyAdvance::set_multiplayer_link_status(si_terminal, sd_terminal, player_id)` injects the externally driven SI/SD role/readiness and optional player ID. The default disconnected state remains SI=1, SD=0.
- A parent starts a transfer by setting SIOCNT Start when SI=0. The backend sets busy and resets SIOMULTI0..3 to FFFF. The slave cannot write Start itself; the host adapter marks it busy through `begin_multiplayer_transfer_from_link()` after observing the parent's start.
- `multiplayer_send_data()` exposes the local SIOMLT_SEND word to the adapter. `complete_multiplayer_transfer(received_words, player_id, error)` commits the synchronized result, inserts the local send word into the local player slot, clears busy, updates ID/error, and raises the serial IRQ when enabled.
- External link status is excluded from save states, like GPIO pin levels; a restored console starts disconnected until its host adapter reconnects it. Emulated data registers and pending transfer state remain part of the serialized SerialController state.

This is an explicit integration seam, not a finished cable scheduler. The host adapter must currently coordinate all instances and decide transfer completion timing; cycle-accurate multiplayer wire timing, disconnect/error timing and multi-console orchestration remain to be implemented and validated. Two-console integration coverage verifies the register exchange and per-console IRQ path. Implementation commits: [eebf470](https://github.com/Likounsee/PeaceEmu-GB/commit/eebf470a696fe2642574b8518b36928dedd90cf8), [9b63150](https://github.com/Likounsee/PeaceEmu-GB/commit/9b63150e8f7986d108057989b42f9b3eacab96a8), [269ec98](https://github.com/Likounsee/PeaceEmu-GB/commit/269ec981bb94c31d05662863bdeed0e9eb3a8d1f), [4974601](https://github.com/Likounsee/PeaceEmu-GB/commit/497460182f4edc775840a5819fd5ada81376546c), [80add7d](https://github.com/Likounsee/PeaceEmu-GB/commit/80add7d4d1199975b6c55d04092ff70b26230980).


### Follow-up: slave busy-bit write protection — 2026-12-04

The host endpoint now preserves a slave's active/busy state across subsequent SIOCNT control writes. In multiplayer mode bit 7 is read-only on a child; writing Start=0 while a parent-driven transfer is active must not cancel the receive operation. The controller now distinguishes parent Start writes from slave status readback, preserves the active receive state for a child already marked busy by the host, and only lets the parent clear/restart its own transfer. The two-console integration test now writes SIOCNT on the busy child before completion and verifies that busy remains asserted. Implementation commits: [5875cf4](https://github.com/Likounsee/PeaceEmu-GB/commit/5875cf455eec203431096c6cf1ba4ccb64f4814c) and [221708f](https://github.com/Likounsee/PeaceEmu-GB/commit/221708f749e1d33e5ffc2f2bef8d2b324531ae77).


### Save-state refinement: persistent multiplayer ID/error — 2026-12-04

The host-driven SI/SD terminal levels remain external and are reset to disconnected defaults on restore. In contrast, the multiplayer player ID and communication-error flag are hardware-visible results of a completed transfer and are now persisted with the serial controller. The previous current layout is represented by SaveStateV9 and migrates with ID/error defaults; the older pre-receive-slot SaveStateV8 migration remains supported. A round-trip test completes a transfer as player 2 with the error flag set, saves/restores, verifies all four receive words and SIOMLT_SEND, confirms ID/error survive, and confirms external SI/SD return to disconnected defaults. Implementation commits: [1d6e827](https://github.com/Likounsee/PeaceEmu-GB/commit/1d6e827d4c8e93dc5b355db1e61b68cb9be4ab03), [cb0bafc](https://github.com/Likounsee/PeaceEmu-GB/commit/cb0bafcf0fc0a1aa0d2456473d30bf9e34707225), [70d6ab3](https://github.com/Likounsee/PeaceEmu-GB/commit/70d6ab3a8cc6912db99ae72b3f253629c5d8fdc7).


## Phase 1 UART mode — hardware audit and implementation contract — 2026-12-04

At the time of this initial audit, the UART path was deliberately unsupported. This historical note is superseded by the implementation checkpoint below: the runtime now has a partial host-assisted UART layer, but it is not yet cycle-accurate and must not reuse the normal serial transfer-completion path.

Hardware behavior established from the Nintendo AGB Programming Manual, Communication Functions §13.3 (pp. 142–145), cross-checked against GBATEK:
- UART is selected when RCNT bit 15 is clear and SIOCNT bits 12–13 are both set. SIODATA8 is the shared 8-bit transmit/receive register; only its low byte is meaningful.
- SIOCNT bits 0–1 select 9600, 38400, 57600 or 115200 baud. Bit 2 is CTS gating (transmit only while the peer's SC input is low); bit 3 selects even/odd parity.
- Bits 4 and 5 are status, not ordinary control latches: send-full and receive-empty. Bit 6 is the communication error flag. Reading SIOCNT clears the error flag.
- Bit 7 selects 7- or 8-bit data. Bit 8 enables 4-byte TX/RX FIFOs; bit 9 enables parity; bit 10 enables transmit; bit 11 enables receive; bit 14 enables the UART interrupt.
- Without FIFO, a data-register write loads the TX shift register and a read accesses the RX shift register. With FIFO, SIODATA8 accesses 4-byte queues; the first queued TX byte can move into the shift register immediately.
- With FIFO disabled, IRQ is requested on a completed send/receive or communication error. With FIFO enabled, IRQ is requested on TX FIFO becoming empty, RX FIFO becoming full, or communication error.
- The error flag covers framing, parity and overrun errors. On receive error, the received shift-register byte is not committed to the receive data register/FIFO. Overrun occurs when a new frame completes while the non-FIFO RX register is still occupied, or while the RX FIFO is full.
- Before leaving UART mode, software must disable both TX and RX. FIFO setup must enter UART mode with FIFO disabled first; disabling FIFO in UART mode resets its sequencer.

Implementation constraints:
1. Add separate UART TX/RX shift state and bounded four-byte FIFOs; preserve FIFO ordering and full/empty status exactly.
2. Make status bits 4–6 read-only and implement read-to-clear for the error flag without clearing unrelated status/control bits.
3. Implement 7/8-bit frames, optional parity, fixed start/stop framing, CTS gating, baud-rate cycle accounting and receive error handling. Do not invent peer data or complete a receive without actual host/link input.
4. Keep host-provided line levels and connected-peer state outside save states. Persist UART hardware registers, FIFO contents/indices, shift progress and pending frame state in a new outer save-state version with explicit migration from the current serial-state layout.
5. Define a frontend-independent byte/line endpoint for a future UART cable adapter. The GBA core owns UART framing/timing; the host adapter supplies incoming line transitions/bytes and observes outgoing frames. Do not add a process-global link manager to the core.
6. Add tests for every status/control bit, FIFO full/empty transitions, FIFO reset sequence, 7/8-bit frames, parity success/failure, framing/overrun errors, CTS blocking, all four baud rates, IRQ modes, mode-switch restrictions, save-state round trips and legacy migration.

References: [Nintendo AGB Programming Manual — Communication Functions, §13.3 UART (pp. 142–145)](https://www.manuallib.com/download/2023-10-17/AGB%20Programming%20Manual.pdf#page=142); [GBATEK — SIO UART mode](https://mgba-emu.github.io/gbatek/). The Nintendo manual is the primary behavioral reference; GBATEK is used as a secondary technical cross-check. This section records the hardware contract; runtime status and limitations are documented in the subsequent implementation checkpoint.


### UART implementation checkpoint — 2026-12-04

A first runtime layer is now present in `SerialController` and `GameBoyAdvance`:
- UART mode is decoded separately from normal 8-bit, normal 32-bit and multiplayer modes; the normal serial completion event is not reused.
- SIODATA8 has a separate non-FIFO TX holding register/RX holding register and bounded four-byte TX/RX FIFOs. FIFO ordering, full/empty status, RX overrun, frame-error reporting, and SIOCNT read-to-clear error behavior are covered by focused tests.
- SIOCNT exposes baud selection (9600/38400/57600/115200), 7/8-bit data width, parity enable/even-odd selection, TX/RX enables, FIFO enable, IRQ enable and CTS gating. 7-bit mode masks the transmitted and received data. CTS input is host-driven and defaults deasserted after restore.
- FIFO setup is sequenced by selecting UART mode with FIFO disabled before enabling FIFO. Disabling FIFO clears both queue sequencers.
- The host-facing API can dequeue a TX byte, signal physical TX completion, inject a decoded RX byte/frame error, set CTS, and query frame configuration. Save-state round-trip coverage includes pending TX/RX FIFO contents; CTS remains external and is reset on restore.
- Byte-wide SIODATA8 accesses bypass generic read-modify-write so writing TX cannot accidentally pop RX; reading the unused high byte does not consume the receive queue.

This is **not yet a complete UART implementation**. The host adapter currently supplies already-decoded received bytes and reports parity/framing errors; the GBA core does not yet sample SC/SI waveforms, generate start/data/parity/stop bits, or schedule bit edges at baud-derived cycle intervals. CTS pin timing and disconnect transitions also need integration. The current IRQ model covers the basic non-FIFO completion callback and FIFO threshold transitions, but needs cycle-accurate conformance tests. Further required work: frame/bit scheduler state, parity generation/validation, all status bit read/write masks and mode-switch restrictions, UART IRQ edge behavior, loopback/peer integration, and legacy save-state migration tests with the expanded serial payload.

Implementation commits: [7e1f998](https://github.com/Likounsee/PeaceEmu-GB/commit/7e1f9980924ce91d4cbb0efd2f3b10e6ecd8acca), [6bde356](https://github.com/Likounsee/PeaceEmu-GB/commit/6bde356c8deaf2fbeaa23b059f9c796da54d72b5), [23f85d2](https://github.com/Likounsee/PeaceEmu-GB/commit/23f85d2a29396868b5ed63b453b38fa39acd471b), [a74e64d](https://github.com/Likounsee/PeaceEmu-GB/commit/a74e64d9fd5d2efc667c3ecc4a316fb87a8d1cb3), [b69e9a6](https://github.com/Likounsee/PeaceEmu-GB/commit/b69e9a60d6607230362f6c518de8a97db3864da3), [98de71a](https://github.com/Likounsee/PeaceEmu-GB/commit/98de71abf2f14dfeccac5d26bccc126d2ed677a8), [e11ddd2](https://github.com/Likounsee/PeaceEmu-GB/commit/e11ddd267afcc94f17428644eeece3732275cc53), [a0b2e8b](https://github.com/Likounsee/PeaceEmu-GB/commit/a0b2e8b4376ccd8b825f5f548e363eee16497a77), [11d8d90](https://github.com/Likounsee/PeaceEmu-GB/commit/11d8d90b480a27ae7efc61d566a0c78c58f6552e), [e4b35c4](https://github.com/Likounsee/PeaceEmu-GB/commit/e4b35c40137ebb84055cddd9707f667b7d6a4476).


UART follow-up hardening:
- Corrected SIOCNT's mode-dependent CTS enable handling: bit 2 is writable and gates UART transmission only in UART mode; normal/multiplayer status handling remains mode-specific.
- Added explicit TX-in-flight tracking so a host adapter cannot complete a nonexistent byte or raise duplicate completion IRQs. Leaving UART mode or disabling TX clears the pending transmit state.
- FIFO-mode TX IRQ is asserted when dequeue makes the FIFO empty; non-FIFO TX IRQ is asserted only when the host reports completion of a byte actually taken for transmission.
- Added coverage for CTS blocking, baud/frame configuration, 7-bit masking, byte-wide SIODATA8 side effects, TX FIFO empty IRQ, spurious/double completion rejection and UART FIFO save-state round trips.
- Current CI run [47434248370](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47434248370) is pending and has not assigned jobs yet; no test result is inferred.


UART mode decode correction and CI checkpoint — 2026-12-04:
- UART is selected by SIOCNT mode bits 12–13 both set (0x3000), not by the upper mode nibble alone. The regression fixtures now set the correct UART mode bits.
- SIOCNT bit 7 is preserved in UART mode because it selects 7-bit versus 8-bit data; it is not the normal-mode Start/Busy bit. The UART-specific control branch runs before normal Start/Busy handling and no longer clears bit 7.
- UART FIFO receive fixtures explicitly select 8-bit mode when sending bytes above 0x7f; the 7-bit test separately verifies masking. The baud/parity test retains the UART mode bits when changing configuration.
- Full CI run [47435255379](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47435255379) passed on Ubuntu, Windows and macOS: workspace check, all 291 core tests, workspace tests and debugger-feature check. No failures remain in this run.
- Relevant corrections: [6136209](https://github.com/Likounsee/PeaceEmu-GB/commit/61362097c9523a401f734f0e41a983cb237a863c), [f7edb63](https://github.com/Likounsee/PeaceEmu-GB/commit/f7edb63ddfe11f8ee56d96f1b3642cea07218afb), [c85bd62](https://github.com/Likounsee/PeaceEmu-GB/commit/c85bd622c3ce537230cc2554e8f5ad2adb86b044), [3bfc95e](https://github.com/Likounsee/PeaceEmu-GB/commit/3bfc95e431be57af364c5a1ff711e4ae4b9c4700).


UART state-transition hardening — follow-up after the initial green CI:
- The non-FIFO TX-full flag now remains asserted after the host takes the byte and is cleared only when the host reports completion of that frame. A second byte cannot be taken while one frame is already in flight. The in-flight flag and pending data are covered by save-state round-trip tests.
- Mode changes out of UART are deferred until both Send Enable (SIOCNT bit 10) and Receive Enable (bit 11) have first been cleared. The disabling write is accepted while UART mode remains selected; a subsequent write may select another serial mode.
- RCNT cannot switch the port to GPIO/JOYBUS while either UART direction remains enabled. RCNT writes no longer accidentally clear SIOCNT bit 7 while the port remains in UART mode.
- Added regression tests for TX-full timing, single-frame-in-flight behavior, in-flight save-state restore, SIOCNT mode-switch sequencing, RCNT mode-switch protection, and switching to GPIO after both UART directions are disabled.
- Hardware basis: Nintendo AGB Programming Manual v1.22, UART SIOCNT behavior and send/receive enable restrictions (pp. 145–147): https://mutantstargoat.com/~nuclear/tmp/gba_prog_manual.pdf ; cross-check: https://mgba-emu.github.io/gbatek/ (SIO UART Mode).
- Code commits: [bbf9554](https://github.com/Likounsee/PeaceEmu-GB/commit/bbf955436d111336a408b758fe732ea504189640), [702c937](https://github.com/Likounsee/PeaceEmu-GB/commit/702c93736546de09776f2f5f1e325e9378541f07), [0864ffb](https://github.com/Likounsee/PeaceEmu-GB/commit/0864ffb5759a7efe2a3499e632ac413b277200f3), [507ed13](https://github.com/Likounsee/PeaceEmu-GB/commit/507ed135bd6626fa6bab8a2fe214f0807a237a2f), [3cd284b](https://github.com/Likounsee/PeaceEmu-GB/commit/3cd284bcd13afeae0867098af33594af518e0d8e).
- Validation: although the immediate run for commit `3cd284b` failed, the later full three-platform CI run [47443607551](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47443607551) passed on commit `3cc20f7`, which includes this UART follow-up and all intervening code changes. Ubuntu, Windows and macOS completed workspace check, full workspace tests and debugger-feature check successfully. The UART in-flight save-state and mode-transition tests are therefore covered by that later green run.


## EEPROM test fixture cleanup — 2026-12-05

The EEPROM tests now use a shared test-only path helper that combines the process ID with an atomic per-process counter and removes any stale path before use. This makes the three persistent-file EEPROM fixtures isolated across repeated and parallel test execution.

The main EEPROM protocol test already used `BackupFile::new(size, None)`, which is an in-memory backing store. Its stale TODO incorrectly suggested that a filesystem-backed initialization API was still required. The fixture now states its actual in-memory behavior and no longer calls the no-op `flush()` method when no file is attached.

Commit: [a08d264](https://github.com/Likounsee/PeaceEmu-GB/commit/a08d264aae02a8ec344373aa254dec24c55257dc). CI run [47527636322](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47527636322) passed workspace check, workspace tests, debugger-feature check and debugger-feature tests on Ubuntu, macOS and Windows; each platform passed 303 default core tests and 308 debugger-feature core tests.

This is test-fixture hardening only. It does not change EEPROM protocol behavior or resolve the remaining hardware-accuracy work in Phase 1.


## CPU breakpoint save-state policy — 2026-12-05

Hardware breakpoints (including the GDB breakpoint list) are debugger-session configuration, not emulated hardware state. They are intentionally excluded from `SavedCpuState`. The previous `TODO include breakpoints in saved state` was misleading and has been removed. The behavior is now explicit:
- `restore_state` restores CPU registers/pipeline while retaining breakpoints already configured on the existing CPU/debugger session.
- `from_saved_state` creates a fresh CPU and initializes its debugger-session breakpoint list as empty.

Regression test: `hardware_breakpoints_are_debugger_session_state_not_save_state`. Code commit: [5e1e0d0](https://github.com/Likounsee/PeaceEmu-GB/commit/5e1e0d0d10f832c28240ed8c6b5fff6eec231b61). This does not serialize debugger presentation state or alter emulated CPU state.


## PPU brightness coefficient clamp — 2026-12-05

The BLDY register stores a 5-bit EVY value, but the hardware effect coefficient is limited to 0..=16. The GPU previously passed values 17..=31 directly into the brighten/darken interpolation, where the calculation uses `16 - EVY`; this could underflow and produce invalid blend weights. Both brightness-increase and brightness-decrease paths now clamp EVY to 16 before interpolation. Regression test `brightness_coefficients_above_sixteen_are_clamped_for_both_effects` checks the saturation behavior for every value 17..=31 against EVY=16.

Code commit: [f7fb566](https://github.com/Likounsee/PeaceEmu-GB/commit/f7fb566b43dee5fcb6c60c868c8f696f9f125645). CI run [47529265541](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47529265541) passed workspace check, workspace tests, debugger-feature check and debugger-feature tests on Ubuntu, macOS and Windows. This closes one narrow PPU arithmetic defect; it does not complete the PPU mapping/access-phase audit or Phase 1.


## OBJ 8bpp tile-number alignment — 2026-12-05

The OBJ renderer used the raw 10-bit tile number as a 32-byte VRAM offset in both mapping modes. In 2D mapping, 8bpp OBJ tiles occupy 64 bytes and tile-number bit 0 is ignored; the base tile must therefore be aligned down to an even tile number. In 1D mapping, tile numbering remains based on 32-byte units and odd base indices are valid. A shared `ObjAttrs::tile_base` helper now applies the mode-specific rule in both normal and affine OBJ rendering. Regression test `eight_bpp_obj_tile_number_alignment_depends_on_mapping_mode` renders the same odd tile number against distinct VRAM contents in both modes and verifies the correct source tile is selected.

Hardware references: [GBATEK — OBJ Tile Number and Character Mapping](https://mgba-emu.github.io/gbatek/#lcd-obj-vram-character-tile-mapping), [Tonc — Sprite tile numbering](https://www.coranac.com/files/tonc.pdf#page=68). The Tonc note is important here: odd 8bpp indices can be meaningful in 1D mapping because the base is still addressed in 32-byte units; the even alignment rule is specific to 2D mapping.

Code commits: [6ec3bc9](https://github.com/Likounsee/PeaceEmu-GB/commit/6ec3bc9c2640c35931dd676050ca8262e7d772df), [ae61128](https://github.com/Likounsee/PeaceEmu-GB/commit/ae6112880e11a2d1499b4e8215a3f65d0f8d9413). CI run [47529690099](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47529690099) is queued/pending; this change is not yet considered validated. The earlier run [47529673673](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47529673673) was superseded/cancelled before completing the matrix.


## OBJ scanline rendering cycle budget — 2026-12-05

The OBJ renderer previously attempted to draw every vertically intersecting OAM entry, without modeling the GBA's finite per-scanline OBJ rendering budget. It now evaluates eligible objects in OAM order and stops when the remaining budget cannot cover the next object. The budget is `308 * 4 - 6 = 1226` cycles normally, or `240 * 4 - 6 = 954` when DISPCNT bit 5 disables OBJ processing during H-Blank. Normal OBJ cost is its horizontal size in pixels; affine OBJ cost is `10 + 2 * horizontal_size`, using the doubled bounding-box width for affine double-size objects. Objects that intersect the scanline vertically consume budget even when fully outside the horizontal display area, matching Nintendo's warning about non-displayed off-screen OBJs. Hidden OBJ entries do not consume budget.

The bounding-box calculation is shared with affine rendering. Regression coverage verifies off-screen OBJ budget consumption, both DISPCNT bit-5 configurations, exhaustion at the 64-pixel normal-OBJ threshold, 8bpp tile alignment in normal and affine sprites, and the Nintendo cost table values (8, 26, 64, 138, 266 cycles).

Hardware source: Nintendo AGB Programming Manual v1.22, §6.3.1, pp.59–60. It specifies the `(H dots * 4 - 6) / rendering cycles` formula, 308 versus 240 dots depending on DISPCNT[d05], and the normal/affine cycle table. [Manual PDF](https://mutantstargoat.com/~nuclear/tmp/gba_prog_manual.pdf#page=59).

Implementation commits: [76173be](https://github.com/Likounsee/PeaceEmu-GB/commit/76173bed98ef23281382e500951b18e72d74ffbb), [4001796](https://github.com/Likounsee/PeaceEmu-GB/commit/4001796887d68b36c6bf0fd2b244a35684800e21), [a7d5881](https://github.com/Likounsee/PeaceEmu-GB/commit/a7d58812e558f5c7fdff5e922e5c1d4597416f2e). CI for the complete source change is pending; do not treat it as fully validated until Ubuntu, macOS and Windows finish.


## Reprise — état réel des phases au 2026-12-05

La Phase 1 reste **incomplète**. Les corrections CPU/bus, mémoire, sauvegardes, DMA, PPU et les premiers modes SIO sont présentes sur `main`, mais elles ne constituent pas encore une implémentation complète du bloc de communication.

Travail SIO restant confirmé par le code et les checkpoints précédents :
- Finaliser le mode multiplayer : transfert/horloge synchronisés par un endpoint commun, comportement de déconnexion et erreurs, et validation du timing.
- Finaliser UART : génération et échantillonnage des bits, start/stop, parité, CTS et timing dérivé du baud rate dans le cœur, au lieu de déléguer des octets déjà décodés à l'hôte.
- Finaliser JOYBUS : protocole et timing de ligne, au-delà de l'exécution de commandes hôte déjà décodées.
- Compléter l'audit des effets open-bus non résolus et des accès PPU/bus. Les comportements non documentés restent volontairement non implémentés tant qu'une trace matérielle ou une fixture reproductible ne les établit pas.

Les modes SIO 8/32 bits, GPIO et les premières couches multiplayer/UART/JOYBUS ont des implémentations partielles et des tests. Ne pas les marquer comme complets sur la seule base de leurs registres ou de leurs points d'entrée hôte.

La Phase 2 audio/timing a commencé en parallèle : les FIFO Direct Sound, leur power-gating, les déclenchements par timers/cascade et leur DMA ont déjà des tests d'intégration sur `main`. Voir `PHASE2_AUDIO_AUDIT.md`.

**Dernier lot audio ajouté après le checkpoint précédent :** le resampler revalide maintenant les fréquences restaurées depuis un save state et réinitialise une phase finie mais hors de son intervalle valide. Une régression couvre les fréquences et phases finies extrêmes. Commits : `a15c532` et `8ff4bdc`. La CI n'a pas encore été confirmée pour ce lot.


## Follow-up hardening — December 2026

- Normal serial transfer completion now validates the selected mode before clearing the active/busy state. A stale normal-transfer completion cannot cancel a multiplayer transfer. Regression test: `normal_serial_completion_does_not_clear_multiplayer_transfer`.
- Externally clocked normal 8/32-bit transfers expose an explicit completion entry point; internal-clock transfers and GPIO/JOYBUS modes reject that path. The normal serial timing tests cover all supported transfer sizes and clock rates at their exact deadlines.
- UART currently exposes host-adapter boundaries for baud/data/parity configuration, transmit-byte handoff/completion, CTS gating, receive injection, FIFO state and error/IRQ handling. Tests now exercise configuration decoding, TX in-flight serialization, FIFO order, receive overflow and read-to-clear error behavior.
- Multiplayer link endpoints expose parent/child status, transfer-busy lifecycle and four received data slots; two-endpoint exchange and save-state behavior have regression coverage.
- GPIO pin direction/latch/input behavior and JOYBUS host-command/register paths have dedicated tests.
- **Important boundary:** UART is not yet a bit-level electrical/clocked implementation. The host adapter still owns line timing, bit sampling and frame decoding. Multiplayer clock edges and JOYBUS electrical timing likewise remain host-adapter responsibilities. Do not mark SIO complete on the basis of register/API coverage alone.
- Open-bus CPU store semantics and the unresolved DMA-to-CPU visibility window remain open pending hardware-backed traces; the earlier restrictions in this audit still apply.

Validation: GitHub Actions run [47549005811](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47549005811) passed on Ubuntu, macOS and Windows, including workspace and debugger-feature checks/tests, at commit `f52de4f`. This validates compilation and automated tests, not hardware equivalence.


## Phase 1 follow-up — JOYBUS mode isolation — 2026-12-05

The JOYBUS host adapter now has an explicit mode-isolation regression test. Host commands, transmit-word writes and receive-word reads are rejected while RCNT selects GPIO mode and after the controller leaves JOYBUS mode; the same operations remain available while JOYBUS is selected. This protects the boundary between the decoded host-command API and the hardware-visible SIO mode. It does **not** implement JOYBUS line framing, MSB-first bit timing, open-drain electrical behavior or cycle-accurate command completion.

Test: `joybus_host_adapter_rejects_commands_and_register_access_outside_joybus_mode`. The test is included in commit [dae31e0](https://github.com/Likounsee/PeaceEmu-GB/commit/dae31e083ece3172c4c083df93d451eb20b22617). GitHub Actions run [47553154685](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47553154685) passed workspace check, workspace tests, debugger-feature check and debugger-feature tests on Ubuntu, macOS and Windows.

Phase 1 remains **in progress**. UART bit generation/sampling, synchronized multiplayer clock edges, JOYBUS line timing and hardware-backed open-bus corner cases remain unresolved.


## Phase 1 follow-up — UART completion scheduling and clock restoration — 2026-12-05

The framed UART transmit path now schedules a core-side `UartTransmitComplete` event after the exact integer-cycle duration of the encoded frame: `floor(bit_count * 16,777,216 / baud)`. The event is appended to the scheduler enum so historical serialized event discriminants remain stable. At the deadline the serial controller completes TX and raises the configured serial IRQ. A host line adapter may still clock the returned bit levels itself and complete early; that path cancels the scheduled fallback. Disabling UART TX or leaving UART mode also cancels the pending event, preventing an old deadline from completing a later byte.

`UartBitClock::new_with_remainder` restores the fractional baud accumulator from a host-side save state. The core save-state regression also confirms that an in-flight UART completion deadline survives a GBA save/restore round trip.

Regression tests: `uart_frame_transmit_completes_at_scheduled_hardware_deadline`, `host_uart_completion_cancels_the_scheduled_fallback`, `uart_frame_completion_deadline_survives_save_state_restore`, `disabling_uart_tx_cancels_its_old_completion_event`, and `uart_bit_clock_restores_fractional_phase_exactly`.

**Boundary remains important:** this is scheduler-owned TX completion timing, not a complete electrical UART implementation. The host adapter still owns line transitions and RX bit sampling/framing. Multiplayer clock synchronization and JOYBUS line timing also remain incomplete.

Implementation commits: [8b96722](https://github.com/Likounsee/PeaceEmu-GB/commit/8b96722), [7a4a0bc](https://github.com/Likounsee/PeaceEmu-GB/commit/7a4a0bc2aa73d031ceba1c53be987a2fad81ae29), [cbfce06](https://github.com/Likounsee/PeaceEmu-GB/commit/cbfce06240d4a365140b4d215eebb8aabd498f25), [728a199](https://github.com/Likounsee/PeaceEmu-GB/commit/728a199e31f551f5ecb9f23c2307de063c625cec). GitHub Actions run [47565017346](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47565017346) passed workspace check/tests and debugger-feature check/tests on Ubuntu, macOS and Windows. This is automated validation, not hardware-equivalence certification.


## Phase 1 follow-up — scheduler overflow safety — 2026-12-05

Scheduler-relative deadlines, cycle advancement and fast-forward now use saturating arithmetic. A timestamp close to `usize::MAX` can no longer wrap the event queue back to an earlier time or panic during debug execution. Regression test: `scheduler_timestamp_and_deadlines_saturate_instead_of_wrapping`.

GitHub Actions run [47565849556](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47565849556) passed workspace check/tests and debugger-feature check/tests on Ubuntu, macOS and Windows at commit [619aa62](https://github.com/Likounsee/PeaceEmu-GB/commit/619aa620394eee9fe433defd520fcdb62f2da0e5).

This is defensive scheduler hardening, not a resolution of the remaining SIO electrical timing or hardware-backed open-bus findings. UART still delegates line transitions and RX sampling to the host adapter.


## Phase 1 follow-up — UART fractional timing coverage — 2026-12-05

The host-facing UART frame path now exposes the exact CPU-cycle/baud ratio and a drift-free `UartBitClock` with restorable fractional remainder. Core-side transmit completion is scheduled for the full start/data/parity/stop frame duration, with early host completion cancelling the fallback deadline. The regression matrix covers every supported baud rate, 7/8-bit data widths and parity/frame modes, plus save-state restoration of an in-flight completion deadline.

Regression coverage: `uart_bit_clock_distributes_fractional_cycles_without_long_term_drift`, `uart_bit_clock_restores_fractional_phase_exactly`, `uart_frame_deadlines_match_fractional_clock_for_all_baud_and_frame_modes`, and `uart_frame_completion_deadline_survives_save_state_restore`.

GitHub Actions run [47568496707](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47568496707) passed workspace and debugger-feature checks/tests on Ubuntu, macOS and Windows. The later audio regression run [47569754795](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47569754795) also passed all three platforms.

This remains a framed host-adapter boundary, not a complete core-owned UART line engine: bit transitions and RX sampling are still supplied by the host. Multiplayer clock synchronization, JOYBUS electrical timing and hardware-backed open-bus corner cases remain open.


## Phase 1 follow-up — GPIO output pin inspection API — 2026-12-05

The host-facing serial GPIO boundary exposes the RCNT direction mask and driven-high output levels, and accepts externally driven input levels while detecting enabled falling edges on SI. The API reports pin direction and levels only; it does not emulate cable propagation, electrical contention, or multiplayer clock synchronization. The work is recorded in commit [5301234](https://github.com/Likounsee/PeaceEmu-GB/commit/530123483a43ced09d417cedbf3d5639a71fc634).



## Phase 1 follow-up — JOYBUS status and reset IRQ semantics — 2026-12-05

The JOYSTAT receive/send status flags now follow the documented hardware directions: a local JOY_TRANS write sets receive-status bit 1, and a local JOY_RECV read clears send-status bit 3. The host command paths apply the corresponding flag transitions when receiving command 0x15 and completing command 0x14.

JOYCNT's reset-command IRQ enable is bit 6. Only the Device Reset command (0xFF) requests the serial IRQ through this enable; ordinary data commands 0x14/0x15 do not. This deliberately avoids treating undocumented command IRQ behavior as established hardware semantics.

Regression coverage: JOYSTAT flag transitions, JOYCNT bit-6 readback/acknowledgement, reset-only IRQ behavior and ordinary data-command no-IRQ behavior. GitHub Actions run [47576452995](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47576452995) passed workspace and debugger-feature checks/tests on Ubuntu, macOS and Windows.

This remains a decoded host-command interface. JOYBUS electrical line behavior, open-drain signaling, MSB-first bit framing and cycle-accurate command timing are not implemented by this change.


## Phase 1 follow-up — UART FIFO save-state hardening — 2026-12-05

UART TX/RX FIFO lengths are now clamped to the physical four-byte FIFO capacity before every UART register read/write and before host TX/RX byte operations. This prevents malformed serialized lengths from becoming out-of-bounds indices or invalid FIFO status. Regression test: `malformed_uart_fifo_lengths_are_clamped_before_access`, including receive-overrun/error and subsequent TX FIFO access. Implementation: [d2dc782](https://github.com/Likounsee/PeaceEmu-GB/commit/d2dc782919303ce3f4a8dd5c370c89e76364da09). GitHub Actions run [47577967563](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47577967563) passed workspace and debugger-feature checks/tests on Ubuntu, macOS and Windows.

This is corrupted-state hardening only. UART bit generation/sampling, multiplayer clock synchronization and JOYBUS electrical timing remain incomplete; host adapters still own line-level transitions and RX sampling.

## Phase 1 follow-up — UART scheduled-frame fractional phase — 2026-12-05

The core-owned UART fallback deadline now uses the same rational CPU-cycle/baud accumulator as the host-facing `UartBitClock`. Fractional CPU cycles are carried between consecutive frames at an unchanged baud rate, avoiding the per-frame truncation drift that occurred when each complete frame was rounded independently. A baud-rate change resets the accumulator. Disabling TX or leaving UART mode cancels the stale completion event and resets the accumulator; the RCNT transition path also aborts and resets the UART transmitter when its mode becomes inactive.

The new scheduler-side tests compare 10,000 mixed 10/11-bit frames at each of the four supported baud rates against `UartBitClock`, and verify phase reset on baud changes. The save-state migration initializes the newly added accumulator to zero for older serial-controller layouts; the accumulator itself is persisted in current states so a resumed transmission sequence retains its fractional phase.

Implementation: [1c745f5](https://github.com/Likounsee/PeaceEmu-GB/commit/1c745f544f5e16b132b3fe8067f158ec0da6babf), [6ab35e0](https://github.com/Likounsee/PeaceEmu-GB/commit/6ab35e050eb22df510ca0effd4a8afbb86e1c891), with migration/regression fixture refinement [c137285](https://github.com/Likounsee/PeaceEmu-GB/commit/c137285ecf1ca39e6e32616d62d7c6464e42cc1d). GitHub Actions run [47579148251](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47579148251) passed workspace check/tests and debugger-feature check/tests on Ubuntu, macOS and Windows.

This only corrects the core's scheduled whole-frame completion deadline. It does not move bit-level line generation, electrical transitions or RX sampling into the core; those remain the host adapter's responsibility. UART electrical timing, multiplayer synchronization, JOYBUS line timing and hardware-backed open-bus corner cases remain open.


## Phase 1 follow-up — JOYBUS MMIO word-access semantics — 2026-12-06

The CPU-facing JOYBUS MMIO path now distinguishes 32-bit register transactions from two independent 16-bit accesses. A word read from JOY_RECV returns the complete receive word and clears JOYSTAT Send Status Flag (bit 3); halfword reads do not clear it. A word write to JOY_TRANS updates the complete transmit word and sets JOYSTAT Receive Status Flag (bit 1); two halfword writes update the register halves but do not set that flag. Other I/O word writes retain the ordinary two-halfword fallback. The host command 0x14 clears bit 1, while command 0x15 sets bit 3.

Regression tests: `joybus_receive_status_clears_only_on_a_32_bit_receive_register_read` and `joybus_receive_status_flag_requires_a_word_transmit_write`. Hardware semantics were checked against the Nintendo AGB Programming Manual's JOYBUS register description; see the JOYBUS references already listed in the source research. GitHub Actions run [47581959945](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47581959945) passed workspace checks/tests and debugger-feature checks/tests on Ubuntu, Windows and macOS.

This completes the documented access-width behavior for these JOYBUS status flags at the CPU MMIO boundary. It does not implement JOYBUS electrical line signaling, bit framing, open-drain behavior or cycle-accurate command timing; those remain host-adapter responsibilities.


## Phase 1 follow-up — UART FIFO-empty interrupt edge — 2026-12-06

A core-level integration regression now verifies the UART transmit FIFO-empty interrupt at the actual dequeue boundary. With two queued bytes, removing the first byte does not assert the interrupt; removing the final queued byte asserts it as that byte enters the transmit shift register. The in-flight frame still blocks a subsequent dequeue, and FIFO mode does not incorrectly raise the non-FIFO transmit-completion IRQ.

Regression test: `uart_fifo_empty_irq_fires_when_last_queued_byte_moves_to_shift_register` in `gba.rs`. This is an integration-level check of the core API and interrupt controller, complementing the existing FIFO register and frame-deadline tests.

This does not implement core-owned UART electrical bit transitions or receive sampling. Those, multiplayer synchronization and JOYBUS line timing remain open.


## Phase 1 follow-up — UART external CTS state and save-state restoration — 2026-12-06

Added a regression confirming that CTS is treated as an externally driven line rather than persistent GBA state. The current UART line level is intentionally not serialized; restoring the preceding serial-controller save-state layout returns CTS to its disconnected/not-ready default, while the emulated UART configuration remains intact. This prevents a host adapter's transient line state from being silently persisted across save-state restoration.

Regression test: `uart_cts_input_is_external_and_resets_after_save_state_migration` in `iodev.rs`.


## Phase 1 follow-up — GPIO SI direction-transition edge regression — 2026-12-06

Added an end-to-end GPIO regression for SI changing between input and output while the external line changes level. It confirms that externally driven transitions are ignored while SI is configured as an output, releasing SI while the external line is already low does not synthesize a falling edge, and a later genuine high-to-low transition raises the serial IRQ when enabled.

Regression test: `gpio_si_direction_changes_do_not_create_synthetic_falling_edges` in `iodev.rs`.


## Phase 1 follow-up — UART receive FIFO overrun preservation — 2026-12-06

Added a GBA-level regression for receive FIFO saturation. After four bytes fill the UART RX FIFO, a fifth byte must raise the configured serial interrupt and set the read-to-clear SIOCNT error flag without overwriting or reordering the four queued bytes. Draining all four bytes must restore the RX-empty status bit.

Regression test: `uart_receive_fifo_overrun_preserves_queued_bytes_and_sets_read_to_clear_error` in `gba.rs`. This covers the full-FIFO overrun path and its externally visible status/IRQ behavior; UART electrical bit sampling remains host-adapter driven.


## Phase 1 follow-up — UART receive FIFO frame-error preservation — 2026-12-06

Added a regression for a parity/framing error arriving while the four-byte UART receive FIFO already contains valid data. The erroneous frame sets the read-to-clear SIOCNT error flag and requests the configured serial IRQ, but is not enqueued and does not overwrite or reorder the four valid bytes. The test then drains the original bytes in order.

Regression test: `uart_fifo_frame_error_preserves_already_received_bytes` in `iodev.rs`. This is coverage of the completed-frame decoder/core boundary; bit-level RX sampling is still performed by the host adapter.

## Phase 1 follow-up — GPIO direction and input multiplexing — 2026-12-06

Added a register-level regression for all four GPIO pins (SC, SD, SI and SO). The test verifies that RCNT direction bits select between the GBA output latch and externally driven input levels, that the exposed output-state API reports only pins configured as outputs, and that changing the output latch does not disturb external input readings. It also checks the high-level input state used for disconnected pull-ups.

Regression test: `gpio_pin_reads_mux_external_inputs_and_gba_outputs_by_direction` in `iodev.rs`. This expands GPIO pin-state coverage; electrical edge timing and peripheral-specific line behavior remain open.

## Phase 1 follow-up — exhaustive GPIO pin multiplexing — 2026-12-06

Added a complete combinatorial regression for the four RCNT GPIO pins. It iterates all 16 direction masks, 16 output-latch values and 16 external-input patterns (4,096 combinations), checking both the host-facing GBA output-enable/output-high masks and the CPU-visible RCNT pin readback. This validates the current pin-multiplexing truth table; it does not cover electrical propagation delay or peripheral-specific serial protocols.

Regression test: `gpio_pin_mux_matches_every_direction_latch_and_external_input_combination` in `iodev.rs`.


## Phase 1 follow-up — multiplayer invalid player-ID rejection — 2026-12-06

Added an end-to-end GBA regression for untrusted multiplayer completion metadata. A host completion with player ID 4 must be rejected without clearing Start/Busy, publishing any receive words, or raising the serial IRQ. The same in-flight transfer is then completed with valid player ID 3 and a communication error, verifying local SIOMLT_SEND insertion, all four receive slots, player/error status bits, and the configured serial IRQ.

Regression test: `multiplayer_invalid_player_id_does_not_consume_transfer_or_raise_irq` in `gba.rs`. This hardens the host/core multiplayer boundary; physical link clock generation and true cable timing remain outside this test.


## Phase 1 follow-up — UART CTS frame-boundary behavior — 2026-12-06

Added a GBA-level regression for the external active-low CTS gate. A deasserted CTS prevents a queued byte from entering the transmitter; asserting CTS allows the first frame; deasserting CTS during that frame does not abort it but blocks the next queued frame after completion; reasserting CTS resumes transmission in FIFO order.

Regression test: `uart_cts_blocks_new_frames_without_aborting_an_in_flight_frame` in `gba.rs`. This validates frame-boundary flow control at the public core API; physical UART bit timing remains host-adapter driven.


## Phase 1 follow-up — UART transmitter disable during an in-flight frame — 2026-12-06

Added a GBA-level regression ensuring that disabling UART TX cancels the core's scheduled frame-completion fallback and clears the in-flight transmitter state. Re-enabling TX and starting a new frame must not be affected by the stale completion from the discarded frame.

Regression test: `disabling_uart_transmitter_cancels_its_scheduled_completion` in `gba.rs`. This covers frame lifecycle cancellation; physical bit sequencing remains host-adapter driven.


## Phase 1 follow-up — DMA bus/event boundary audit — 2026-12-06

Re-audited the DMA transfer-unit path from `Gba::single_step` through `DmaController::perform_work` and `DmaChannel::transfer_unit` into `SysBus::dma_load_16/32` and `dma_store_16/32`. Each source read and destination write advances the shared scheduler timestamp through `SysBus::add_cycles`, but scheduler events are dispatched by `Gba::run` only after the complete `single_step` returns. A DMA unit currently performs its read and write inside one `transfer_unit` call, so a GPU/timer event whose deadline falls between those bus accesses is not applied until after the destination access. In particular, the DMA video-access gate observes GPU status flags that may be stale relative to the advanced scheduler timestamp.

This is a concrete event-ordering boundary in the current architecture, not yet a confirmed hardware-visible failure: changing it safely requires separating DMA read and write phases or introducing a bus-owned event-dispatch contract without re-entering the emulator scheduler through aliased `SysBus` state. No speculative behavior change was made. Next work should add a regression with a DMA read/write pair straddling a documented HBlank/VBlank transition, then implement the smallest safe phase split and verify CPU/DMA priority and waitstate accounting.

The audit also reconfirmed that pending DMA channels are selected in channel-number priority order and that only one transfer unit is executed per `single_step`. The current CI at commit `e8aafa4` is green on Linux, macOS and Windows, including debugger-feature tests. This audit adds no new hardware-conformance claim.
