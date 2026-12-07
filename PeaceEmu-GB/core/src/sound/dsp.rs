use super::StereoSample;

use serde::{Deserialize, Serialize};

const MIN_SAMPLE_RATE: f32 = 8_000.0;
const MAX_SAMPLE_RATE: f32 = 384_000.0;

// A causal, windowed-sinc reconstruction filter. The 16.5-input-sample
// group delay is deliberate: it gives the filter enough past samples while
// keeping its response symmetric for every fractional output phase.
const FILTER_TAPS: usize = 37;
const FILTER_PHASES: usize = 256;
const FILTER_GROUP_DELAY: f64 = 16.5;
const FILTER_RADIUS: f64 = 16.5;
const FILTER_CUTOFF_GUARD: f64 = 0.94;

#[inline]
fn sanitize_sample_rate(rate: f32, fallback: f32) -> f32 {
    if rate.is_finite() && rate > 0.0 {
        rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE)
    } else {
        fallback
    }
}

#[inline]
fn sinc(value: f64) -> f64 {
    if value.abs() < 1.0e-12 {
        1.0
    } else {
        let angle = std::f64::consts::PI * value;
        angle.sin() / angle
    }
}

fn build_filter_table(in_freq: f32, out_freq: f32) -> Vec<[f32; FILTER_TAPS]> {
    // When downsampling, lower the cutoff in proportion to the output rate.
    // The guard band keeps energy above the new Nyquist frequency from
    // folding back into the audible band.
    let cutoff = (f64::from(out_freq) / f64::from(in_freq))
        .min(1.0)
        .mul_add(FILTER_CUTOFF_GUARD, 0.0)
        .clamp(0.01, 1.0);
    let mut table = Vec::with_capacity(FILTER_PHASES + 1);

    for phase_index in 0..=FILTER_PHASES {
        let phase = phase_index as f64 / FILTER_PHASES as f64;
        let center = FILTER_GROUP_DELAY + 1.0 - phase;
        let mut coefficients = [0.0; FILTER_TAPS];
        let mut sum = 0.0_f64;

        for (tap, coefficient) in coefficients.iter_mut().enumerate() {
            let distance = tap as f64 - center;
            let window_position = distance / FILTER_RADIUS;
            if window_position.abs() >= 1.0 {
                continue;
            }

            // Blackman window, centered on the fractional reconstruction
            // position rather than on a fixed integer tap.
            let window = 0.42
                + 0.5 * (std::f64::consts::PI * window_position).cos()
                + 0.08 * (2.0 * std::f64::consts::PI * window_position).cos();
            let value = cutoff * sinc(cutoff * distance) * window;
            *coefficient = value as f32;
            sum += value;
        }

        // DC gain must remain one for every fractional phase.
        if sum.is_finite() && sum.abs() > 1.0e-12 {
            for coefficient in &mut coefficients {
                *coefficient = (*coefficient as f64 / sum) as f32;
            }
        }
        table.push(coefficients);
    }

    table
}

