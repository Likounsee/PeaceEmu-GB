# JOYBUS audit and implementation contract

**Snapshot:** 2026-12-04  
**Branch:** `main`  
**Implementation head:** `3cc20f7dceb4e8f6c1b263c4e5017992d5fa540b`  
**Validation:** CI run [47443607551](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47443607551), Ubuntu/macOS/Windows all green; 302 core tests passed on Ubuntu.

## Current repository state

The register address constants already exist in `PeaceEmu-GB/core/src/iodev.rs`:

| Register | Address | Width |
|---|---:|---:|
| JOYCNT | `0x04000140` | 16-bit |
| JOY_RECV_L / H | `0x04000150 / 0x04000152` | 16-bit each |
| JOY_TRANS_L / H | `0x04000154 / 0x04000156` | 16-bit each |
| JOYSTAT | `0x04000158` | 16-bit |

They are currently not dispatched through `IoDevices::read_16` / `write_16`, and the serial controller has no JOYBUS register state or host command interface. The constants and diagnostic names alone do not constitute an implementation.

JOYBUS mode is selected when RCNT bits 15:14 are both set (`0xC000`). In this mode the GBA is the slave; the external host supplies commands and the serial line timing. SIOCNT is not used.

## Hardware behavior established by the Nintendo AGB Programming Manual v1.1

Primary reference: [AGB Programming Manual v1.1, §13.5 JOY Bus Communication, pp. 150–153](https://mutantstargoat.com/~nuclear/tmp/gba_prog_manual.pdf#page=151).

- `JOYCNT` bits 0, 1 and 2 are Device Reset Received, Receive Complete and Send Complete flags. Each is acknowledged by writing a one to the corresponding set bit.
- The same manual identifies **JOYCNT bit 5** as the interrupt-request enable flag. It describes an interrupt on receipt of the Device Reset command and also explicitly says the Data Write and Data Read commands request a JOYBUS IRQ when this enable is set.
- `JOY_RECV` and `JOY_TRANS` are 32-bit R/W registers, exposed as low/high halfwords.
- `JOYSTAT` exposes the lower eight communication-status bits; bits 4–5 are general-purpose writable flags.
- The four host commands are:
  - `0xFF` Device Reset: set JOYCNT bit 0; reply with device type `0x0400` and the low byte of JOYSTAT.
  - `0x00` Type/Status Request: reply with device type `0x0400` and the low byte of JOYSTAT.
  - `0x15` AGB Data Write: receive four bytes into JOY_RECV, then set JOYCNT bit 1 and return the low byte of JOYSTAT.
  - `0x14` AGB Data Read: transmit the four bytes in JOY_TRANS plus the low byte of JOYSTAT, then set JOYCNT bit 2.
- The manual specifies byte transfers MSB-first. The host drives the command; the GBA cannot initiate JOYBUS commands itself.

## IRQ-enable bit: primary-source cross-check

The IRQ-enable bit is **JOYCNT bit 5**. This is stated in the original Nintendo AGB Programming Manual (AGB-06-0001-002B4, 2001, pp. 150–153) and independently confirmed by the later *Game Boy Advance Programming Manual*, revision AGB-06-0001-002-B13 (released May 25, 2005, §13.5.1 and §13.5.6–13.5.8). The 2005 revision explicitly documents IRQ requests for Device Reset, AGB Data Write, and AGB Data Read when bit 5 is enabled.

Some secondary GBATEK mirrors instead label bit 6 as the reset IRQ enable and describe completion IRQ behavior as unclear. For implementation, follow the two Nintendo manual revisions: bit 5 gates JOYBUS IRQs for the documented reset/read/write commands. Do not set or combine bit 6 based on the secondary summary. Keep this decision documented because older emulator/reference material disagrees.

The older GBATEK material also has uncertainty around the exact JOYSTAT flag descriptions. The Nintendo manual v1.1 defines:
- JOYSTAT bit 3: set when an AGB data-write signal is received; cleared by a word read of JOY_RECV.
- JOYSTAT bit 1: set by a word write to JOY_TRANS; cleared when an AGB data-read signal is received.

These side effects should be tested at 32-bit access boundaries, not approximated by arbitrary halfword accesses.

## Implementation shape

1. Add a dedicated, serializable `JoyBusController` state rather than mixing JOYBUS fields into UART or multiplayer state.
2. Keep host-provided command bytes, connection state and physical line timing outside save states. Persist the emulated JOYBUS registers and completion flags.
3. Add a host-facing command boundary on `GameBoyAdvance` that accepts a complete host command/payload and returns the bytes the GBA should send. Do not invent a cable scheduler or claim cycle accuracy until the host-side electrical/timing model exists.
4. Route the JOYBUS registers only while `RCNT & 0xC000 == 0xC000`; retain existing serial/GPIO routing for other modes.
5. Model 32-bit JOY_RECV/JOY_TRANS accesses explicitly so word-level status side effects happen exactly once. Halfword accesses must not accidentally trigger word-only side effects.
6. Raise the existing Serial Communication interrupt only on documented JOYBUS command completion and only when the verified JOYCNT enable bit is set.
7. Add a new outer save-state version representing the exact current layout before JOYBUS state is added. Preserve V9, V8 and earlier migration paths; initialize JOYBUS fields to hardware defaults when decoding older states.
8. Test all four commands, register masks, W1C flags, status transitions, halfword-vs-word side effects, IRQ gating, mode switching, save/restore, and migration from the immediately previous save-state layout.

## Implementation checkpoint — 2026-12-04

The first JOYBUS controller layer is now present on `main`:

- Dedicated `JoyBusController` state stores JOYCNT, JOY_RECV, JOY_TRANS and JOYSTAT; it is nested in the serial snapshot so it is serialized without changing the legacy `IoDevices` wire layout.
- JOYCNT, both halfwords of JOY_RECV/JOY_TRANS, and JOYSTAT are routed only while RCNT selects JOYBUS mode.
- JOYCNT completion flags are write-one-to-clear; bit 5 controls the documented JOYBUS IRQs. JOYSTAT user bits 4–5 are writable while communication status bits remain device-controlled.
- Host-facing `GameBoyAdvance::joybus_execute_host_command` accepts commands 0xFF, 0x00, 0x15 and 0x14 and returns the command response bytes. The host remains responsible for electrical timing and MSB-first framing; this API does not claim cycle-accurate serial signaling.
- Word reads of JOY_RECV clear JOYSTAT bit 3; word writes of JOY_TRANS set JOYSTAT bit 1. Halfword accesses do not trigger those word-only side effects.
- The current save-state format now includes JOYBUS state. SaveStateV10/SerialControllerV10 preserve the exact immediately previous wire layout and migrate old saves with default JOYBUS registers. Earlier V9/V8 and older migrations remain in the decoder.
- Regression tests cover mode gating, W1C completion flags, data registers, all four host commands, IRQ gating, word-only status effects, current save-state round trips and V10 migration. CI run [47443607551](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47443607551) passed workspace check, all workspace tests and debugger-feature check on Ubuntu, macOS and Windows (302 core tests passed on Ubuntu).

This is a **first functional host-assisted JOYBUS foundation**, not a complete GameCube link implementation. Remaining work includes validating exact response framing/byte order against hardware-backed traces, protocol edge cases and reset semantics, full register masks, and host-side integration/testing with a real peer. The controller does not model cable line transitions, bit-level timing, or command timeouts.

## Phase status

JOYBUS has moved from audited-only to **partially implemented**. It is not complete and does not close Phase 1. UART remains a partial host-assisted implementation. Phase 1 remains open, and Phase 2 must not start until the core correctness/compatibility gates are met.
