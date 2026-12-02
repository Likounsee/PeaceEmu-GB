# GBA BIOS configuration

## User-facing requirement

The GhostEngine frontend must eventually provide a BIOS setting that lets the user choose between:

- **Built-in HLE** — PeaceEmu's current high-level emulation of selected BIOS software interrupts. This is the current default.
- **External BIOS image** — a BIOS file selected by the user. The selected file must be validated before the emulator starts, and the active choice must be visible in settings and diagnostics.

The setting must support changing the selected file later, clearing it, and falling back to HLE. A missing, malformed, or unreadable external BIOS must produce a clear error; it must never silently load a different file.

## Current implementation status

The current core implements selected BIOS HLE services. It starts execution at the cartridge entry point and does **not** yet execute a real BIOS ROM from address zero. Therefore, a file picker or a saved BIOS path alone would not constitute working external-BIOS support. Do not expose external BIOS as operational until BIOS memory mapping, reset/boot flow, BIOS access restrictions, and real-ROM execution are implemented and covered by tests.

Keep file-system access in the host frontend. The backend should receive validated BIOS bytes or an explicit BIOS configuration object; it must not read arbitrary paths itself.

## Validation requirements for external BIOS

- Require exactly 16 KiB (16,384 bytes) for a standard GBA BIOS image.
- Calculate and display a stable digest (SHA-256) so users can distinguish files.
- Do not use a digest as a substitute for legal provenance or as a universal compatibility whitelist.
- Keep the selected BIOS path in host preferences, not in emulated save states.
- Do not bundle Nintendo's original BIOS or provide download links to unauthorized copies.
- If the user has no BIOS, HLE remains available.

## Optional redistributable replacement BIOS candidate

[ Cult-of-GBA/BIOS ](https://github.com/Cult-of-GBA/BIOS) publishes a 16 KiB replacement BIOS and an explicit MIT license (copyright 2020–2021 DenSinH and fleroviux). If PeaceEmu later bundles this replacement, it must include the complete MIT notice and identify it clearly as a community replacement, never as Nintendo's BIOS.

Its README says high accuracy is not a goal and that BIOS calls remain incomplete. It must therefore be an optional compatibility choice, not a promise that all games will work. Before adding the binary, review the exact upstream revision and ensure the distributed binary corresponds to the licensed source.

## Acceptance criteria

- [ ] BIOS mode is persisted independently from ROM/save-state data.
- [ ] User can choose HLE or browse for an external BIOS file.
- [ ] File size and digest are validated and shown before use.
- [ ] External BIOS selection is rejected until real BIOS execution is implemented.
- [ ] BIOS selection changes take effect only after a controlled machine reset/recreation.
- [ ] Tests cover missing files, wrong sizes, replacement, clearing, and stable digest calculation.
- [ ] The UI clearly identifies HLE, community replacement, and user-provided original BIOS modes.
