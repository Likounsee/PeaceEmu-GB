# PeaceEmu GBA module

This binary is a host-managed emulator module, not a second launcher. PeaceEmu starts it with the selected ROM path and owns the Library, module installation, controller preferences and session lifecycle.

## Build

From the repository root:

```sh
cargo build --release --package peaceemu-gba-desktop
```

The Windows release is built for `x86_64-pc-windows-msvc`. SDL2 is bundled and statically linked so the module release can be distributed as one executable.

## Host contract

Invocation:

```text
peaceemu-gba-desktop <rom.gba> --keys <vk-a,vk-b,vk-select,vk-start,vk-right,vk-left,vk-up,vk-down,vk-r,vk-l>
```

The ten comma-separated values are Windows virtual-key codes, in GBA hardware order. The runner also accepts the host's `--host-executable` argument for compatibility; it does not start another PeaceEmu process.

Commands are newline-delimited on stdin:

- `PAUSE`, `RESUME`, `QUIT`
- `FULLSCREEN`
- `SAVE_STATE`, `LOAD_STATE`, `RESET`
- `KEYS <ten comma-separated virtual-key codes>`
- `TOGGLE_TURBO`, `TURBO_SPEED <factor>`, `TURBO_MUTE_AUDIO 0|1`

Events are newline-delimited on stdout. State changes use `EVENT|STATE|PAUSED`, `EVENT|STATE|RUNNING` and `EVENT|STATE|CLOSED`. Save/load acknowledgements use `EVENT|SAVE_STATE|OK` and `EVENT|LOAD_STATE|OK`. Diagnostics go to stderr so they cannot corrupt the host protocol.

## Firmware and persistence

No commercial Nintendo BIOS is included. The module uses the core's BIOS-less startup path. GBA save states are stored under the current user's PeaceEmu data directory in `saves/gba`; cartridge battery saves remain handled by the core.
