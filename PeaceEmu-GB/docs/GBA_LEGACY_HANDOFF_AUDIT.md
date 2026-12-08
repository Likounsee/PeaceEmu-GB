# AGB-to-SM83 legacy handoff: architecture audit

**Status:** design audit / implementation boundary, based on the current source tree at the time of this change. This document distinguishes observed code facts from hardware behavior that still requires authoritative validation.

## Executive finding

The current emulator is composed of two independent machine implementations. The GBA core owns an ARM7TDMI, a GBA system bus and scheduler, GBA I/O devices, and a GBA GPU. The GB core owns an SM83, a separate GB memory bus, a separate PPU, timer, APU, and cartridge. The desktop bridge currently runs the GBA BIOS and, after its request, constructs a new GB machine from the already-parsed GB cartridge. It preserves the cartridge object and mapper state, but it does not transfer the GBA's physical machine state into the GB core.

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
- The already-parsed GB cartridge is moved into the GB machine; mapper and battery-RAM state are not reconstructed from ROM bytes.
- The new GB machine initializes its own CPU, bus, timer, APU and PPU. Without external CGB firmware, it uses the selected profile's post-boot register/device state. With external firmware, the GB bus and PPU are reset for that boot image.
- The GBA and GB cores have distinct scheduler, audio, memory, graphics and save-state implementations.

### Not yet established; do not hard-code assumptions

The current code does not establish which exact GBA registers, VRAM/WRAM regions, palette data, interrupt flags, timer phase, sound state, LCD timing, or bus latches survive the physical compatibility-mode transition. Nor does it establish the exact initial SM83 register values and internal CGB system-ROM execution sequence for all supported cartridge classes. These require primary hardware documentation, trusted hardware traces, or validated test ROMs. The existing model-specific post-boot profiles are useful for direct-start compatibility but are not proof of the AGB transition sequence.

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
