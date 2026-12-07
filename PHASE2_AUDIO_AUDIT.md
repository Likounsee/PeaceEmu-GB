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

- A 37-tap, 256-phase windowed-sinc FIR resampler converts the internal sample stream to the host output rate. Its rate-dependent cutoff includes a guard band for downsampling and preserves the input passband during upsampling.
- Polyphase coefficient tables are rebuilt when rates change; fractional phases interpolate adjacent precomputed kernels, avoiding per-output trigonometric work.
- FIR history and the coefficient table remain runtime-only serde-skipped fields so the existing nested bincode layout is preserved. On restore, history is seeded from the last serialized input sample and the filter is rebuilt lazily.
- Constructor sample rates are bounded; invalid and corrupted restored frequencies/phases are normalized to safe values.
- Regression coverage includes passband preservation, alias rejection, DC-gain normalization, deterministic output counts/phase, finite-state recovery, stereo channel isolation, and rate changes that preserve valid FIR history. The additional DC/stereo/rate-change matrix is covered by PR #13 and its cross-platform CI.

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

Phase 2 is **in progress**. Direct Sound FIFO/timer/DMA foundations and the PSG output path are implemented. The polyphase FIR resampler is now on main; its broader DC-gain, stereo-isolation and live-rate-change regression matrix is proposed in PR #13. Detailed hardware sequencer timing, broader DMA arbitration cases, frequency-response coverage and real-device audio validation remain open.


## Follow-up hardening — December 2026

- PSG noise phase advancement no longer adds the sample's elapsed cycles to the phase before computing elapsed LFSR edges. This had counted the new sample interval twice at a period boundary. The phase is now normalized from the prior phase plus the new interval, and the LFSR advances only for the edges actually crossed.
- Noise catch-up work is bounded for malformed restored phase state by reducing elapsed LFSR clocks modulo the maximal non-zero polynomial period (15-bit or 7-bit mode).
- Envelope catch-up uses bounded arithmetic rather than iterating once per elapsed envelope step; sweep arithmetic rejects corrupt shadow frequencies without overflow.
- Regression tests cover single-edge noise advancement, extreme/corrupt noise phase state, envelope catch-up bounds and sweep counter wraparound.
- Phase 2's latest automated validation is GitHub Actions run [47549005811](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47549005811), green on Ubuntu, macOS and Windows at commit `f52de4f`. Note that this run includes the noise fix and the preceding audio/SIO changes, but does not include subsequent documentation-only edits.

Phase 2 remains **in progress**. In particular, PSG length clocks still need a hardware-sequencer-focused audit, and FIFO/DMA simultaneous-request arbitration, timer edge ordering, mixer/bias/clipping and resampler conformance still require deeper coverage. Unit-test success must not be presented as cycle-accurate hardware validation.


## Phase 2 follow-up — delayed Direct Sound timer overflows — 2026-12-05

Direct Sound FIFO consumption now accounts for the number of timer overflows delivered in one scheduler callback instead of silently consuming exactly one byte. When sound master is disabled or the overflow count is zero, the FIFO is left untouched and no DMA request is issued. For delayed callbacks, the implementation consumes at most the number of queued samples; if the callback represents more overflows than the FIFO contains, the output is forced to silence for the underflowed interval. The FIFO low-water DMA request is evaluated after consumption.

Regression tests: `zero_timer_overflows_do_not_consume_fifo_or_request_dma`, `delayed_timer_overflows_consume_all_available_fifo_samples`, `delayed_timer_overflow_fifo_underflow_outputs_silence`, and `disabled_sound_master_does_not_consume_direct_sound_fifo_or_request_dma`. The existing timer-selection and simultaneous A/B request tests remain complementary coverage; they do not establish cycle-accurate DMA bus arbitration by themselves.

## Phase 2 follow-up — restored PSG noise-state normalization — 2026-12-05

The noise LFSR is now normalized before processing an active sample, not only when the next LFSR edge occurs. Invalid restored states are masked to the selected 7-bit or 15-bit width, and the all-zero state is reseeded to the corresponding non-zero hardware sequence seed. This prevents a corrupt save state from leaving the channel permanently locked at zero while waiting for an oscillator edge.