pub trait Resampler {
    fn feed(&mut self, s: &StereoSample<f32>, output: &mut Vec<StereoSample<f32>>);
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CosineResampler {
    last_in_sample: StereoSample<f32>,
    phase: f32,
    pub in_freq: f32,
    out_freq: f32,

    // Runtime-only DSP state. Keeping these fields out of serde preserves the
    // existing bincode save-state layout. A restored resampler reconstructs
    // its history from last_in_sample and warms the FIR without output silence.
    #[serde(skip)]
    history: Vec<StereoSample<f32>>,
    #[serde(skip)]
    history_cursor: usize,
    #[serde(skip)]
    history_initialized: bool,
    #[serde(skip)]
    filter_table: Vec<[f32; FILTER_TAPS]>,
    #[serde(skip)]
    filter_in_freq: f32,
    #[serde(skip)]
    filter_out_freq: f32,
}

impl Resampler for CosineResampler {
    fn feed(&mut self, s: &StereoSample<f32>, output: &mut Vec<StereoSample<f32>>) {
        // Save states are external input. Revalidate both rates here as well as
        // in the constructor so corrupt values cannot suppress audio or hang
        // the resampling loop.
        self.in_freq = sanitize_sample_rate(self.in_freq, 32_768.0);
        self.out_freq = sanitize_sample_rate(self.out_freq, 44_100.0);

        let current_sample = [
            if s[0].is_finite() { s[0] } else { 0.0 },
            if s[1].is_finite() { s[1] } else { 0.0 },
        ];
        for channel in 0..2 {
            if !self.last_in_sample[channel].is_finite() {
                self.last_in_sample[channel] = 0.0;
            }
        }

        self.ensure_filter_table();
        if !self.history_initialized {
            self.history.resize(FILTER_TAPS, self.last_in_sample);
            self.history.fill(self.last_in_sample);
            self.history_cursor = 0;
            self.history_initialized = true;
        }

        self.history[self.history_cursor] = current_sample;
        self.history_cursor = (self.history_cursor + 1) % FILTER_TAPS;

        // Keep the phase accumulator in f64 to avoid drift at exact rate
        // ratios. The table interpolates adjacent fractional-delay kernels.
        let phase_step = f64::from(self.in_freq) / f64::from(self.out_freq);
        if !phase_step.is_finite() || phase_step <= 0.0 {
            self.phase = 0.0;
            self.last_in_sample = current_sample;
            return;
        }

        let mut phase = f64::from(self.phase);
        if !phase.is_finite() || phase < 0.0 || phase >= phase_step {
            phase = 0.0;
        }

        while phase < 1.0 {
            let table_position = (phase * FILTER_PHASES as f64)
                .clamp(0.0, FILTER_PHASES as f64);
            let table_index = (table_position.floor() as usize).min(FILTER_PHASES - 1);
            let fraction = (table_position - table_index as f64) as f32;
            let first = &self.filter_table[table_index];
            let second = &self.filter_table[table_index + 1];

            let mut sample = [0.0_f32; 2];
            for tap in 0..FILTER_TAPS {
                let coefficient = first[tap] + (second[tap] - first[tap]) * fraction;
                let history_index =
                    (self.history_cursor + FILTER_TAPS - 1 - tap) % FILTER_TAPS;
                sample[0] += self.history[history_index][0] * coefficient;
                sample[1] += self.history[history_index][1] * coefficient;
            }
            output.push(sample);
            phase += phase_step;
        }

        self.phase = (phase - 1.0) as f32;
        self.last_in_sample = current_sample;
    }
}

impl CosineResampler {
    pub fn new(in_freq: f32, out_freq: f32) -> CosineResampler {
        let mut resampler = CosineResampler {
            last_in_sample: Default::default(),
            phase: 0.0,
            in_freq: sanitize_sample_rate(in_freq, 32_768.0),
            out_freq: sanitize_sample_rate(out_freq, 44_100.0),
            history: vec![[0.0; 2]; FILTER_TAPS],
            history_cursor: 0,
            history_initialized: false,
            filter_table: Vec::new(),
            filter_in_freq: 0.0,
            filter_out_freq: 0.0,
        };
        resampler.rebuild_filter_table();
        resampler
    }

    fn rebuild_filter_table(&mut self) {
        self.filter_table = build_filter_table(self.in_freq, self.out_freq);
        self.filter_in_freq = self.in_freq;
        self.filter_out_freq = self.out_freq;
    }

    fn ensure_filter_table(&mut self) {
        if self.filter_table.len() != FILTER_PHASES + 1
            || self.filter_in_freq != self.in_freq
            || self.filter_out_freq != self.out_freq
        {
            self.rebuild_filter_table();
        }
    }

    /// Update the emulated input rate at an audio-sample boundary.
    /// The FIR history remains valid; only its cutoff and phase grid change.
    pub fn set_input_rate(&mut self, in_freq: f32) -> bool {
        let previous_rate = sanitize_sample_rate(self.in_freq, 32_768.0);
        let next_rate = sanitize_sample_rate(in_freq, previous_rate);
        if next_rate == self.in_freq {
            return false;
        }

        self.in_freq = next_rate;
        self.phase = 0.0;
        self.rebuild_filter_table();
        true
    }

    /// Update the host output rate at an audio-sample boundary.
    pub fn set_output_rate(&mut self, out_freq: f32) -> bool {
        let previous_rate = sanitize_sample_rate(self.out_freq, 44_100.0);
        let next_rate = sanitize_sample_rate(out_freq, previous_rate);
        if next_rate == self.out_freq {
            return false;
        }

        self.out_freq = next_rate;
        self.phase = 0.0;
        self.rebuild_filter_table();
        true
    }

    #[inline]
    pub(super) fn phase(&self) -> f32 {
        self.phase
    }

    #[inline]
    pub fn output_rate(&self) -> f32 {
        self.out_freq
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[StereoSample<f32>]) -> f64 {
        let sum = samples
            .iter()
            .map(|sample| f64::from(sample[0]) * f64::from(sample[0]))
            .sum::<f64>();
        (sum / samples.len().max(1) as f64).sqrt()
    }

