use super::StereoSample;

use serde::{Deserialize, Serialize};

const PI: f32 = std::f32::consts::PI;
const MIN_SAMPLE_RATE: f32 = 8_000.0;
const MAX_SAMPLE_RATE: f32 = 384_000.0;

#[inline]
fn sanitize_sample_rate(rate: f32, fallback: f32) -> f32 {
    if rate.is_finite() && rate > 0.0 {
        rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE)
    } else {
        fallback
    }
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
}

fn cosine_interpolation(y1: f32, y2: f32, phase: f32) -> f32 {
    let mu2 = (1.0 - (PI * phase).cos()) / 2.0;
    y1 * (1.0 - mu2) + y2 * mu2
}

impl Resampler for CosineResampler {
    fn feed(&mut self, s: &StereoSample<f32>, output: &mut Vec<StereoSample<f32>>) {
        // Save states are external input. Revalidate both rates here as well as
        // in the constructor: a finite but extreme restored rate can otherwise
        // leave phase outside its valid interval for an effectively unbounded
        // number of input samples.
        self.in_freq = sanitize_sample_rate(self.in_freq, 32_768.0);
        self.out_freq = sanitize_sample_rate(self.out_freq, 44_100.0);

        // A corrupted save state or a non-finite upstream sample must not
        // poison every subsequent interpolated output with NaN/Inf.
        let current_sample = [
            if s[0].is_finite() { s[0] } else { 0.0 },
            if s[1].is_finite() { s[1] } else { 0.0 },
        ];
        for channel in 0..2 {
            if !self.last_in_sample[channel].is_finite() {
                self.last_in_sample[channel] = 0.0;
            }
        }
        // Keep the phase accumulator in f64 while processing one input
        // interval. Repeated f32 additions can drift enough to emit an extra
        // output sample at exact integer rate ratios (for example 8 kHz to
        // 384 kHz), even though the persisted phase remains an f32.
        let phase_step = self.in_freq as f64 / self.out_freq as f64;
        // A malformed restored state or an invalid host rate must never turn
        // the resampling loop into a non-terminating loop.
        if !phase_step.is_finite() || phase_step <= 0.0 {
            self.phase = 0.0;
            self.last_in_sample = current_sample;
            return;
        }

        // After each input interval the residual phase is in [0, phase_step).
        // Reject finite-but-corrupt values too; checking only NaN/negative
        // values can suppress audio for an arbitrarily long time.
        let mut phase = self.phase as f64;
        if !phase.is_finite() || phase < 0.0 || phase >= phase_step {
            phase = 0.0;
        }
        while phase < 1.0 {
            let interpolation_phase = phase as f32;
            let left = cosine_interpolation(
                self.last_in_sample[0],
                current_sample[0],
                interpolation_phase,
            );
            let right = cosine_interpolation(
                self.last_in_sample[1],
                current_sample[1],
                interpolation_phase,
            );
            output.push([left, right]);
            phase += phase_step;
        }
        self.phase = (phase - 1.0) as f32;
        self.last_in_sample = current_sample;
    }
}

impl CosineResampler {
    pub fn new(in_freq: f32, out_freq: f32) -> CosineResampler {
        CosineResampler {
            last_in_sample: Default::default(),
            phase: 0.0,
            in_freq: sanitize_sample_rate(in_freq, 32_768.0),
            out_freq: sanitize_sample_rate(out_freq, 44_100.0),
        }
    }

    /// Update the emulated input rate at an audio-sample boundary.
    ///
    /// The residual interpolation phase belongs to the previous input clock.
    /// Restart it when SOUNDBIAS changes that clock, while retaining the last
    /// input sample so interpolation remains continuous across the boundary.
    pub fn set_input_rate(&mut self, in_freq: f32) -> bool {
        let previous_rate = sanitize_sample_rate(self.in_freq, 32_768.0);
        let next_rate = sanitize_sample_rate(in_freq, previous_rate);
        if next_rate == self.in_freq {
            return false;
        }

        self.in_freq = next_rate;
        self.phase = 0.0;
        true
    }

    /// Update the host output rate at an audio-sample boundary.
    ///
    /// The interpolation phase is restarted only when the effective rate
    /// changes. Keeping a phase measured against the old rate would otherwise
    /// cause a burst or a long gap after a device reconfiguration.
    pub fn set_output_rate(&mut self, out_freq: f32) -> bool {
        // A restored resampler may contain an invalid previous output rate.
        // Do not use that value as the fallback for an invalid host rate:
        // recover to the standard device rate before comparing or storing it.
        let previous_rate = sanitize_sample_rate(self.out_freq, 44_100.0);
        let next_rate = sanitize_sample_rate(out_freq, previous_rate);
        if next_rate == self.out_freq {
            return false;
        }

        self.out_freq = next_rate;
        self.phase = 0.0;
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

    #[test]
    fn cosine_interpolation_starts_at_previous_sample_and_ends_at_current_sample() {
        assert_eq!(cosine_interpolation(0.0, 1.0, 0.0), 0.0);
        assert_eq!(cosine_interpolation(0.0, 1.0, 0.5), 0.5);
        assert_eq!(cosine_interpolation(0.0, 1.0, 1.0), 1.0);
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
    fn serialized_resampler_preserves_phase_and_interpolation_history() {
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

        let mut original_output = Vec::new();
        let mut restored_output = Vec::new();
        for index in 137..512 {
            let sample = (index as f32 * 0.125).sin();
            let input = [sample, -sample];
            original.feed(&input, &mut original_output);
            restored.feed(&input, &mut restored_output);
        }

        assert_eq!(
            restored_output, original_output,
            "restoring a save state must preserve the exact resampling sequence",
        );
        assert_eq!(restored.phase, original.phase);
        assert_eq!(restored.last_in_sample, original.last_in_sample);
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
        // Invalid changes retain the last known-good output rate.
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
}
