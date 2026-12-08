# AGB-to-SM83 legacy handoff: architecture audit

**Status:** design audit / implementation boundary, based on the current source tree at the time of this change. This document distinguishes observed code facts from hardware behavior that still requires authoritative validation.

## Executive finding

The current emulator is composed of two independent machine implementations. The GBA core owns an ARM7TDMI, a GBA system bus and scheduler, GBA I/O devices, and a GBA GPU. The GB core owns an SM83, a separate GB memory bus, a separate PPU, timer, APU, and cartridge. The desktop bridge runs the GBA BIOS and, after its validated request, moves the physical EWRAM/IWRAM allocations into the GB memory decoder while preserving the already-parsed cartridge and mapper. The two CPU/device graphs remain separate, and the host still constructs a GB machine rather than continuing a unified physical machine lifecycle.

A true transition is therefore not a small register-copy operation. It requires an explicit machine lifecycle and a documented mapping of the hardware state that survives the AGB compatibility-mode switch.

## Source-backed ownership map

| Subsystem | Current owner | Relevant state | Handoff implication |
|---|---|---|---|
| ARM7TDMI | `GameBoyAdvance` | CPU pipeline/register state, BIOS execution PC | The current host stops polling the GBA and switches to a separate SM83 object. No architectural CPU-state conversion exists. |
| GBA system bus | `SysBus` | BIOS, EWRAM, IWRAM, Game Pak, wait-state tables, open-bus latches, DMA state | The bus is coupled to the ARM core, scheduler and I/O devices. It cannot be replaced by simply reusing the GB `MemoryBus`. |
| GBA I/O | `IoDevices` | interrupts, timers, DMA, keypad, WAITCNT, HALTCNT, serial, sound, GPU reference | The I/O structure includes shared scheduler/system-bus pointers and a GBA-specific device model. |
| GBA GPU | `Gpu` | DISPCNT, DISPSTAT, VCOUNT, palette RAM, VRAM, OAM, scanline buffers | The GB PPU has a different state representation and rendering pipeline. There is no conversion or shared video-memory owner yet. |
| GB cartridge | Desktop host / then GB bus | parsed cartridge, mapper, battery RAM | The existing parsed object is moved into the GB bus, avoiding reparsing and preserving mapper state. This is the one explicitly preserved hardware component today. |
| GB memory bus | `MemoryBus` | cartridge, VRAM, WRAM, OAM, HRAM, IO, timer, serial, APU, DMA, CGB palettes and boot-ROM mapping | It is initialized from model-specific defaults; it does not adopt GBA memory/device state. |
| GB PPU | `Ppu` | dot, line, mode, STAT edge, window line, framebuffer and render buffers | It is created in post-boot state, or reset for an external CGB boot ROM. It is not continued from the GBA GPU. |
| Scheduling | Both cores independently | GBA event scheduler and frame overshoot; GB dot stepping and per-device clocks | The host currently changes timing domains at the boundary rather than transferring a common master-clock phase. |
| Audio | Both cores independently | GBA SoundController and GB APU | No audio phase/state bridge is implemented. |
| Save states | Both cores independently | Separate serializers and validation | No serialized host lifecycle currently spans both cores or a transition boundary. |

## Confirmed behavior versus unknown hardware behavior

### Confirmed by the implementation

- The GBA core exposes the physical GB/CGB cartridge-detect input as read-only WAITCNT bit 15.
- The legacy request is gated by cartridge detect, DISPCNT bit 3, ARM7 execution still in the BIOS address range, and HALTCNT STOP.
- The desktop host runs the supplied 16 KiB AGB BIOS before observing that request.
- The GBA core produces a consuming LegacyModeSwitchHandoff token that retains the exact request snapshot alongside the physical EWRAM/IWRAM allocations until the desktop bridge consumes it.
- The GB machine stores the request provenance as GbaLegacyHandoffMetadata, validates its invariants, and serializes it with the machine state.
- The already-parsed GB cartridge is moved into the GB machine; mapper and battery-RAM state are not reconstructed from ROM bytes.
- The new GB machine initializes its own CPU, bus, timer, APU and PPU. Without external CGB firmware, it uses the selected profile's post-boot register/device state. With external firmware, the GB bus and PPU are reset for that boot image.
- The GBA and GB cores have distinct scheduler, audio, memory, graphics and save-state implementations.