Regression tests: `noise_phase_counts_only_newly_elapsed_cycles`, `noise_phase_catch_up_is_bounded_for_corrupt_restored_state`, `recover_invalid_noise_lfsr_states` coverage for long/short mode, and `zero_noise_lfsr_is_recovered_without_waiting_for_a_clock_edge`. The same batch also bounds envelope catch-up and protects sweep/phase arithmetic against malformed restored values.

GitHub Actions run [47553154685](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47553154685) passed workspace check, workspace tests, debugger-feature check and debugger-feature tests on Ubuntu, macOS and Windows, covering commits [6653b02](https://github.com/Likounsee/PeaceEmu-GB/commit/6653b0294bd9d1eaa2c41b1e573447de69a45e89), [ed42d4a](https://github.com/Likounsee/PeaceEmu-GB/commit/ed42d4a25faaeb33e674a326aea25c8fe574649c) and [dae31e0](https://github.com/Likounsee/PeaceEmu-GB/commit/dae31e083ece3172c4c083df93d451eb20b22617).

Phase 2 remains **in progress**. PSG length counters now advance from a shared 256 Hz sequencer edge calculation, including global cycle-counter wraparound. This is a focused length-clock improvement, not yet a complete eight-step PSG frame sequencer: length-enable/trigger corner cases and the hardware ordering of length, sweep and envelope clocks remain to be implemented and checked. Timer event ordering, DMA arbitration, mixer/bias/clipping and resampler conformance still require deeper hardware-oriented work. Automated CI success is not a hardware-accuracy claim.


## Phase 2 follow-up — PSG length clock and timer overflow batching — 2026-12-05

PSG length counters for square 1, square 2, wave and noise now advance from elapsed edges of a shared 256 Hz clock (`65,536` GBA cycles per edge). The edge calculation handles global cycle-counter wraparound, and malformed non-finite restored length values are normalized safely. Regression tests cover the first and subsequent shared sequencer edges, invalid restored values and counter wraparound. This does not yet model the complete eight-step PSG frame sequencer or all trigger/length-enable interactions. Commits: [711796c](https://github.com/Likounsee/PeaceEmu-GB/commit/711796c4042e4671bcdc21228636d38c2b051739), [7c22255](https://github.com/Likounsee/PeaceEmu-GB/commit/7c22255e7ad1d04a742bbd0bd8b401d2760b33a1).

Timer overflow handling now batches multiple elapsed increments arithmetically, propagates overflow counts through cascade timers, and dispatches the corresponding IRQ and Direct Sound effects. MMIO timer reads/writes synchronize already elapsed time before accessing registers, so an overflow at the access deadline is not silently discarded. Tests cover delayed multi-overflow cascade chains, timer IRQ on disable/reload writes at the exact deadline, cascade reads, and Direct Sound timer/FIFO interactions. Commits: [381a45c](https://github.com/Likounsee/PeaceEmu-GB/commit/381a45c22cb9e810e39c9d3c82ab5373783bbd5f), [820cb9c](https://github.com/Likounsee/PeaceEmu-GB/commit/820cb9c33248203afa016ee9fe0e0d5bd8d63799).

GitHub Actions run [47560375569](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47560375569) passed workspace check/tests and debugger-feature check/tests on Ubuntu, macOS and Windows for the timer batching changes. This is automated software validation, not hardware-test-ROM or cycle-accuracy certification.


## Phase 2 follow-up — PSG trigger reload and mixer output saturation — 2026-12-05

A PSG trigger now reloads a zero length counter even when length counting is disabled at the trigger edge. The later transition that enables length counting can then apply the appropriate extra clock. This is covered across square 1, square 2, wave and noise by `psg_trigger_reloads_zero_length_while_length_counting_is_disabled`.

The final mixer-to-host conversion now uses a wider intermediate and explicit signed-16-bit saturation. This prevents debug-build overflow and release-build wraparound when the sound-bias setting permits a DAC value outside the previous assumed ±512 range. Non-finite resampler output is silenced instead of being cast into an arbitrary host sample. Regression test: `mixer_output_scaling_saturates_without_signed_overflow`.

These fixes do not complete the PSG frame sequencer. Channel clocks are still derived from elapsed-cycle phase calculations rather than a fully explicit eight-step sequencer state machine. Routing/bias conformance, broader clipping tests, DMA arbitration and hardware-ROM validation remain open.

Implementation commits: [7a4a0bc](https://github.com/Likounsee/PeaceEmu-GB/commit/7a4a0bc2aa73d031ceba1c53be987a2fad81ae29), [728a199](https://github.com/Likounsee/PeaceEmu-GB/commit/728a199e31f551f5ecb9f23c2307de063c625cec). GitHub Actions run [47565017346](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47565017346) passed workspace check/tests and debugger-feature check/tests on Ubuntu, macOS and Windows. This validates automated software behavior only, not cycle-accurate hardware conformance.


## Phase 2 follow-up — runtime audio output-rate changes — 2026-12-05

The audio callback now observes `AudioInterface::get_sample_rate()` at each output-sample boundary. When the host device changes its output rate, the cosine resampler updates its output frequency and resets the interpolation phase while retaining the previous input sample as the next interpolation start point. Invalid/non-finite rates preserve the last valid output rate.

Regression test: `output_rate_changes_are_sanitized_and_reset_only_the_old_phase`. Implementation: [0b84660](https://github.com/Likounsee/PeaceEmu-GB/commit/0b846603afc0a06bfeaa4f781b0dff64010be3af), with corrected invalid-rate expectation in [041c5b5](https://github.com/Likounsee/PeaceEmu-GB/commit/041c5b5e47b1358a1eea24bba771ca161f12b636). GitHub Actions run [47565849556](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47565849556) passed workspace check/tests and debugger-feature check/tests on Ubuntu, macOS and Windows, including scheduler hardening commit [619aa62](https://github.com/Likounsee/PeaceEmu-GB/commit/619aa620394eee9fe433defd520fcdb62f2da0e5).

Runtime rate changes are now handled; full resampler conformance, filter quality, routing/bias accuracy and hardware-ROM validation remain open. This CI result is not a claim of cycle-accurate audio.


## Phase 2 follow-up — SOUNDBIAS phase preservation and channel expiry ordering — 2026-12-05

Changing SOUNDBIAS resolution now commits the portion of the current sample interval that elapsed at the previous sample period before rescheduling the next APU sample. Repeated rate changes within one interval advance only the cycles elapsed since the previous change; no new serialized runtime field is introduced. Regression coverage: `sound_bias_changes_preserve_elapsed_time_across_repeated_rate_changes` and `sound_bias_write_reschedules_the_next_audio_sample`.

PSG envelope and sweep edge counts are now limited to edges that occur before a length-enabled channel expires. This prevents a large batched sample interval from discarding an envelope edge that happened before the expiration edge. Envelope processing also cannot overwrite the inactive-volume sentinel after a length clock has stopped the channel. Regression coverage: `envelope_edges_before_length_expiration_are_preserved_in_large_batches` and `envelope_cannot_reactivate_a_channel_after_length_expiration`.

Implementation commits: [e38603f](https://github.com/Likounsee/PeaceEmu-GB/commit/e38603fe0a2292d47d1b8dbff0c1bc50fb4ac880), [e46b90d](https://github.com/Likounsee/PeaceEmu-GB/commit/e46b90d57536b9c48fda010c7dfd4da32d308aa1), and [5de70ae](https://github.com/Likounsee/PeaceEmu-GB/commit/5de70ae96ee303be3d457d12fc213584fd62d53d). The first regression-test attempt exposed an inactive-channel volume overwrite; the follow-up fix is included in [run 47569754795](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47569754795), which passed workspace and debugger-feature checks/tests on Ubuntu, macOS and Windows.

These are timing corrections around the existing elapsed-cycle model, not a complete explicit eight-step PSG sequencer. Trigger/length ordering at all simultaneous frame-sequencer edges, full FIFO/DMA arbitration, timer conformance, routing/bias accuracy and hardware-ROM validation remain open.


## Phase 2 follow-up — noise envelope edge before length expiry — 2026-12-05

Noise-channel envelope clocks are now applied before the length counter disables the channel. The envelope edge count is clipped to the channel's active interval, so an edge that occurs earlier in a large batched interval is not discarded when a later length edge expires the channel. Regression test: `noise_envelope_edge_before_length_expiration_is_not_lost`, which compares a single 400,000-cycle advance against two advances split at the envelope edge.

Implementation: [0193f82](https://github.com/Likounsee/PeaceEmu-GB/commit/0193f82b200d63a16b1d852d00d236547c900450); test: [959c449](https://github.com/Likounsee/PeaceEmu-GB/commit/959c4490f935092a952c73c3b9db11f3a04b2faf). GitHub Actions run [47572684952](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47572684952) passed workspace and debugger-feature checks/tests on Ubuntu, macOS and Windows.

This fixes a batched-update ordering defect in the existing elapsed-cycle model; it does not complete the explicit eight-step sequencer or establish hardware-ROM conformance.


## Phase 2 follow-up — square-channel envelope and sweep edge ordering — 2026-12-05

Square 1 and Square 2 envelope edges are now applied before a later length-counter edge can deactivate their channels, matching the already corrected Noise-channel ordering. Regression test `square2_envelope_edge_before_length_expiration_is_not_lost` compares a 300,000-cycle batch with updates split at the envelope edge, while keeping the channel active long enough to observe the envelope result.

Sweep ordering is also covered explicitly: `sweep_edge_before_length_expiration_is_not_lost` verifies that Square 1's sweep edge at 65,536 cycles is committed before the length counter expires at 131,072 cycles, both in a batched update and in split updates. Sweep processing already precedes the length-disable transition; this test protects that ordering against regressions.

Implementation: [2b163a5](https://github.com/Likounsee/PeaceEmu-GB/commit/2b163a5393dadc29f911e39aecfb290dd5db28e0). Sweep regression test: [cc22971](https://github.com/Likounsee/PeaceEmu-GB/commit/cc2297103d27fb9d6d7792f3fc5c459c54ab68df). Automated validation is pending in [run 47573314776](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47573314776).

These are regression fixes and tests around the current elapsed-cycle implementation. The full explicit eight-step sequencer, hardware-ROM validation, and broader trigger/length edge conformance remain open.


## Phase 2 follow-up — immediate PSG channel expiry on extra length clock — 2026-12-05

When a trigger or length-enable transition requires the hardware's extra length clock, the affected PSG channel now becomes inactive immediately if that clock consumes its final length unit. Square 1 and Square 2 enter the inactive-volume sentinel state; Wave and Noise clear their active flags. This avoids leaving a channel audible/active until the next regular sample-batched length update.

Regression test: `extra_length_clock_disables_channels_when_it_expires_the_counter`, covering all four PSG channels at the extra-clock boundary. The register-width test fixture was also moved away from that boundary so it tests register field widths without accidentally triggering a channel-expiry event.

GitHub Actions run [47576452995](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47576452995) passed workspace and debugger-feature checks/tests on Ubuntu, macOS and Windows.

This closes one extra-length-clock expiry case, not the full trigger/length ordering matrix. The PSG still derives clocks from elapsed global cycles rather than an explicit serialized eight-step sequencer state. FIFO/DMA arbitration, timer edge ordering, mixer/routing conformance and hardware-ROM validation remain open.


## Phase 2 follow-up — logarithmic noise LFSR catch-up — 2026-12-05

Noise oscillator catch-up now advances the 7-bit or 15-bit LFSR with exponentiation of its linear GF(2) transition transform, reducing a large delayed update from O(n) transitions to O(log n) transform steps. The implementation preserves the output bit produced by the final transition even when elapsed clocks cover an exact full LFSR period (the register state itself returns to its starting value).

Regression coverage compares the jump-ahead state with an iterative reference for both register widths and large clock counts, and separately verifies the final output bit across a complete period. Implementation: [96ad8c4](https://github.com/Likounsee/PeaceEmu-GB/commit/96ad8c49b1aca0ff3b0b998821f3a530034d5647), with full-period correction [2a8b4a4](https://github.com/Likounsee/PeaceEmu-GB/commit/2a8b4a44139f276a93c1e40ef20c9566208ad7d2) and regression strengthening [c690686](https://github.com/Likounsee/PeaceEmu-GB/commit/c6906861982545b3264cd73038a66a4139ee8d48). GitHub Actions run [47577634041](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47577634041) passed workspace and debugger-feature checks/tests on Ubuntu, macOS and Windows. No benchmark was run; the complexity reduction is established by the algorithm and reference tests, not by a measured speedup.

## Phase 2 follow-up — logarithmic noise LFSR catch-up — 2026-12-06

The noise oscillator's delayed catch-up path now applies powers of the 7-bit or 15-bit linear feedback transition over GF(2), reducing the number of operations from one per elapsed oscillator edge to logarithmic transform composition. The state transition is checked against an iterative reference for both widths, multiple basis/seed states, and elapsed counts through one million clocks. A separate full-period regression verifies that the output bit reflects the final transition even when the LFSR state returns to its starting value.

Implementation: [96ad8c4](https://github.com/Likounsee/PeaceEmu-GB/commit/96ad8c49b1aca0ff3b0b998821f3a530034d5647); full-period output correction [2a8b4a4](https://github.com/Likounsee/PeaceEmu-GB/commit/2a8b4a44139f276a93c1e40ef20c9566208ad7d2); strengthened reference test [c690686](https://github.com/Likounsee/PeaceEmu-GB/commit/c6906861982545b3264cd73038a66a4139ee8d48). GitHub Actions run [47577634041](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47577634041) passed workspace and debugger-feature checks/tests on Ubuntu, macOS and Windows. No benchmark was run, so no measured speedup is claimed.

The PSG still does not have a dedicated eight-step sequencer state machine. Its length, sweep and envelope events are derived from elapsed global cycles and phase offsets. The remaining work includes explicit sequencer event ordering, full trigger/length-enable interaction coverage, FIFO/DMA simultaneous-request arbitration, timer edge conformance, mixer/routing validation and hardware test-ROM verification.


## Phase 2 follow-up — delayed cascaded timer batch with simultaneous FIFO DMA — 2026-12-06

A new integration regression exercises the delayed MMIO synchronization path with two Direct Sound FIFOs using independent timer selections. FIFO A is clocked by Timer 1 in cascade mode; FIFO B remains clocked by Timer 0. Both FIFOs are filled to 17 samples and have independent special-timing DMA channels targeting FIFO A/B. A delayed five-cycle synchronization causes two Timer 0 overflows and two cascaded Timer 1 overflows. The test verifies both timer counters, both FIFO sample counts (15 each), both DMA channels' pending state and both timer IRQ flags.

Regression test: `delayed_timer_batch_cascades_into_both_direct_sound_fifos_and_dma_channels` in `timer.rs`. GitHub Actions run [47581959945](https://github.com/Likounsee/PeaceEmu-GB/actions/runs/47581959945) passed workspace checks/tests and debugger-feature checks/tests on Ubuntu, Windows and macOS.

This protects the combined delayed-overflow/cascade/FIFO/DMA path, including simultaneous A/B requests. It does not yet establish complete DMA arbitration timing or hardware-ROM conformance. The explicit eight-step PSG sequencer, full timer edge matrix, mixer/routing validation and hardware test-ROM verification remain open.


## Phase 2 follow-up — shared PSG frame-sequencer edge ordering — 2026-12-06

A combined eight-step regression now exercises the shared PSG timing schedule rather than testing each divider in isolation. It verifies square-channel sweep clocks on steps 2 and 6, the envelope clock on step 7, and wave-channel length clocks on steps 2, 4, 6 and the wrapped step 0. The test advances the sound controller in exact 32,768-cycle sequencer intervals and checks the observable channel state at each relevant edge.

Regression test: `psg_shared_frame_sequencer_orders_length_sweep_and_envelope_edges` in `sound/mod.rs`.

This strengthens coverage of the existing elapsed-cycle/phase-offset model; it does not introduce a dedicated serialized eight-step sequencer state machine. Save-state compatibility remains a constraint on that future architectural change.


## Phase 2 follow-up — trigger/length-enable edge coverage across all PSG channels — 2026-12-06

Added paired regressions for square 1, square 2, wave and noise channels. The first verifies that triggering with length enabled while the next sequencer step is not a length step applies exactly one extra decrement to every channel. The second verifies that the same writes do not apply that extra decrement when the next sequencer step itself clocks length. This closes a channel-coverage gap in the previous square-1-only trigger edge test; it does not claim full hardware-ROM conformance.

Regression tests: `all_psg_channels_apply_trigger_length_extra_clock_consistently` and `all_psg_channels_skip_extra_length_clock_before_length_step` in `sound/mod.rs`.


## Phase 2 follow-up — PSG synchronization batch-partition invariance — 2026-12-06

Added a differential regression that configures all four PSG channels, including square 1 sweep, envelopes, timed length counters, wave playback and noise LFSR. One controller advances by a single 1,000,003-cycle batch; the other advances through a deterministic sequence of irregular chunks. The test compares cycle/oscillator phases, sweep state, LFSR/output, envelope volumes, lengths and active flags. This detects state drift caused by audio callback or MMIO synchronization partitioning without claiming external hardware-ROM conformance.

Regression test: `psg_channel_state_is_independent_of_audio_sync_batch_partitioning` in `sound/mod.rs`.


## Phase 2 follow-up — active-sweep batch-partition regression and remaining overflow edge — 2026-12-06

The batch-partition differential regression now runs a 500,003-cycle scenario with four valid, non-overflowing square-1 sweep clocks while all four PSG channels have timed length/envelope activity. It compares one large synchronization against deterministic irregular chunks, including oscillator phases, LFSR state/output, sweep frequency, envelope volumes, lengths and active flags.

The first, longer version of this regression exposed a divergence when square-1 sweep overflow disabled the channel inside a large batch: the batched path and fragmented path left different square-1 length values. The test was narrowed to the non-overflowing sweep path rather than masking that unresolved case. Sweep-overflow ordering relative to length clocks across large synchronization batches remains an explicit issue for the sequencer/event-ordering work; do not treat the current regression as covering that edge.

Regression test: `psg_channel_state_is_independent_of_audio_sync_batch_partitioning` in `sound/mod.rs`.


## Phase 2 follow-up — square-1 length divider after sweep overflow — 2026-12-06

A differential regression exposed and now fixes a synchronization-partition bug: when square 1 sweep overflow disabled the channel inside a large audio synchronization batch, the code stopped advancing its timed length counter for the remainder of that batch. Fragmented synchronization continued to clock the shared length divider, leaving different saved/runtime channel state. Length advancement is now independent of the channel's active-volume sentinel, so the counter continues to receive frame-sequencer clocks after sweep disables output.

Regression test: `square1_length_clock_continues_after_sweep_overflow_in_large_batches` compares a single 262,144-cycle update with eight 32,768-cycle updates and verifies identical sweep and length state. This addresses the previously documented overflow divergence; full explicit sequencer event ordering and hardware-ROM conformance remain open.


## Phase 2 follow-up — overflow-safe SOUNDBIAS arithmetic — 2026-12-06

The SOUNDBIAS offset/clamp/subtract operation now uses a 32-bit intermediate instead of performing the offset addition in `i16`. The current mixer output is normally bounded, but this prevents debug overflow or optimized-build wrapping if an extreme signed sample reaches the bias stage after restored-state corruption or future mixer changes.

Regression test: `sound_bias_clamps_extreme_signed_samples_without_overflow` covers both `i16` extremes and a value below the DAC window. This hardens arithmetic safety; it does not change the intended 10-bit DAC clamp or establish hardware-ROM conformance.


## Phase 2 follow-up — SOUNDBIAS register mask and PWM rate matrix — 2026-12-06

Added a register-level regression covering all four SOUNDBIAS PWM resolution settings. It verifies the implemented writable mask (bias bits 1–9 and resolution bits 14–15), reserved/bit-zero masking, the corresponding 32.768/65.536/131.072/262.144 kHz sample rates and 512/256/128/64-cycle sample periods. It also confirms SOUNDBIAS remains writable while master sound is disabled.

Regression test: `sound_bias_masks_reserved_bits_and_selects_all_pwm_rates` in `sound/mod.rs`. Register layout cross-checked against gbadoc and GBATEK; no hardware-ROM conformance claim is made.


## Phase 2 follow-up — resampler output-rate recovery after corrupted restore — 2026-12-06

Hardened `CosineResampler::set_output_rate`: an invalid host rate no longer uses a potentially corrupted restored `out_freq` as its fallback. The setter first validates the previous rate and falls back to 44.1 kHz if necessary, then applies the host rate and resets interpolation phase when recovery or reconfiguration changes the effective rate.

Regression test: `invalid_host_rate_recovers_corrupted_restored_output_rate` injects a NaN output rate and an infinite host rate, verifies recovery to 44.1 kHz and phase reset, then confirms finite output resumes.


## Phase 2 follow-up — noise LFSR fast-forward equivalence — 2026-12-06

Added a differential test for the logarithmic GF(2) LFSR jump used when audio synchronization batches span many noise clocks. For both 7-bit and 15-bit hardware modes, several non-zero seeds are advanced across short transitions, boundary counts, complete polynomial periods, and a large irregular count; every result is compared with the reference one-clock transition loop. The test also verifies recovery from an all-zero restored state. This validates the optimized jump-ahead primitive against the simple transition definition; it does not replace hardware-ROM audio conformance testing.

Regression test: `noise_lfsr_fast_forward_matches_single_clock_transitions` in `sound/mod.rs`.


## Phase 2 follow-up — noise channel batch/fragmentation determinism — 2026-12-06

Added a channel-level differential regression that advances the noise channel through 2,000,003 CPU cycles in one synchronization batch and compares it with 2,000 batches plus a final three-cycle update. Both 7-bit and 15-bit LFSR modes are exercised with nontrivial initial states and a phase positioned immediately before a clock edge. The test compares the final LFSR, emitted output polarity, divider phase, channel activity and global APU cycle count. This checks that the logarithmic fast-forward path preserves externally relevant noise state regardless of audio synchronization granularity.

Regression test: `noise_channel_large_sync_batches_match_fragmented_clocking` in `sound/mod.rs`.

## Phase 2 follow-up — frame-sequencer phase-offset arithmetic differential test — 2026-12-06

Added a reference-model regression for the constant-time PSG divider edge counter used by sweep, envelope and other phase-offset clocks. It compares the optimized edge-count calculation against a cycle-by-cycle reference across zero/short/large elapsed intervals, multiple periods and offsets, and global cycle values near `usize::MAX`. This validates the phase arithmetic primitive independently of channel behavior; it does not introduce a dedicated sequencer state machine or claim hardware-ROM conformance.

Regression test: `offset_sequencer_edge_count_matches_cycle_by_cycle_reference` in `sound/mod.rs`.

## Phase 2 follow-up — length-expiration ordering differential test — 2026-12-06

Added a cycle-by-cycle reference test for the optimized helper that counts sweep/envelope edges only while a length-enabled PSG channel remains active. The matrix covers sweep/envelope periods, both frame-sequencer offsets, multiple length-counter values, phases around frame boundaries, and intervals immediately before/at/after expiration. This specifically guards against counting an envelope/sweep edge on or after the cycle that disables the channel.

Regression test: `envelope_and_sweep_edges_stop_at_the_exact_length_expiration_boundary` in `sound/mod.rs`.


## Phase 2 follow-up — Direct Sound FIFO reference-queue differential test — 2026-12-06

Added a deterministic 50,000-operation mixed read/write regression for the 32-byte Direct Sound ring FIFO. The optimized ring buffer is compared after every operation against a simple `VecDeque` reference, including full-FIFO dropped writes, empty reads, signed sample values, repeated wraparound and occupancy tracking. The final drain also verifies ordering and empty-state behavior.

Regression test: `fifo_matches_reference_queue_under_long_mixed_read_write_sequences` in `sound/fifo.rs`. This validates FIFO storage semantics independently from timer-triggered DMA arbitration.


## Phase 2 follow-up — exact Direct Sound FIFO underflow boundary — 2026-12-06

Added an exact-boundary regression for delayed timer batches that consume the final queued sample. When the batch contains exactly as many timer overflows as available FIFO bytes, the DAC retains the final sample value for that tick; silence is selected only on the next timer overflow. This distinguishes an exactly-emptying batch from a true underflow batch, where additional overflows occur after the FIFO has emptied.

Regression test: `fifo_outputs_last_sample_until_the_first_overflow_after_emptying` in `sound/mod.rs`.


## Phase 2 follow-up — timer overflow arithmetic differential test — 2026-12-06

Added a deterministic 20,000-case differential regression comparing the O(1) timer counter/overflow calculation with a per-tick reference model. Cases vary the live counter, reload value and elapsed tick batch, including large batches that cross multiple reload boundaries.

Regression test: `counter_advance_matches_cycle_by_cycle_reference_across_reload_boundaries` in `timer.rs`. This validates timer arithmetic independently of scheduler/IRQ/cascade dispatch.


## Phase 2 follow-up — timer/FIFO batch and sequencer architecture audit — 2026-12-06

Re-audited `Timers::dispatch_timer_overflows`, `SoundController::handle_timer_overflow`, `advance_channels_by` and the Direct Sound FIFO DMA notification path. Cascaded timers propagate the full overflow count arithmetically; IRQ status is latched, while Direct Sound consumes the exact number of FIFO samples represented by the timer batch and requests FIFO DMA at the 16-byte threshold. Existing integration coverage exercises two cascaded timers, both FIFO timer selections, both DMA channels and simultaneous pending requests. No additional defect was established in this pass.

The main remaining architectural limitation is unchanged: PSG sweep, envelope and length behavior is derived from elapsed-cycle/phase-offset arithmetic rather than a dedicated serialized eight-step sequencer. The next meaningful work is an event-ordered reference model for mixed length/sweep/envelope edges (including sweep overflow and trigger writes), followed by an implementation only if the model exposes a behavioral divergence. Keep FIFO/timer DMA arbitration tests separate from PSG sequencer tests so failures identify the responsible subsystem. No code change or new hardware-ROM conformance claim is made by this audit.


## Phase 2 follow-up — polyphase windowed-sinc resampler

The previous two-point cosine interpolator has been replaced on the development branch by a 37-tap, 256-phase windowed-sinc reconstruction filter. The cutoff follows the input/output rate ratio with a guard band, reducing aliasing during downsampling while retaining the passband during upsampling. Fractional-phase kernels are precomputed when rates change and linearly interpolated during output, avoiding per-output trigonometric work.

The FIR history and coefficient table are runtime-only serde-skipped fields. This deliberately preserves the existing bincode save-state field layout. When a state is restored, the history is seeded from the last serialized input sample and the filter table is rebuilt lazily; this avoids an initial silence burst, although the full pre-save waveform history cannot be reconstructed and the first few milliseconds after loading may differ slightly.

Regression coverage added on the development branch:
- Passband preservation and stopband/alias rejection when converting 44.1 kHz to 22.05 kHz.
- DC-gain normalization for every fractional phase in the coefficient table.
- Deterministic output counts and phase across upsampling/downsampling ratios.
- Finite-sample handling and recovery of runtime-only filter state after save-state decoding.

This improves host-rate conversion quality; it does not by itself make the PSG generator or Direct Sound timing cycle-accurate. Hardware test-ROM validation and measured frequency-response validation remain required.
