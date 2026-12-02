# GhostEngine frontend integration

PeaceEmu-GB owns the Game Boy Advance emulation backend. GhostEngine owns the complete user interface, window, presentation, input widgets, and host-side audio output.

## Dependency boundary

- The `gameboy` library must remain usable without a windowing or rendering framework.
- GhostEngine may depend on `gameboy`; `gameboy` must never depend on GhostEngine.
- The backend exchanges ordinary Rust data: cartridge metadata, button states, frame pixels, audio samples/status, save data, and diagnostic snapshots.
- The backend must not create windows, poll host input, display dialogs, or access user-selected files implicitly.
- File selection, BIOS/ROM paths, preferences, and save-file paths belong to the host application.

## Current crate layout

`GameBoy/src/lib.rs` exposes the library API. `GbaCartridge` parses a ROM image and `GbaMachine` owns the emulated machine. The existing `peaceemu-gba` minifb executable is retained only as an optional development runner.

Build the backend without the legacy windowing dependency:

```sh
cargo check --manifest-path GameBoy/Cargo.toml --lib
cargo test --manifest-path GameBoy/Cargo.toml --lib
```

Build the optional development runner only when needed:

```sh
cargo run --manifest-path GameBoy/Cargo.toml --features desktop-runner --bin peaceemu-gba -- path/to/game.gba
```

## Host responsibilities

1. Ask the user to select a legally obtained ROM, read its bytes, and pass them to `GbaCartridge::parse`.
2. Create and own a `GbaMachine`; run bounded work per host frame rather than blocking the UI thread.
3. Translate GhostEngine input events into `GbaButton` state changes.
4. Present returned `VideoFrame` pixels through GhostEngine. Pixel format and dimensions come from the frame/API contract, not hard-coded frontend assumptions.
5. Consume queued Direct Sound samples through the backend's audio interface and send them to the host audio device.
6. Persist battery-backed save data and save states using host-owned paths.
7. Display backend errors and compatibility warnings without embedding UI code in this crate.

## Non-goals

This crate must not grow a second production UI. The minifb runner is a temporary developer tool and is disabled by default. GhostEngine is the only intended production frontend.