    fn render_sine(input_rate: f32, output_rate: f32, frequency: f64) -> Vec<StereoSample<f32>> {
        let mut resampler = CosineResampler::new(input_rate, output_rate);
        let mut output = Vec::new();
        let sample_count = 8_192usize;

        for index in 0..sample_count {
            let phase = 2.0 * std::f64::consts::PI * frequency * index as f64
                / f64::from(input_rate);
            let sample = (phase.sin() * 0.5) as f32;
            resampler.feed(&[sample, sample], &mut output);
        }

        output
    }

    #[test]
    fn resampler_produces_expected_output_rate_over_many_input_samples() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        let mut output = Vec::new();

        for index in 0..100 {
            let sample = index as f32;
            resampler.feed(&[sample, -sample], &mut output);
        }

        assert!((134..=136).contains(&output.len()));
        assert!(output.iter().all(|sample| sample[0].is_finite() && sample[1].is_finite()));
    }

    #[test]
    fn resampler_output_count_and_phase_are_deterministic_for_up_and_downsampling() {
        for (input_rate, output_rate, input_samples) in [
            (32_768.0, 44_100.0, 10_000usize),
            (44_100.0, 32_768.0, 10_000usize),
            (384_000.0, 8_000.0, 1_000usize),
            (8_000.0, 384_000.0, 1_000usize),
        ] {
            let mut resampler = CosineResampler::new(input_rate, output_rate);
            let mut output = Vec::new();

            for index in 0..input_samples {
                let sample = index as f32;
                resampler.feed(&[sample, -sample], &mut output);
            }

            let expected_phase_step = input_rate as f64 / output_rate as f64;
            let expected_total_phase = input_samples as f64 / expected_phase_step;
            let expected_output_count = expected_total_phase.ceil() as usize;
            let expected_phase = expected_output_count as f64 * expected_phase_step
                - input_samples as f64;

            assert_eq!(
                output.len(),
                expected_output_count,
                "input={input_rate}, output={output_rate}",
            );
            assert!(
                (resampler.phase as f64 - expected_phase).abs() < 0.001,
                "input={input_rate}, output={output_rate}, phase={}, expected={expected_phase}",
                resampler.phase,
            );
            assert!(
                output.iter().all(|sample| sample[0].is_finite() && sample[1].is_finite()),
            );
        }
    }

    #[test]
    fn windowed_sinc_preserves_passband_and_rejects_aliases_when_downsampling() {
        let passband = render_sine(44_100.0, 22_050.0, 1_000.0);
        let stopband = render_sine(44_100.0, 22_050.0, 15_000.0);

        // Ignore the initial FIR warm-up and final boundary samples.
        let passband_rms = rms(&passband[64..passband.len() - 64]);
        let stopband_rms = rms(&stopband[64..stopband.len() - 64]);

        assert!(passband_rms > 0.30, "passband RMS too low: {passband_rms}");
        assert!(
            stopband_rms < passband_rms * 0.03,
            "alias rejection too weak: pass={passband_rms}, stop={stopband_rms}",
        );
    }

    #[test]
    fn filter_table_is_normalized_for_every_fractional_phase() {
        let table = build_filter_table(44_100.0, 22_050.0);
        assert_eq!(table.len(), FILTER_PHASES + 1);

        for (phase, coefficients) in table.iter().enumerate() {
            let sum = coefficients.iter().sum::<f32>();
            assert!(
                (sum - 1.0).abs() < 1.0e-5,
                "phase {phase} has DC gain {sum}",
            );
        }
    }

    #[test]
    fn serialized_resampler_keeps_legacy_layout_and_recovers_runtime_filter_state() {
        let config = bincode::config::legacy();
        let mut original = CosineResampler::new(32_768.0, 44_100.0);
        let mut prefix_output = Vec::new();

        for index in 0..137 {
            let sample = (index as f32 * 0.125).sin();
            original.feed(&[sample, -sample], &mut prefix_output);
        }

        let encoded = bincode::serde::encode_to_vec(&original, config)
            .expect("resampler state should serialize");
        let (mut restored, consumed): (CosineResampler, usize) =
            bincode::serde::decode_from_slice(&encoded, config)
                .expect("resampler state should deserialize");
        assert_eq!(consumed, encoded.len());
        assert_eq!(restored.phase, original.phase);
        assert_eq!(restored.last_in_sample, original.last_in_sample);
        assert!(restored.filter_table.is_empty());
        assert!(!restored.history_initialized);

        let mut restored_output = Vec::new();
        for index in 137..512 {
            let sample = (index as f32 * 0.125).sin();
            restored.feed(&[sample, -sample], &mut restored_output);
        }

        assert!(!restored_output.is_empty());
        assert!(restored_output
            .iter()
            .all(|sample| sample[0].is_finite() && sample[1].is_finite()));
        assert!(restored.history_initialized);
        assert_eq!(restored.filter_table.len(), FILTER_PHASES + 1);
    }

