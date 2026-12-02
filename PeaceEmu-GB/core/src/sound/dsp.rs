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
        let phase_step = self.in_freq / self.out_freq;
        // A malformed restored state or an invalid host rate must never turn
        // the resampling loop into a non-terminating loop.
        if !phase_step.is_finite() || phase_step <= 0.0 {
            self.phase = 0.0;
            self.last_in_sample = *s;
            return;
        }

        if !self.phase.is_finite() || self.phase < 0.0 {
            self.phase = 0.0;
        }
        while self.phase < 1.0 {
            let left = cosine_interpolation(self.last_in_sample[0], s[0], self.phase);
            let right = cosine_interpolation(self.last_in_sample[1], s[1], self.phase);
            output.push([left, right]);
            self.phase += phase_step;
        }
        self.phase -= 1.0;
        self.last_in_sample = *s;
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
    fn corrupted_frequency_state_cannot_stall_the_resampler() {
        let mut resampler = CosineResampler::new(32_768.0, 44_100.0);
        resampler.in_freq = 0.0;
        let mut output = Vec::new();

        resampler.feed(&[1.0, -1.0], &mut output);

        assert!(output.is_empty());
        assert_eq!(resampler.phase, 0.0);
        assert_eq!(resampler.last_in_sample, [1.0, -1.0]);
    }
}