### Not yet established; do not hard-code assumptions

The current code does not establish which exact GBA registers, VRAM/WRAM regions, palette data, interrupt flags, timer phase, sound state, LCD timing, or bus latches survive the physical compatibility-mode transition. Nor does it establish the exact initial SM83 register values and internal CGB system-ROM execution sequence for all supported cartridge classes. These require primary hardware documentation, trusted hardware traces, or validated test ROMs. The existing model-specific post-boot profiles are useful for direct-start compatibility but are not proof of the AGB transition sequence.

## Hardware research update: shared physical RAM and bus ownership

The first source pass above identified the two cores' separate software-owned memory arrays. A second pass against GBATEK and the GBdev special-modes research narrows the physical mapping significantly. This changes the eventual design: some CGB-visible RAM is not newly allocated RAM; it aliases GBA memory that is already present.

| Physical resource | GBA-side resource | CGB-side role | Switching condition | Evidence / confidence |
|---|---|---|---|---|
| Cartridge-slot switch | Cartridge bus and joypad routing; cartridge voltage selection | CGB cartridge bus and joypad availability | Mechanical cartridge detect switch | Described consistently by GBATEK and Copetti; exact electrical timing still needs a trace. |
| EWRAM | 256 KiB external work RAM | CGB WRAM banks (32 KiB logical CGB space) | Cartridge-slot switch | GBdevWiki explicitly describes EWRAM being reused as CGB WRAM. GBATEK provides a byte-lane/address map. |
| IWRAM | 32 KiB internal work RAM | CGB VRAM (16 KiB logical CGB space, two 8 KiB banks) | DISPCNT bit 3 / compatibility-mode transition | GBdevWiki explicitly describes IWRAM being reused as CGB VRAM and provides the four-byte lane mapping. It flags the exact instant of disconnection as unresolved. |
| GBA GPU VRAM / palette / OAM | GBA display memory | CGB display resources | Not fully established by the sources reviewed here | Do not assume these blocks are simply reused as the CGB PPU's VRAM/OAM/palette. Confirm with hardware traces and further documentation. |

### Consequences for the emulator architecture