    #[test]
    fn non_finite_samples_and_restored_history_cannot_poison_resampler_output() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        resampler.last_in_sample = [f32::NAN, f32::INFINITY];
        let mut output = Vec::new();

        resampler.feed(&[f32::NEG_INFINITY, 1.0], &mut output);

        assert!(!output.is_empty());
        assert!(output
            .iter()
            .all(|sample| sample[0].is_finite() && sample[1].is_finite()));
        assert_eq!(resampler.last_in_sample, [0.0, 1.0]);

        resampler.feed(&[2.0, f32::NAN], &mut output);
        assert!(output
            .iter()
            .all(|sample| sample[0].is_finite() && sample[1].is_finite()));
        assert_eq!(resampler.last_in_sample, [2.0, 0.0]);
    }

    #[test]
    fn output_rate_changes_are_sanitized_and_reset_only_the_old_phase() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        resampler.phase = 0.25;

        assert!(resampler.set_output_rate(48_000.0));
        assert_eq!(resampler.output_rate(), 48_000.0);
        assert_eq!(resampler.phase, 0.0);
        assert!(!resampler.set_output_rate(48_000.0));
        assert!(!resampler.set_output_rate(f32::NAN));
        assert_eq!(resampler.output_rate(), 48_000.0);

        assert!(!resampler.set_output_rate(f32::INFINITY));
        assert_eq!(resampler.output_rate(), 48_000.0);
    }

    #[test]
    fn input_rate_changes_reset_only_the_old_phase() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        resampler.phase = 0.25;
        resampler.last_in_sample = [0.5, -0.5];

        assert!(resampler.set_input_rate(65_536.0));
        assert_eq!(resampler.in_freq, 65_536.0);
        assert_eq!(resampler.phase, 0.0);
        assert_eq!(resampler.last_in_sample, [0.5, -0.5]);
        assert!(!resampler.set_input_rate(65_536.0));
        assert!(!resampler.set_input_rate(f32::NAN));
        assert_eq!(resampler.in_freq, 65_536.0);
    }

    #[test]
    fn invalid_host_rate_recovers_corrupted_restored_output_rate() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        resampler.out_freq = f32::NAN;
        resampler.phase = 0.75;

        assert!(resampler.set_output_rate(f32::INFINITY));
        assert_eq!(resampler.output_rate(), 44_100.0);
        assert_eq!(resampler.phase, 0.0);

        let mut output = Vec::new();
        resampler.feed(&[0.25, -0.25], &mut output);
        assert!(!output.is_empty());
        assert!(output.iter().all(|sample| sample[0].is_finite() && sample[1].is_finite()));
    }

    #[test]
    fn invalid_host_sample_rate_uses_a_safe_default() {
        let mut resampler = CosineResampler::new(0.0, f32::NAN);
        assert_eq!(resampler.in_freq, 32_768.0);
        assert_eq!(resampler.out_freq, 44_100.0);

        let mut output = Vec::new();
        for _ in 0..100 {
            resampler.feed(&[0.25, -0.25], &mut output);
        }
        assert!(!output.is_empty());
    }

    #[test]
    fn corrupted_frequency_state_uses_safe_default_and_keeps_resampling() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        resampler.in_freq = 0.0;
        let mut output = Vec::new();

        resampler.feed(&[1.0, -1.0], &mut output);

        assert_eq!(resampler.in_freq, 32_768.0);
        assert_eq!(resampler.out_freq, 44_100.0);
        assert_eq!(output.len(), 2);
        assert!(resampler.phase.is_finite() && (0.0..1.0).contains(&resampler.phase));
        assert_eq!(resampler.last_in_sample, [1.0, -1.0]);
    }

    #[test]
    fn finite_but_corrupt_resampler_state_is_recovered_before_audio_is_suppressed() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        resampler.in_freq = f32::MAX;
        resampler.out_freq = 44_100.0;
        resampler.phase = f32::MAX;
        let mut output = Vec::new();

        resampler.feed(&[0.5, -0.5], &mut output);

        assert_eq!(resampler.in_freq, MAX_SAMPLE_RATE);
        assert_eq!(resampler.out_freq, 44_100.0);
        let expected_phase = (MAX_SAMPLE_RATE as f64 / 44_100.0 - 1.0) as f32;
        assert_eq!(resampler.phase, expected_phase);
        assert!(resampler.phase >= 0.0 && resampler.phase < MAX_SAMPLE_RATE / 44_100.0);
        assert_eq!(resampler.last_in_sample, [0.5, -0.5]);
        assert_eq!(output, vec![[0.0, 0.0]]);
    }

    fn render_constant(
        input_rate: f32,
        output_rate: f32,
        sample: StereoSample<f32>,
        input_count: usize,
    ) -> Vec<StereoSample<f32>> {
        let mut resampler = CosineResampler::new(input_rate, output_rate);
        let mut output = Vec::new();
        for _ in 0..input_count {
            resampler.feed(&sample, &mut output);
        }
        output
    }

    #[test]
    fn constant_signal_keeps_unity_dc_gain_across_supported_rate_ratios() {
        for (input_rate, output_rate) in [
            (32_768.0, 44_100.0),
            (44_100.0, 22_050.0),
            (22_050.0, 48_000.0),
            (384_000.0, 8_000.0),
            (8_000.0, 384_000.0),
        ] {
            let output = render_constant(input_rate, output_rate, [0.25, -0.5], 8_192);
            assert!(output.len() > 64, "insufficient output for {input_rate}->{output_rate}");

            // The causal FIR has a finite startup transient. After it has
            // filled, every fractional phase must preserve a constant signal.
            let steady = &output[64..];
            let left_mean = steady.iter().map(|sample| f64::from(sample[0])).sum::<f64>()
                / steady.len() as f64;
            let right_mean = steady.iter().map(|sample| f64::from(sample[1])).sum::<f64>()
                / steady.len() as f64;
            assert!(
                (left_mean - 0.25).abs() < 0.002,
                "left DC gain drifted for {input_rate}->{output_rate}: {left_mean}",
            );
            assert!(
                (right_mean + 0.5).abs() < 0.002,
                "right DC gain drifted for {input_rate}->{output_rate}: {right_mean}",
            );
        }
    }

    #[test]
    fn stereo_channels_are_filtered_independently_without_crosstalk() {
        for (input_rate, output_rate) in [
            (32_768.0, 44_100.0),
            (44_100.0, 22_050.0),
            (8_000.0, 384_000.0),
        ] {
            let left_only = render_constant(input_rate, output_rate, [0.5, 0.0], 512);
            assert!(left_only.iter().any(|sample| sample[0].abs() > 0.1));
            assert!(
                left_only.iter().all(|sample| sample[1] == 0.0),
                "right channel received left-channel energy for {input_rate}->{output_rate}",
            );

            let right_only = render_constant(input_rate, output_rate, [0.0, -0.5], 512);
            assert!(right_only.iter().any(|sample| sample[1].abs() > 0.1));
            assert!(
                right_only.iter().all(|sample| sample[0] == 0.0),
                "left channel received right-channel energy for {input_rate}->{output_rate}",
            );
        }
    }

    #[test]
    fn changing_sample_rates_rebuilds_coefficients_without_discarding_fir_history() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        let mut output = Vec::new();

        for _ in 0..128 {
            resampler.feed(&[0.25, -0.25], &mut output);
        }
        assert!(resampler.history_initialized);
        let history_before = resampler.history.clone();
        let cursor_before = resampler.history_cursor;

        assert!(resampler.set_output_rate(48_000.0));
        assert_eq!(resampler.phase, 0.0);
        assert_eq!(resampler.history, history_before);
        assert_eq!(resampler.history_cursor, cursor_before);
        assert_eq!(resampler.filter_out_freq, 48_000.0);
        assert_eq!(resampler.filter_table.len(), FILTER_PHASES + 1);

        assert!(resampler.set_input_rate(65_536.0));
        assert_eq!(resampler.phase, 0.0);
        assert_eq!(resampler.history, history_before);
        assert_eq!(resampler.history_cursor, cursor_before);
        assert_eq!(resampler.filter_in_freq, 65_536.0);

        output.clear();
        for _ in 0..128 {
            resampler.feed(&[0.25, -0.25], &mut output);
        }
        assert!(!output.is_empty());
        assert!(output.iter().all(|sample| sample[0].is_finite() && sample[1].is_finite()));
    }

}
