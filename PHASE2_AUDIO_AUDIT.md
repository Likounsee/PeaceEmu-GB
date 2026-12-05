# Phase 2 — Audio and timing maturation

## Scope

Improve the accuracy, determinism and robustness of the GBA audio/timing path while keeping the emulator core independent from GhostEngine and host audio backends. Hardware behavior must be separated from host audio conversion and buffering.

This phase does not claim cycle-accurate audio until register behavior, timer edges, DMA requests, channel sequencers and sample output have independent regression coverage.

## Current implementation on `main`

### Direct Sound FIFO and DMA

- Two independent 32-byte Direct Sound FIFOs (A/B), with bounded ring-buffer access, wraparound, empty/full behavior, reset and corrupted-state tests.
- FIFO writes are gated by master sound power; disabling master sound resets Direct Sound configuration and FIFO state.
- FIFO A/B reset bits act independently and are write-only.
- Timer selection is modeled independently for each FIFO.
- Timer overflow consumes one sample from the selected FIFO and requests special-timing DMA when the remaining count reaches 16 bytes.
- Timer cascade processing propagates overflow to subsequent enabled cascade timers and clocks the selected Direct Sound FIFO.
- Integration tests cover the selected timer, the 16-byte DMA threshold, cascade-triggered FIFO DMA and the master-sound power gate.

### PSG and sample generation

- Square channels 1/2, wave channel 3 and noise channel 4 have state and sample-generation paths.
- Channel state includes phase, length/envelope progression, channel-1 frequency sweep, wave RAM/banking and noise LFSR state.
- The sample event mixes routed PSG and Direct Sound channels, applies bias and sends samples through the host-facing audio interface.
- The current implementation is still an approximation in several sequencer/timing details; passing unit tests is not proof of hardware equivalence.

### Resampling and host boundary

- Cosine interpolation converts the internal sample stream to the host output rate.
- Constructor sample rates are bounded and invalid values fall back to safe defaults.
- The resampler now also revalidates restored input/output frequencies on every feed and rejects a finite but out-of-range restored phase. This prevents a malformed save state from suppressing audio for an effectively unbounded period.
- Regression coverage includes finite extreme frequency/phase state and invalid zero-frequency recovery: `a15c532`, `8ff4bdc`, `16c18a3`. CI run [47547323361](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47547323361) is running across Ubuntu, macOS and Windows.

## Remaining work

1. **Audio timing model**
   - Compare PSG length, envelope, sweep and waveform clocks against the AGB manual and established hardware test ROMs.
   - Avoid deriving hardware channel clocks solely from host sample cadence where the hardware sequencer is clocked independently.
   - Cover master sound enable/disable transitions and register write side effects.

2. **Direct Sound**
   - Validate FIFO request/reload behavior for all DMA channels that hardware permits, including repeat/special timing and boundary cases.
   - Verify 8/16/32-bit FIFO writes, overflow/drop behavior, reset while DMA is pending, and timer reassignment while active.
   - Validate simultaneous FIFO A/B requests and DMA arbitration/order.

3. **Timers**
   - Expand timer tests for prescaler phase, delayed event dispatch, multiple overflows, reload writes at deadlines, cascade chains and IRQ ordering.
   - Keep timer reads/writes synchronized with already elapsed overflows so peripheral side effects are not lost.

4. **Mixing and resampling**
   - Validate routing, left/right volume, Direct Sound full/half volume, bias and output clipping.
   - Add deterministic tests for upsampling and downsampling ratios, long-run output counts, phase continuity and corrupted save-state recovery.
   - Keep host sample-rate changes bounded and avoid unbounded output-buffer growth.

5. **Save-state compatibility**
   - Add round-trip and migration tests whenever audio/timer runtime state changes.
   - Preserve legacy bincode layouts through explicit outer save-state versions rather than silently changing nested serialized structures.

## Validation gate

For each coherent change batch:
- Run `cargo fmt --all -- --check`.
- Run `cargo check --workspace`.
- Run `cargo test --workspace`.
- Run `cargo check -p rustboyadvance-core --features debugger` and the debugger-feature core tests.
- Require green Ubuntu, Windows and macOS CI before marking the batch validated.
- Keep hardware/test-ROM validation separate from compilation and unit-test results.

## Status

Phase 2 is **in progress**. Direct Sound FIFO/timer/DMA foundations and the existing PSG output path are implemented, but detailed hardware timing, broader DMA arbitration cases, and comprehensive PSG/resampler conformance remain open. The resampler recovery change is committed; its latest cross-platform CI run is still in progress.


## Follow-up hardening — December 2026

- PSG noise phase advancement no longer adds the sample's elapsed cycles to the phase before computing elapsed LFSR edges. This had counted the new sample interval twice at a period boundary. The phase is now normalized from the prior phase plus the new interval, and the LFSR advances only for the edges actually crossed.
- Noise catch-up work is bounded for malformed restored phase state by reducing elapsed LFSR clocks modulo the maximal non-zero polynomial period (15-bit or 7-bit mode).
- Envelope catch-up uses bounded arithmetic rather than iterating once per elapsed envelope step; sweep arithmetic rejects corrupt shadow frequencies without overflow.
- Regression tests cover single-edge noise advancement, extreme/corrupt noise phase state, envelope catch-up bounds and sweep counter wraparound.
- Phase 2's latest automated validation is GitHub Actions run [47549005811](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47549005811), green on Ubuntu, macOS and Windows at commit `f52de4f`. Note that this run includes the noise fix and the preceding audio/SIO changes, but does not include subsequent documentation-only edits.

Phase 2 remains **in progress**. In particular, PSG length clocks still need a hardware-sequencer-focused audit, and FIFO/DMA simultaneous-request arbitration, timer edge ordering, mixer/bias/clipping and resampler conformance still require deeper coverage. Unit-test success must not be presented as cycle-accurate hardware validation.