1. The legacy GB memory bus must be capable of using externally owned backing stores or a bank/lane translation layer. Allocating fresh \`wram\` and \`vram\` arrays at handoff would lose the aliasing behavior.
2. The cartridge switch and DISPCNT request are distinct events. EWRAM/WRAM and cartridge/joypad routing can change with the physical switch, while IWRAM/VRAM changes with the software mode request. A single atomic \`handoff()\` that changes everything at one timestamp would erase this distinction.
3. The current GBA \`SysBus\` stores EWRAM and IWRAM as private byte arrays, while the GB \`MemoryBus\` owns separate \`wram\` and \`vram\` arrays. The next refactor should extract shared backing storage behind narrow interfaces, not copy buffers at transition time.
4. The IWRAM-to-VRAM mapping is byte-lane based, not a flat identity mapping. A translation test should verify all four byte lanes and both CGB VRAM banks before connecting the SM83 to that backing store.
5. The source notes a model exception: Game Boy Micro behavior differs because it lacks the physical cartridge switch. Keep that outside the first supported GBA/GBA SP transition path unless explicit model selection is introduced.

### Source notes and limitations

- [GBATEK — GBA Backwards Compatibility CGB Mode](https://mgba-emu.github.io/gbatek/#gba-backwards-compatibility-cgb-mode) documents the DISPCNT/HALTCNT/WAITCNT sequence and gives the GBA-address-to-CGB-address RAM map. GBATEK is a community technical reference, not a Nintendo-published specification.
- [GBdevWiki — Entering GBC mode manually on GBA](https://gbdev.gg8.se/wiki/articles/Gameboy_and_Gameboy_Color_special_modes_and_features#entering-gbc-mode-manually-on-gba-gba) documents the separate resource-switch conditions, EWRAM-to-WRAM and IWRAM-to-VRAM reuse, and byte-lane mapping. The page explicitly marks some timing details as unresolved and the document as work in progress.
- [Rodrigo Copetti — Game Boy Advance Architecture, “Becoming a Game Boy Color”](https://www.copetti.org/writings/consoles/game-boy-advance/#becoming-a-game-boy-color) corroborates the dual CPU design and physical redirection of joypad, cartridge and WRAM buses.

These references are sufficient to design the memory aliasing layer, but not to claim exact cycle-level switching or every retained register value. Those still require traces or trusted test ROM results.

## Implementation update: zero-copy RAM ownership transfer

A first executable memory-ownership increment is now implemented in the feature branch.

- The GBA core exposes a consuming `into_legacy_ram(self, request)` operation. The caller passes the exact `LegacyModeSwitchRequest` snapshot it observed; the core revalidates that snapshot immediately before moving RAM and returns the original machine unchanged if the request is stale or invalid.
- The desktop bridge invokes this only after the ARM7 has stopped and passes the two allocations to the GB machine constructor. `SysBus` uses `mem::take`, leaving empty boxed slices behind rather than allocating and zeroing replacement buffers. The already-parsed cartridge and mapper are still moved as before.
- The GB \`MemoryBus\` stores these boxes as its physical legacy backing stores. Its ordinary 16 KiB VRAM and 32 KiB WRAM arrays are empty in this mode, so there is no duplicate CGB RAM allocation and no buffer snapshot.
- CGB WRAM byte index \`i\` maps to EWRAM byte \`0x10000 + 2*i\`. This implements the documented low-byte-per-halfword mapping, including bank 0 at \`$C000-$CFFF\` and switchable banks 1-7 at \`$D000-$DFFF\`.
- CGB VRAM byte index \`i\` maps to IWRAM byte \`(i % 0x2000 % 0x1000) * 4 + (i / 0x2000) * 2 + ((i % 0x2000) / 0x1000)\`. This maps the four physical byte lanes to bank 0/1 and the \`$8000/$9000\` windows.
- CPU reads/writes, PPU VRAM reads, and CGB HDMA writes all route through the same alias helpers.
- The backing-store state is serialized as part of the GB machine. The optional physical RAM backing is appended to the serialized bus structure with a default. The outer GB save-state version is now 2 to include transition provenance; version 1 payloads are explicitly migrated.

### Tests added

- GBA RAM extraction is rejected before the validated BIOS request; successful extraction consumes the GBA machine, making a second extraction or accidental resume impossible through that owner.
- EWRAM mapping checks the low-byte selection, bank 0, bank 1, bank 7, and writes preserving the unused high byte.
- IWRAM mapping checks all four byte lanes, both VRAM banks, both 4 KiB windows, and PPU reads.
- Invalid physical RAM allocation sizes are rejected.
- GB machine save/load round-trips the aliased WRAM and VRAM values.

## Implementation update: typed handoff provenance and save-state continuity

The RAM transfer now carries its validated request context across the core boundary instead of reducing the transition to an anonymous pair of byte buffers.

- LegacyModeSwitchHandoff owns the exact LegacyModeSwitchRequest snapshot plus the EWRAM/IWRAM allocations. Its fields are private; the receiver must explicitly consume it through into_parts().
- The token is only created after GameBoyAdvance::into_legacy_ram(request) revalidates the full snapshot. Stale snapshots return the original GBA machine and do not move memory.
- The desktop bridge translates the request into GbaLegacyHandoffMetadata at the boundary. This keeps the standalone GB core independent of the GBA crate while retaining the BIOS PC/pipeline sample, cartridge-detect state, CGB request bit, STOP KEYINPUT sample and exact AGB scheduler timestamp at STOP.
- The timestamp is captured from the GBA scheduler after the CPU enters STOP; the scheduler is frozen at that boundary rather than being advanced to the end of the host frame. The GB machine rejects handoff metadata with a zero AGB clock epoch and serializes the nonzero epoch with its save state.
- After handoff, the GB machine counts elapsed CGB PPU master-clock dots only while validated GBA provenance is present. `gba_master_cycles()` exposes the corresponding AGB-domain position as `handoff_epoch + elapsed_cgb_dots * 4`, using the 16.78 MHz AGB clock and 4.19 MHz CGB dot clock. This remains valid with LCD disabled because the machine step path continues advancing its device clocks; a stopped SM83 contributes zero dots.
- The conversion is limited to the supported GBA compatibility profile, where native CGB KEY1 speed switching is disabled. It does not claim that the real internal CGB firmware phase has been executed or that AGB and CGB device state is shared.
- GameBoy retains this metadata for the lifetime of the compatibility machine. The constructor rejects metadata that does not satisfy the BIOS request invariants.
- GB save-state format is now version 3 and serializes the provenance and elapsed CGB dots together with the existing machine and physical RAM backing stores. Version 1 states migrate without handoff provenance; version 2 states preserve their provenance and start the newly introduced elapsed-dot counter at zero.
- Integration coverage verifies that the request reaches the GB machine, remains present after CGB boot-ROM startup, and survives save/load. Unit coverage exercises stale request rejection, metadata validation, elapsed-dot/AGB-cycle conversion, elapsed-clock save/load continuity, and version-1/version-2 save-state migration.

This records the transition's provenance; it does not claim that the GBA GPU, timers, interrupts, audio, scheduler or LCD timing have already been transferred.

### Typed execution-step boundary

`GameBoy::step` now returns a typed `StepOutcome` containing a `ClockAdvance` and `InterruptSnapshot` in addition to the existing machine-cycle/frame fields:

- `ClockAdvance` reports CPU T-cycles actually clocked, CGB master dots, the corresponding AGB master-cycle delta and absolute epoch when GBA provenance exists, the speed domain used for conversion, and whether the SM83 oscillator is stopped.
- `InterruptSnapshot` reports IF requests, IE enables, CPU-visible pending lines (including HDMA CPU-stall arbitration), and IF bits raised/cleared across the atomic step. It observes both CPU-bus timer/serial/DMA work and PPU events produced before the step returns.
- A CGB STOP speed-switch step is attributed to the speed active before the switch; the next step uses the new speed. The timer/serial/DMA domains remain clocked in CPU T-cycles, while PPU/APU/cartridge domains advance in CGB dots.

This is an observable synchronization contract, not a general-purpose priority event queue. CPU memory accesses are sampled before the corresponding T3 edge; CPU-clocked devices and dot-clocked devices then advance, collect interrupt requests, and commit IF once at the end of that edge. A device request therefore wins over a CPU IF clear/interrupt acknowledge immediately preceding the same edge, and simultaneous request sources are combined with bitwise OR. Interrupt edge reporting remains instruction-step granularity; this does not model sub-T-cycle electrical arbitration.

### Display/PPU boundary audit

The display-memory review confirms that the GBA GPU's own allocations must **not** be copied wholesale into the CGB PPU:

- GBA GPU owns separate 128 KiB VRAM, 1 KiB palette RAM and 1 KiB OAM allocations.
- The documented CGB compatibility mapping identifies GBA IWRAM as the CGB VRAM backing store. It does not establish GBA GPU VRAM, palette RAM or OAM as aliases of CGB VRAM, palette RAM or OAM.
- The GB memory bus therefore keeps its own CGB palette RAM and OAM, while CGB VRAM reads are backed by the transferred IWRAM lanes.
- When a supplied CGB boot image is used, \`MemoryBus::set_boot_rom\` resets the CGB IO/APU/timer/palette/serial state and \`Ppu::reset_for_boot\` resets LCD position and disables the LCD. The CGB firmware is responsible for initializing its own palette, OAM and LCD state. The GBA LCD position/registers are not carried over.
- The synthetic end-to-end test now starts a CGB boot image after the AGB BIOS, checks the reset LCD/LY state, executes CGB firmware reads from both transferred WRAM and VRAM, then save/loads while the CGB boot overlay is still mapped.

This is an intentional hardware boundary, not a missing bulk copy. Copying GBA GPU palette/OAM/VRAM into CGB display storage would invent a mapping that the cited compatibility documentation does not establish.

### Current boundary

This increment transfers RAM ownership; it does not yet model the cartridge switch's live availability while the ARM7 is still running, the exact IWRAM disconnect instant around DISPCNT/HALTCNT, or the GBA GPU's palette/OAM/LCD state. Those remain separate milestones. The hardware references explicitly mark the IWRAM disconnect timing as unresolved, so this code models the post-request backing-store mapping only.

## Recommended implementation sequence

### Phase 1 — typed transition contract (started in this change)

- Expose an immutable `LegacyModeSwitchRequest` snapshot from the GBA core only when all current request gates are satisfied.
- Include the ARM7 PC and next PC, cartridge-detect state, CGB-mode request, and STOP KEYINPUT sample so the host can log and validate the boundary without re-reading private device state.
- Keep the existing boolean predicate as a compatibility wrapper.
- Important: the request snapshot is not a completed physical handoff and does not transfer memory, PPU or CPU ownership.

### Phase 2 — hardware-state specification

- Create a register-by-register transition matrix with one of: retained, reset to documented value, inaccessible, or not yet known.
- For every retained memory region, specify the exact physical bank and aliasing behavior.
- Record evidence for every nontrivial value and add trace fixtures before implementing it.

### Phase 3 — lifecycle owner and atomic transition

- Introduce a host/core machine lifecycle such as `GbaRunning`, `LegacyTransitionPending`, and `GbLegacyRunning`, with transition validation and no partially applied state.
- Keep the GBA machine alive until the transition object has been fully validated and all transferable state has been extracted.
- Make frame pacing, input, audio output, save persistence and shutdown route through the lifecycle owner.
- Avoid duplicating the parsed cartridge or silently rebuilding its mapper.

### Phase 4 — device and bus state transfer

- Define explicit transfer structures for retained RAM, palette/VRAM/OAM data, interrupt/timer state, and clock phase only where hardware evidence supports retention.
- Refactor device ownership so the legacy PPU and bus can adopt the correct physical state without fabricating a post-boot state.
- Implement the internal CGB system-ROM phase as a distinct firmware mapping/execution path. A user-supplied external CGB boot ROM remains a diagnostic aid, not a replacement for the GBA's internal ROM.

### Phase 5 — save-state and conformance

- Serialize the lifecycle tag and every state item needed to resume before, during, or after the transition.
- Validate a decoded state completely before mutating the live machine.
- Add tests for DMG and CGB-only cartridges, mapper/battery RAM, PPU registers and timing, interrupt/timer phase, audio continuity, and repeated/invalid transitions.
- Validate against at least one independently sourced trace or test ROM and run the complete cross-platform CI matrix.

## Immediate blocker

The current GBA core's `SysBus` and `IoDevices` use shared references and scheduler connections, while the GB `MemoryBus` and `Ppu` are independent owned structures. A safe handoff cannot be implemented by moving the current `GameBoyAdvance` fields wholesale: the ARM core, bus, scheduler, and I/O graph are coupled, and the GB device model is not layout-compatible. The lifecycle refactor and hardware-state specification must precede any attempt to merge or transfer those objects.

## Validation status

This audit is a source-level architecture review. It does not claim cycle-accurate AGB-to-SM83 transition behavior or passing runtime tests. The typed request API added alongside this document needs the repository's Rust CI to validate compilation and integration.


## Cumulative scheduler timeline (incremental implementation)

- `MachineTimeline` now owns monotonic machine-wide counters for CPU T-cycles, CGB master dots, completed CPU/device steps and VBlank boundaries.
- `StepOutcome` includes the post-step cumulative snapshot as well as the per-step `ClockAdvance`.
- CPU T-cycles and CGB dots remain separate domains; CGB double-speed conversion is accounted from the speed active during the instruction, while the STOP fetch cycle is clocked at the old speed before oscillator halt; later STOP polls add zero time.
- Both bounded runners now consume the actual clock deltas emitted by `GameBoy::step`, instead of estimating elapsed dots from machine-cycle counts. This counts the STOP fetch cycle correctly while preventing later stopped polls from consuming the requested time budget.
- Timeline counters are serialized in save-state format v4. Explicit v1/v2/v3 payload decoders migrate older states with zero cumulative timeline history rather than inventing elapsed time. Existing GBA handoff elapsed-dot provenance remains preserved when migrating v3.
- Save-state validation checks the scheduler frame count against the PPU frame counter and, for GBA handoff machines, checks that cumulative CGB dots agree with the post-handoff elapsed-dot counter.
- This is a persistent monotonic timeline and an accounting boundary, not yet a shared priority event queue. Device clocks advance per T-cycle, with a shared interrupt-request commit point at each edge; exact sub-T-cycle electrical priority remains out of scope.


## Instruction-boundary and machine-cycle device scheduling

- The SM83 runs against a `LiveClockBus` connected to the same `MemoryBus` and PPU. Every requested CPU T-cycle advances timer/serial immediately; OAM DMA and HDMA move data on LCD dots, and each corresponding LCD dot advances PPU, APU and cartridge/RTC.
- Production execution no longer defers device clocks until the CPU micro-operation returns. `MachineScheduler::advance_t_cycle` is called while the CPU cycle is in progress; the bulk `advance_devices` helper remains for focused scheduler tests.
- `StepOutcome.scheduler` exposes a fixed-size, allocation-free phase trace (`CpuExecution`, `CpuClockDevices`, `Video`, `Audio`, `Cartridge`, `InterruptArbitration`). Device requests are committed only after all participating devices have advanced for the edge.
- The public `GameBoy::step` API still returns one completed instruction, but internally drains resumable CPU micro-operations. Each memory access advances to the T3 bus sample, executes against the live bus state, then completes the remaining T-cycles; DMA stalls retain the in-flight cursor.
- This is not yet a fully electrical bus model. T1/T2/T3/T4 are represented at machine-cycle granularity, bus accesses are sampled in T3, and sub-T-cycle address/data transitions remain simplified.


## Ordered CPU bus-operation trace

- `LiveClockBus` captures CPU-issued memory reads/writes, interrupt acknowledgement and STOP signals in a fixed-capacity 16-entry trace. The trace is allocation-free in the emulation hot path and reports overflow explicitly.
- `CpuBusTrace::timed_iter` exposes each operation with a 1-based T-cycle offset. The public instruction API merges per-micro-operation offsets into one instruction-relative trace.
- Regression tests verify opcode/immediate/data samples at T3, VRAM access immediately before the PPU enters mode 3, and OAM DMA countdown after an FF46 write sampled at T3.


## Resumable SM83 micro-operation execution

- Added a serializable `CpuMicroState` cursor and `Sm83::step_micro_op`, with explicit outcomes for a micro-operation, instruction retirement, a stalled CPU, STOP, and atomic fallback.
- The resumable decoder now covers all 245 legal base opcodes and all 256 CB-prefixed opcodes. An exhaustive base-opcode test rejects any legal opcode that falls through to `AtomicFallback`; a second exhaustive test verifies the CB instruction 2/3/4 machine-cycle schedules.
- Multi-cycle families expose their actual machine-cycle boundaries: immediate and 16-bit loads, register/memory transfers, ALU operations on `(HL)`, read-modify-write, indirect accumulator transfers, relative/absolute/conditional branches, CALL/RET/RETI, PUSH/POP/RST, interrupt entry, CB operations, STOP/HALT, 16-bit arithmetic, immediate ALU, high-page I/O, signed SP arithmetic and absolute `LD (a16),SP`.
- CB `BIT (HL)` performs a read without a write; other CB read-modify-write forms separate the read and write cycles. Interrupt entry is split into acknowledge/internal/stack/vector phases. HALT idle is resumable and wakes on pending interrupt; the HALT bug suppresses only the next opcode-fetch increment.
- `GameBoy::step_micro_op` sends each micro-operation through the central timer/DMA, PPU, APU, cartridge, interrupt and timeline scheduler. The serializable CPU cursor must be saved alongside the machine state when using this API.
- The CPU decoder still retires resumable work at machine-cycle boundaries, but the production adapter now samples memory in T3 and advances devices on every T-cycle. The exact electrical bus waveform and sub-T-cycle address/data timing are not modeled. Same-T-cycle interrupt arbitration is now explicit: timer/serial and PPU requests are accumulated while devices advance, then OR-latched into IF once at the edge boundary. The AGB-to-SM83 physical bus/CPU/PPU ownership transition and internal CGB system-ROM phase remain separate unfinished work.


## T-cycle device-clock dispatch (incremental)

The machine scheduler now advances CPU-clocked peripherals one T-cycle at a time instead of passing the complete machine-cycle delta to the timer/serial/DMA path in one batch.

- Timer and serial clock accounting is advanced one CPU T-cycle at a time. OAM DMA commits one byte every four CPU T-cycles and releases the external bus after 640 dots. CGB GDMA/HDMA commits one byte every two LCD dots; each 16-byte block occupies 32 dots, independent of normal/double CPU speed.
- The scheduler interleaves each CGB LCD dot at its corresponding point in that T-cycle sequence: one dot per T-cycle at normal speed and one dot per two T-cycles at CGB double speed.
- PPU mode transitions and HBlank DMA are therefore processed during the machine-cycle dispatch, before the next CPU micro-operation can access the bus.
- APU and cartridge/RTC clocks advance alongside each LCD dot, preserving their CGB master-dot clock domain.
- The STOP fetch machine cycle completes at the speed active before STOP; the oscillator then halts, so later STOP polls advance neither CPU T-cycles nor LCD dots. A CGB speed-switch STOP completes its final T-cycles in the pre-switch domain before toggling speed.
- Regression tests cover the TIMA falling edge at T-cycle 16, the 2:1 CPU-T-cycle/LCD-dot relationship in double speed, and HBlank DMA beginning on a PPU transition then consuming the remaining T-cycles of that same scheduler slice.

## T3 CPU bus sampling (incremental implementation)

The production SM83 path now uses `LiveClockBus` rather than a deferred bus adapter.

- Every memory read/write first advances T1 and T2, samples the CPU-visible bus in T3, then advances the remaining T3/T4 clock edges when the microcode completes its four-T-cycle request.
- Timer and serial advance during individual T-cycle edges. OAM DMA transfers one byte every four associated LCD dots; CGB GDMA/HDMA transfers one byte every two dots. PPU, APU and cartridge/RTC advance on each dot (one dot per T-cycle normally, one dot per two T-cycles in CGB double speed).
- A PPU mode transition is visible to the next bus sample; a VRAM access sampled immediately before the mode-3 edge remains valid, while accesses sampled after that edge are blocked.
- Writes that start OAM DMA are applied at their T3 sample. The remaining T-cycles in that machine cycle immediately advance the dot-clocked transfer; at normal speed the first byte is committed after four total dots. GDMA begins byte transfer at two-dot intervals; HBlank DMA schedules its block at the HBlank boundary and starts consuming dots on the following LCD dot.
- `CpuBusTrace::timed_iter` reports instruction-relative T-cycle sample offsets. Tests assert T3 offsets for opcode/immediate/data reads and writes.
- STOP's opcode and padding are fetched in the same machine cycle. The cycle finishes at the old speed before DIV reset/speed-switch handling; ordinary STOP then freezes subsequent device clocks.

The model is now T-cycle aware for device progression, T3 bus sampling, same-edge interrupt arbitration, progressive OAM DMA and progressive CGB DMA. The PPU samples one OAM entry every two mode-2 dots, latches the first ten Y-matching sprites for the scanline, and reuses that snapshot during rendering. OAM DMA owns the OAM port while active, so PPU OAM reads return unavailable data rather than racing a DMA write. OAM DMA commits one byte every four CPU T-cycles and completes after 640 normal-speed dots or 320 CGB double-speed dots. GDMA/HDMA commits one byte every two LCD dots; each block spans 32 dots, GDMA stalls for its full transfer and HBlank DMA schedules one block per HBlank. Cancellation finishes the active HBlank block before stopping. Save-state format v5 retains mode-2 sprite-selection latches; v1-v4 payloads migrate through their exact legacy PPU layout and rebuild the in-flight selection from the restored OAM image. Existing DMA payload fields remain unchanged; legacy double-speed DMA counters are normalized and already-copied legacy HDMA blocks are treated as stall-only on restore. The modeled same-dot policy is explicit: HDMA commits its VRAM byte before the PPU samples that dot, while active OAM DMA owns the OAM port and PPU reads return 0xFF. CGB OAM DMA models the documented opposite-bus access for cartridge ROM/SRAM and WRAM source pages; DMG remains HRAM-only. VRAM-source and invalid-page bus interactions, other electrical contention, address setup/data hold and sub-T-cycle timing remain simplified. The actual AGB-to-SM83 CPU/bus/PPU ownership transfer and internal CGB system-ROM phase remain unfinished.


### OAM DMA double-speed correction (save-state v6)
OAM DMA is clocked every four CPU T-cycles, not every four LCD dots. Its wall-clock duration is therefore 640 LCD dots at normal speed and 320 dots at CGB double speed. Version 6 stores remaining CPU T-cycles; versions 1–5 migrate while preserving the number of bytes already committed.
