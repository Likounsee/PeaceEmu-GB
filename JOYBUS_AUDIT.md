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

They are dispatched through `IoDevices::read_16` / `write_16` while RCNT selects JOYBUS mode. The dedicated `JoyBusController` stores the register state, and `GameBoyAdvance::joybus_execute_host_command` provides the host command boundary. The constants and diagnostic names alone did not constitute an implementation; the current code adds the first functional host-assisted layer.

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
- The manual specifies MSB-first bit order within each byte. Its command tables define the four data-byte order explicitly as JOY_RECV/JOY_TRANS_L low byte, JOY_RECV/JOY_TRANS_L high byte, JOY_RECV/JOY_TRANS_H low byte, then JOY_RECV/JOY_TRANS_H high byte. Thus a register value of `0x12345678` is transferred as bytes `78 56 34 12`; this is not a big-endian serialization of the 32-bit register.
- The host drives the command; the GBA cannot initiate JOYBUS commands itself.

## IRQ-enable bit: primary-source cross-check

The IRQ-enable bit is **JOYCNT bit 5**. This is stated in the original Nintendo AGB Programming Manual (AGB-06-0001-002B4, 2001, pp. 150–153) and independently confirmed by the later *Game Boy Advance Programming Manual*, revision AGB-06-0001-002-B13 (released May 25, 2005, §13.5.1 and §13.5.6–13.5.8). The 2005 revision explicitly documents IRQ requests for Device Reset, AGB Data Write, and AGB Data Read when bit 5 is enabled.

Some secondary GBATEK mirrors instead label bit 6 as the reset IRQ enable and describe completion IRQ behavior as unclear. For implementation, follow the two Nintendo manual revisions: bit 5 gates JOYBUS IRQs for the documented reset/read/write commands. Do not set or combine bit 6 based on the secondary summary. Keep this decision documented because older emulator/reference material disagrees.

The older GBATEK material also has uncertainty around the exact JOYSTAT flag descriptions. The Nintendo manual v1.1 defines:
- JOYSTAT bit 3: set when an AGB data-write signal is received; cleared by a word read of JOY_RECV.
- JOYSTAT bit 1: set by a word write to JOY_TRANS; cleared when an AGB data-read signal is received.

These side effects should be tested at 32-bit access boundaries, not approximated by arbitrary halfword accesses.

## Current implementation contract and remaining validation

1. Keep the dedicated, serializable `JoyBusController` separate from UART and multiplayer state.
2. Keep host connection state and physical line timing outside save states; persist the emulated registers and completion flags.
3. Keep the host-facing `GameBoyAdvance::joybus_execute_host_command` boundary synchronous and host-driven. Do not invent a cable scheduler or claim cycle accuracy until an electrical/timing model exists.
4. Route JOYBUS registers only while `RCNT & 0xC000 == 0xC000`; preserve serial/GPIO routing in other modes.
5. Preserve word-only JOY_RECV/JOY_TRANS side effects; halfword accesses must not trigger them.
6. Gate documented command-completion interrupts with JOYCNT bit 5.
7. Preserve the SaveStateV10 migration path and all older V9/V8/legacy decoders.
8. Continue validating response framing and byte order against hardware-backed traces, reset behavior, command edge cases, and host-side integration with a real peer.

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

## Follow-up validation — data-register byte order — 2026-12-05

The command-level regression test now exercises a non-zero JOY_TRANS word through the word-write path and checks the exact four-byte AGB Data Read response. For register value `0x12345678`, the response payload is `78 56 34 12`, matching the order in Nintendo's §13.5.8 transfer table. The test also checks that the status byte is sampled with the send-status bit set before the command clears it. The AGB Data Write test already verifies the inverse mapping from `78 56 34 12` to register value `0x12345678`.

Code commits: `043c022` (initial assertion) and `31e6e4b` (word-write fixture correction). The first CI attempt was cancelled, then CI run [47444530583](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47444530583) passed the workspace checks, full tests and debugger-feature check on Ubuntu, macOS and Windows. This validates the byte-order regression. A separate Type/Status Request regression was added in commit `51e19be`; CI run [47445733661](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47445733661) subsequently passed all workspace checks, full tests and debugger-feature checks on Ubuntu, macOS and Windows.

## Phase status

JOYBUS has moved from audited-only to **partially implemented**. It is not complete and does not close Phase 1. UART remains a partial host-assisted implementation. Phase 1 remains open, and Phase 2 must not start until the core correctness/compatibility gates are met.


## Follow-up validation — host command mode gate — 2026-12-05

The host-facing command entry point is guarded by `RCNT & 0xC000 == 0xC000`. A regression test now verifies that a Device Reset command is rejected while the serial port is in its default mode and that JOYCNT remains unchanged. This protects the external adapter boundary from mutating JOYBUS state when the hardware port is configured for another serial mode.

Code commit: [1fa5dc4](https://github.com/Likounsee/PeaceEmu-GB/commit/1fa5dc4ef59f16fb58133ce202c162c4518cd03b). CI run [47446070259](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47446070259) passed workspace check, all workspace tests and debugger-feature check on Ubuntu, Windows and macOS.


## Phase 1 correction — JOYBUS interrupt enable and command IRQs — 2026-12-06

Corrected the JOYCNT interrupt-enable mask to bit 5, as specified by both Nintendo AGB Programming Manual revisions cited in the hardware audit. The previous implementation incorrectly used bit 6, despite the audit documenting bit 5. Device Reset (0xFF), AGB Data Write (0x15), and AGB Data Read (0x14) now all return the IRQ request condition when bit 5 is enabled; Type/Status Request (0x00) remains non-interrupting.

Regression test: `joybus_host_commands_gate_all_documented_irqs_with_control_bit_five` proves bit 6 alone does not request an IRQ and bit 5 gates all three documented commands. This corrects an implementation/documentation mismatch; JOYBUS physical line timing and host-peer integration remain open.


## Phase 1 implementation correction — core IRQ integration regression — 2026-12-06

The GBA-level JOYBUS integration test now verifies the actual interrupt controller, not only the controller's returned IRQ boolean. It confirms JOYCNT bit 6 alone does not raise SerialCommunication, while bit 5 raises it for AGB Data Write (0x15), AGB Data Read (0x14), and Device Reset (0xFF). The test acknowledges IF between commands so each command's interrupt edge is independently observable. Save-state fixtures now enable bit 5, matching the documented hardware register.

Regression test: `joybus_word_access_side_effects_and_host_irq_are_preserved` in `gba.rs`. This closes the IRQ-enable/command-IRQ mismatch at both controller and GBA integration boundaries; electrical signaling remains outside the current host-assisted implementation.
