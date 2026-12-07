use bit::BitIndex;
use serde::{Deserialize, Serialize};

use super::dma::DmaController;
use super::iodev::consts::*;
use super::sched::*;

mod fifo;
use fifo::SoundFifo;
pub mod interface;
pub use interface::{AudioInterface, DynAudioInterface, StereoSample};

mod dsp;
use dsp::{CosineResampler, Resampler};

const DMG_RATIOS: [f32; 4] = [0.25, 0.5, 1.0, 0.0];
const DMA_TIMERS: [usize; 2] = [0, 1];
const DUTY_RATIOS: [f32; 4] = [0.125, 0.25, 0.5, 0.75];

#[inline]
fn square_duty_steps(duty: f32) -> usize {
    // Save states can contain arbitrary floats, but the hardware exposes only
    // four duty patterns. Fall back to the reset pattern instead of allowing
    // NaN, infinity, or an out-of-range value to create a non-hardware waveform.
    if duty == 0.125 {
        1
    } else if duty == 0.25 {
        2
    } else if duty == 0.5 {
        4
    } else if duty == 0.75 {
        6
    } else {
        1
    }
}
const PSG_FRAME_SEQUENCER_STEP_CYCLES: usize = 32_768;
const PSG_FRAME_SEQUENCER_STEPS: usize = 8;
const PSG_LENGTH_CLOCK_PERIOD: usize = PSG_FRAME_SEQUENCER_STEP_CYCLES * 2;
const PSG_SWEEP_FIRST_EDGE: usize = 2 * PSG_FRAME_SEQUENCER_STEP_CYCLES;
const PSG_ENVELOPE_FIRST_EDGE: usize = 7 * PSG_FRAME_SEQUENCER_STEP_CYCLES;

/// Return the next frame-sequencer step at the current CPU-cycle boundary.
#[inline]
fn next_frame_sequencer_step(cycles: usize) -> usize {
    (cycles / PSG_FRAME_SEQUENCER_STEP_CYCLES + 1) % PSG_FRAME_SEQUENCER_STEPS
}

/// Whether the next frame-sequencer step clocks length (steps 0, 2, 4 and 6).
#[inline]
fn length_enable_needs_extra_clock(cycles: usize) -> bool {
    next_frame_sequencer_step(cycles) & 1 != 0
}

#[inline]
fn clock_length_once(length: &mut f32) -> bool {
    advance_length_counter(length, 1);
    *length == 0.0
}

#[inline]
fn advance_length_counter(length: &mut f32, clock_edges: usize) {
    if clock_edges == 0 {
        return;
    }
    if !length.is_finite() || *length <= 0.0 {
        *length = 0.0;
        return;
    }

    // Length registers count 256 Hz sequencer edges, not elapsed audio samples.
    *length = (*length - clock_edges as f32 / 256.0).max(0.0);
}

/// Count sequencer edges crossed while advancing from an absolute cycle value.
/// Splitting whole and partial periods keeps the result correct when the global
/// cycle counter wraps at usize::MAX.
#[inline]
fn elapsed_clock_edges(previous_cycles: usize, elapsed_cycles: usize, period: usize) -> usize {
    let period = period.max(1);
    let whole_periods = elapsed_cycles / period;
    let partial_cycles = elapsed_cycles % period;
    let previous_phase = previous_cycles % period;
    let crossed_partial_edge =
        partial_cycles != 0 && previous_phase >= period - partial_cycles;
    whole_periods + usize::from(crossed_partial_edge)
}

/// Count edges for a sequencer clock whose first edge is phase-offset from
/// cycle zero. The APU frame sequencer clocks sweep on step 2 and envelopes on
/// step 7; treating both as zero-phase dividers produces the right average
/// frequency but the wrong hardware-visible edge timing.
#[inline]
fn elapsed_clock_edges_at_offset(
    previous_cycles: usize,
    elapsed_cycles: usize,
    period: usize,
    first_edge_offset: usize,
) -> usize {
    let period = period.max(1);
    let phase = previous_cycles % period;
    let offset = first_edge_offset % period;
    let phase_since_edge = if phase >= offset {
        phase - offset
    } else {
        period - (offset - phase)
    };
    elapsed_clock_edges(phase_since_edge, elapsed_cycles, period)
}

/// Count envelope/sweep edges that occur while a length-enabled channel is
/// still active. A batched sample interval can cross both an envelope edge
/// and the length-expiration edge; the earlier envelope edge must not be
/// discarded merely because the channel is inactive at the end of the batch.
#[inline]
fn elapsed_clock_edges_before_length_expiration(
    previous_cycles: usize,
    elapsed_cycles: usize,
    edge_period: usize,
    first_edge_offset: usize,
    length: f32,
) -> usize {
    if !length.is_finite() || length <= 0.0 {
        return 0;
    }

    let remaining_length_clocks = (length * 256.0).ceil() as usize;
    if remaining_length_clocks == 0 {
        return 0;
    }

    let length_period = PSG_LENGTH_CLOCK_PERIOD;
    let first_length_edge = length_period - previous_cycles % length_period;
    let expiration_delta = first_length_edge.saturating_add(
        remaining_length_clocks.saturating_sub(1).saturating_mul(length_period),
    );
    let active_elapsed = if expiration_delta <= elapsed_cycles {
        expiration_delta.saturating_sub(1)
    } else {
        elapsed_cycles
    };

    elapsed_clock_edges_at_offset(
        previous_cycles,
        active_elapsed,
        edge_period,
        first_edge_offset,
    )
}

#[inline]
fn advance_phase(previous_phase: usize, elapsed_cycles: usize, period: usize) -> usize {
    let period = period.max(1);
    let phase = previous_phase % period;
    let elapsed = elapsed_cycles % period;
    if elapsed != 0 && phase >= period - elapsed {
        phase - (period - elapsed)
    } else {
        phase + elapsed
    }
}

/// Advance the GBA noise-channel LFSR by one hardware clock.
#[inline]
fn next_noise_lfsr_state(state: u16, short: bool) -> u16 {
    let mut next = state >> 1;
    if state & 1 != 0 {
        next ^= if short { 0x0060 } else { 0x6000 };
    }
    next
}

/// Apply a linear LFSR transform represented by the transformed basis vectors.
#[inline]
fn apply_noise_lfsr_transform(transform: &[u16; 15], mut state: u16, width: usize) -> u16 {
    let mut result = 0;
    while state != 0 {
        let bit = state.trailing_zeros() as usize;
        if bit < width {
            result ^= transform[bit];
        }
        state &= state - 1;
    }
    result
}

/// Advance the noise LFSR in O(log clocks) using exponentiation over GF(2).
///
/// Large restored cycle deltas can cross millions of noise clocks. Iterating
/// every edge is unnecessary because the LFSR transition is linear and its
/// state width is at most 15 bits.
fn advance_noise_lfsr(mut state: u16, mut clocks: usize, short: bool) -> u16 {
    let width = if short { 7 } else { 15 };
    let mask = if short { 0x007f } else { 0x7fff };
    state &= mask;
    if state == 0 {
        state = if short { 0x0040 } else { 0x4000 };
    }

    let mut power = [0u16; 15];
    for (bit, value) in power.iter_mut().enumerate().take(width) {
        *value = next_noise_lfsr_state(1 << bit, short);
    }

    while clocks != 0 {
        if clocks & 1 != 0 {
            state = apply_noise_lfsr_transform(&power, state, width);
        }
        clocks >>= 1;
        if clocks == 0 {
            break;
        }

        let mut squared = [0u16; 15];
        for (bit, value) in squared.iter_mut().enumerate().take(width) {
            *value = apply_noise_lfsr_transform(&power, power[bit], width);
        }
        power = squared;
    }

    state & mask
}

/// Apply many envelope clocks in constant time. Envelope volume is bounded to
/// four bits, so iterating once per elapsed hardware edge is unnecessary and
/// can become pathological when restoring a malformed save state.
#[inline]
fn advance_envelope_volume(current: usize, increase: bool, steps: usize) -> usize {
    if increase {
        current.saturating_add(steps).min(15)
    } else {
        current.saturating_sub(steps)
    }
}

fn default_inactive_volume() -> usize {
    16
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct DmaSoundChannel {
    value: i8,
    volume_shift: i16,
    enable_right: bool,
    enable_left: bool,
    timer_select: usize,
    fifo: SoundFifo,
}

impl DmaSoundChannel {
    fn is_stereo_channel_enabled(&self, channel: usize) -> bool {
        match channel {
            0 => self.enable_left,
            1 => self.enable_right,
            _ => unreachable!(),
        }
    }
}

impl Default for DmaSoundChannel {
    fn default() -> DmaSoundChannel {
        DmaSoundChannel {
            volume_shift: 0,
            value: 0,
            enable_right: false,
            enable_left: false,
            timer_select: 0,
            fifo: SoundFifo::new(),
        }
    }
}

const REG_FIFO_A_L: u32 = REG_FIFO_A;
const REG_FIFO_A_H: u32 = REG_FIFO_A + 2;

const REG_FIFO_B_L: u32 = REG_FIFO_B;
const REG_FIFO_B_H: u32 = REG_FIFO_B + 2;

const REG_WAVE_RAM_END: u32 = REG_WAVE_RAM + 14;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SoundController {
    cycles: usize, // cycles count when we last provided a new sample.

    mse: bool,

    left_volume: usize,
    left_sqr1: bool,
    left_sqr2: bool,
    left_wave: bool,
    left_noise: bool,

    right_volume: usize,
    right_sqr1: bool,
    right_sqr2: bool,
    right_wave: bool,
    right_noise: bool,

    dmg_volume_ratio: f32,

    sqr1_rate: usize,
    #[serde(default)]
    sqr1_length_reg: usize,
    #[serde(default)]
    sqr1_phase_cycles: usize,
    #[serde(default)]
    sqr1_sweep_time: usize,
    #[serde(default)]
    sqr1_sweep_negate: bool,
    #[serde(default)]
    sqr1_sweep_shift: usize,
    #[serde(default)]
    sqr1_sweep_shadow: usize,
    #[serde(default)]
    sqr1_sweep_cycles: usize,
    #[serde(default)]
    sqr1_sweep_enabled: bool,
    #[serde(default)]
    sqr1_sweep_negate_used: bool,
    #[serde(default)]
    sqr2_rate: usize,
    #[serde(default)]
    sqr2_length_reg: usize,
    #[serde(default)]
    sqr2_phase_cycles: usize, 
    #[serde(default)]
    sqr2_timed: bool,
    #[serde(default)]
    sqr2_length: f32,
    #[serde(default)]
    sqr2_duty: f32,
    #[serde(default)]
    sqr2_step_time: usize,
    #[serde(default)]
    sqr2_step_increase: bool,
    #[serde(default)]
    sqr2_initial_vol: usize,
    #[serde(default = "default_inactive_volume")]
    sqr2_cur_vol: usize,
    sqr1_timed: bool,
    sqr1_length: f32,
    sqr1_duty: f32,
    sqr1_step_time: usize,
    sqr1_step_increase: bool,
    sqr1_initial_vol: usize,
    sqr1_cur_vol: usize,

    #[serde(default)]
    wave_ram: [u8; 32],
    #[serde(default)]
    wave_bank: usize,
    #[serde(default)]
    wave_dimension_64: bool,
    #[serde(default)]
    wave_enabled: bool,
    #[serde(default)]
    wave_active: bool,
    #[serde(default)]
    wave_rate: usize,
    #[serde(default)]
    wave_phase_cycles: usize,
    #[serde(default)]
    wave_timed: bool,
    #[serde(default)]
    wave_length_reg: usize,
    #[serde(default)]
    wave_length: f32,
    #[serde(default)]
    wave_volume: usize,
    #[serde(default)]
    wave_force_volume: bool,

    #[serde(default)]
    noise_active: bool,
    #[serde(default)]
    noise_divisor: usize,
    #[serde(default)]
    noise_shift: usize,
    #[serde(default)]
    noise_short: bool,
    #[serde(default)]
    noise_phase_cycles: usize,
    #[serde(default)]
    noise_lfsr: u16,
    #[serde(default)]
    noise_output_high: bool,
    #[serde(default)]
    noise_timed: bool,
    #[serde(default)]
    noise_length_reg: usize,
    #[serde(default)]
    noise_length: f32,
    #[serde(default)]
    noise_step_time: usize,
    #[serde(default)]
    noise_step_increase: bool,
    #[serde(default)]
    noise_initial_vol: usize,
    #[serde(default = "default_inactive_volume")]
    noise_cur_vol: usize,

    sound_bias: u16,

    sample_rate: f32,
    cycles_per_sample: usize,

    dma_sound: [DmaSoundChannel; 2],

    resampler: CosineResampler,
    output_buffer: Vec<StereoSample<f32>>,
}

impl SoundController {
    pub fn new(sched: &mut Scheduler, audio_device_sample_rate: f32) -> SoundController {
        let resampler = CosineResampler::new(32768_f32, audio_device_sample_rate);
        let cycles_per_sample = 512;
        sched.schedule((EventType::Apu(ApuEvent::Sample), cycles_per_sample));
        SoundController {
            cycles_per_sample,
            cycles: 0,
            mse: false,
            left_volume: 0,
            left_sqr1: false,
            left_sqr2: false,
            left_wave: false,
            left_noise: false,
            right_volume: 0,
            right_sqr1: false,
            right_sqr2: false,
            right_wave: false,
            right_noise: false,
            dmg_volume_ratio: DMG_RATIOS[0],
            sqr1_rate: 0,
            sqr1_length_reg: 0,
            sqr1_phase_cycles: 0,
            sqr1_sweep_time: 0,
            sqr1_sweep_negate: false,
            sqr1_sweep_shift: 0,
            sqr1_sweep_shadow: 0,
            sqr1_sweep_cycles: 0,
            sqr1_sweep_enabled: false,
            sqr1_sweep_negate_used: false,
            sqr2_rate: 0,
            sqr2_length_reg: 0,
            sqr2_phase_cycles: 0,
            sqr2_timed: false,
            sqr2_length: 0.0,
            sqr2_duty: DUTY_RATIOS[0],
            sqr2_step_time: 0,
            sqr2_step_increase: false,
            sqr2_initial_vol: 0,
            sqr2_cur_vol: 16,
            sqr1_timed: false,
            sqr1_length: 0.0,
            sqr1_duty: DUTY_RATIOS[0],
            sqr1_step_time: 0,
            sqr1_step_increase: false,
            sqr1_initial_vol: 0,
            sqr1_cur_vol: 16,
            wave_ram: [0; 32],
            wave_bank: 0,
            wave_dimension_64: false,
            wave_enabled: false,
            wave_active: false,
            wave_rate: 0,
            wave_phase_cycles: 0,
            wave_timed: false,
            wave_length_reg: 0,
            wave_length: 0.0,
            wave_volume: 0,
            wave_force_volume: false,
            noise_active: false,
            noise_divisor: 0,
            noise_shift: 0,
            noise_short: false,
            noise_phase_cycles: 0,
            noise_lfsr: 0x4000,
            noise_output_high: false,
            noise_timed: false,
            noise_length_reg: 0,
            noise_length: 0.0,
            noise_step_time: 0,
            noise_step_increase: false,
            noise_initial_vol: 0,
            noise_cur_vol: 16,
            sound_bias: 0x200,
            sample_rate: 32_768f32,
            dma_sound: [Default::default(), Default::default()],

            resampler,
            output_buffer: Vec::with_capacity(1024),
        }
    }

    #[cfg(test)]
    pub(crate) fn emulated_cycles_for_test(&self) -> usize {
        self.cycles
    }

    pub fn sample_period(&self) -> usize {
        self.cycles_per_sample
    }

    pub fn handle_read(&self, io_addr: u32) -> u16 {
        // println!(
        //     "Read {} ({:08x}) = {:04x}",
        //     io_reg_string(io_addr),
        //     io_addr,
        //     value
        // );
        match io_addr {
            REG_SOUNDCNT_X => {
                cbit(7, self.mse)
                    | cbit(0, self.sqr1_cur_vol <= 15)
                    | cbit(1, self.sqr2_cur_vol <= 15)
                    | cbit(2, self.wave_active)
                    | cbit(3, self.noise_active)
            },
            REG_SOUND1CNT_L => {
                self.sqr1_sweep_shift as u16
                    | cbit(3, self.sqr1_sweep_negate)
                    | ((self.sqr1_sweep_time as u16) << 4)
            },
            REG_SOUND1CNT_H => {
                ((DUTY_RATIOS
                    .iter()
                    .position(|&duty| duty == self.sqr1_duty)
                    .unwrap_or(0) as u16)
                    << 6)
                    | ((self.sqr1_step_time as u16) << 8)
                    | cbit(11, self.sqr1_step_increase)
                    | ((self.sqr1_initial_vol as u16) << 12)
            },
            REG_SOUND1CNT_X => cbit(14, self.sqr1_timed),
            REG_SOUND2CNT_L => {
                ((DUTY_RATIOS
                    .iter()
                    .position(|&duty| duty == self.sqr2_duty)
                    .unwrap_or(0) as u16)
                    << 6)
                    | ((self.sqr2_step_time as u16) << 8)
                    | cbit(11, self.sqr2_step_increase)
                    | ((self.sqr2_initial_vol as u16) << 12)
            },
            REG_SOUND2CNT_H => cbit(14, self.sqr2_timed),
            REG_SOUND3CNT_L => {
                cbit(7, self.wave_enabled)
                    | cbit(6, self.wave_bank != 0)
                    | cbit(5, self.wave_dimension_64)
            },
            REG_SOUND3CNT_H => {
                ((self.wave_volume as u16) << 13) | cbit(15, self.wave_force_volume)
            },
            REG_SOUND3CNT_X => cbit(14, self.wave_timed),
            REG_SOUND4CNT_L => {
                ((self.noise_step_time as u16) << 8)
                    | cbit(11, self.noise_step_increase)
                    | ((self.noise_initial_vol as u16) << 12)
            },
            REG_SOUND4CNT_H => {
                self.noise_divisor as u16
                    | cbit(3, self.noise_short)
                    | ((self.noise_shift as u16) << 4)
                    | cbit(14, self.noise_timed)
            },
            REG_WAVE_RAM..=REG_WAVE_RAM_END => {
                let offset = (io_addr - REG_WAVE_RAM) as usize;
                let start = ((self.wave_bank & 1) ^ 1) * 16 + offset;
                u16::from_le_bytes([self.wave_ram[start], self.wave_ram[start + 1]])
            },
            REG_SOUNDCNT_L => {
                (self.left_volume & 7) as u16
                    | ((self.right_volume & 7) as u16) << 4
                    | cbit(8, self.left_sqr1)
                    | cbit(9, self.left_sqr2)
                    | cbit(10, self.left_wave)
                    | cbit(11, self.left_noise)
                    | cbit(12, self.right_sqr1)
                    | cbit(13, self.right_sqr2)
                    | cbit(14, self.right_wave)
                    | cbit(15, self.right_noise)
            },

            REG_SOUNDCNT_H => {
                DMG_RATIOS
                    .iter()
                    .position(|&f| f == self.dmg_volume_ratio)
                    .unwrap_or(0) as u16
                    | cbit(2, self.dma_sound[0].volume_shift == 1)
                    | cbit(3, self.dma_sound[1].volume_shift == 1)
                    | cbit(8, self.dma_sound[0].enable_right)
                    | cbit(9, self.dma_sound[0].enable_left)
                    | cbit(10, self.dma_sound[0].timer_select & 1 != 0)
                    | cbit(12, self.dma_sound[1].enable_right)
                    | cbit(13, self.dma_sound[1].enable_left)
                    | cbit(14, self.dma_sound[1].timer_select & 1 != 0)
            },

            REG_SOUNDBIAS => self.sound_bias,

            _ => {
                // println!(
                //     "Unimplemented read from {:x} {}",
                //     io_addr,
                //     io_reg_string(io_addr)
                // );
                0
            }
        }
    }

    pub fn handle_write(&mut self, io_addr: u32, value: u16) {
        if io_addr == REG_SOUNDCNT_X {
            if value & bit(7) != 0 {
                if !self.mse {
                    info!("MSE enabled!");
                    self.mse = true;
                }
            } else if self.mse {
                info!("MSE disabled; resetting sound channels and FIFOs");
                self.mse = false;
                self.left_volume = 0;
                self.left_sqr1 = false;
                self.left_sqr2 = false;
                self.left_wave = false;
                self.left_noise = false;
                self.right_volume = 0;
                self.right_sqr1 = false;
                self.right_sqr2 = false;
                self.right_wave = false;
                self.right_noise = false;
                self.dmg_volume_ratio = DMG_RATIOS[0];
                self.cycles = 0;
                self.sqr1_rate = 0;
                self.sqr1_length_reg = 0;
                self.sqr1_phase_cycles = 0;
                self.sqr1_sweep_time = 0;
                self.sqr1_sweep_negate = false;
                self.sqr1_sweep_shift = 0;
                self.sqr1_sweep_shadow = 0;
                self.sqr1_sweep_cycles = 0;
                self.sqr1_sweep_enabled = false;
                self.sqr1_sweep_negate_used = false;
                self.sqr2_rate = 0;
                self.sqr2_length_reg = 0;
                self.sqr2_phase_cycles = 0;
                self.sqr2_timed = false;
                self.sqr2_length = 0.0;
                self.sqr2_duty = DUTY_RATIOS[0];
                self.sqr2_step_time = 0;
                self.sqr2_step_increase = false;
                self.sqr2_initial_vol = 0;
                self.sqr2_cur_vol = 16;
                self.sqr1_timed = false;
                self.sqr1_length = 0.0;
                self.sqr1_duty = DUTY_RATIOS[0];
                self.sqr1_step_time = 0;
                self.sqr1_step_increase = false;
                self.sqr1_initial_vol = 0;
                self.sqr1_cur_vol = 16;
                self.wave_enabled = false;
                self.wave_active = false;
                self.wave_bank = 0;
                self.wave_dimension_64 = false;
                self.wave_rate = 0;
                self.wave_phase_cycles = 0;
                self.wave_timed = false;
                self.wave_length_reg = 0;
                self.wave_length = 0.0;
                self.wave_volume = 0;
                self.wave_force_volume = false;
                self.noise_active = false;
                self.noise_divisor = 0;
                self.noise_shift = 0;
                self.noise_short = false;
                self.noise_phase_cycles = 0;
                self.noise_lfsr = 0x4000;
                self.noise_output_high = false;
                self.noise_timed = false;
                self.noise_length_reg = 0;
                self.noise_length = 0.0;
                self.noise_step_time = 0;
                self.noise_step_increase = false;
                self.noise_initial_vol = 0;
                self.noise_cur_vol = 16;
                self.dma_sound = [Default::default(), Default::default()];
            }

            // Other fields of this register are read-only.
            return;
        }

        // Sound channel and mixer registers are powered down while master
        // sound is disabled. SOUNDBIAS is independent of the master switch.
        if !self.mse && io_addr != REG_SOUNDBIAS {
            return;
        }

        match io_addr {
            REG_SOUNDCNT_L => {
                self.left_volume = value.bit_range(0..3) as usize;
                self.right_volume = value.bit_range(4..7) as usize;
                self.left_sqr1 = value.bit(8);
                self.left_sqr2 = value.bit(9);
                self.left_wave = value.bit(10);
                self.left_noise = value.bit(11);
                self.right_sqr1 = value.bit(12);
                self.right_sqr2 = value.bit(13);
                self.right_wave = value.bit(14);
                self.right_noise = value.bit(15);
            }

            REG_SOUNDCNT_H => {
                self.dmg_volume_ratio = DMG_RATIOS[value.bit_range(0..2) as usize];
                self.dma_sound[0].volume_shift = value.bit(2) as i16;
                self.dma_sound[1].volume_shift = value.bit(3) as i16;
                self.dma_sound[0].enable_right = value.bit(8);
                self.dma_sound[0].enable_left = value.bit(9);
                self.dma_sound[0].timer_select = DMA_TIMERS[value.bit(10) as usize];
                self.dma_sound[1].enable_right = value.bit(12);
                self.dma_sound[1].enable_left = value.bit(13);
                self.dma_sound[1].timer_select = DMA_TIMERS[value.bit(14) as usize];

                if value.bit(11) {
                    self.dma_sound[0].fifo.reset();
                }
                if value.bit(15) {
                    self.dma_sound[1].fifo.reset();
                }
            }

            REG_SOUND1CNT_L => {
                let negate = value.bit(3);
                if self.sqr1_sweep_negate_used && self.sqr1_sweep_negate && !negate {
                    self.sqr1_cur_vol = 16;
                }
                self.sqr1_sweep_shift = value.bit_range(0..3) as usize;
                self.sqr1_sweep_negate = negate;
                self.sqr1_sweep_time = value.bit_range(4..7) as usize;
                self.sqr1_sweep_enabled =
                    self.sqr1_sweep_time != 0;
            }

            REG_SOUND1CNT_H => {
                self.sqr1_length_reg = value.bit_range(0..6) as usize;
                self.sqr1_length = (64 - self.sqr1_length_reg) as f32 / 256.0;
                self.sqr1_duty = DUTY_RATIOS[value.bit_range(6..8) as usize];
                self.sqr1_step_time = value.bit_range(8..11) as usize;
                self.sqr1_step_increase = value.bit(11);
                self.sqr1_initial_vol = value.bit_range(12..16) as usize;
            }

            REG_SOUND1CNT_X => {
                self.sqr1_rate = value.bit_range(0..11) as usize;
                let length_enable_edge = !self.sqr1_timed && value.bit(14);
                self.sqr1_timed = value.bit(14);
                let mut length_reloaded = false;
                if value.bit(15) {
                    self.sqr1_phase_cycles = 0;
                    self.sqr1_sweep_shadow = self.sqr1_rate;
                    let sweep_period = self.sqr1_sweep_time.saturating_mul(131_072).max(1);
                    self.sqr1_sweep_cycles = self.cycles % sweep_period;
                    self.sqr1_sweep_negate_used = false;
                    self.sqr1_sweep_enabled = self.sqr1_sweep_time != 0;
                    self.sqr1_cur_vol = self.sqr1_initial_vol;
                    if self.sqr1_sweep_enabled
                        && self.sqr1_sweep_shift != 0
                        && self.calculate_sweep_frequency(self.sqr1_sweep_shadow).is_none()
                    {
                        self.sqr1_cur_vol = 16;
                    }
                    if self.sqr1_length <= 0.0 {
                        self.sqr1_length = (64 - self.sqr1_length_reg) as f32 / 256.0;
                        length_reloaded = true;
                    }
                }
                if self.sqr1_timed && (length_enable_edge || length_reloaded)
                    && length_enable_needs_extra_clock(self.cycles)
                {
                    if clock_length_once(&mut self.sqr1_length) {
                        self.sqr1_cur_vol = 16;
                    }
                }
            }

            REG_SOUND2CNT_L => {
                self.sqr2_length_reg = value.bit_range(0..6) as usize;
                self.sqr2_length = (64 - self.sqr2_length_reg) as f32 / 256.0;
                self.sqr2_duty = DUTY_RATIOS[value.bit_range(6..8) as usize];
                self.sqr2_step_time = value.bit_range(8..11) as usize;
                self.sqr2_step_increase = value.bit(11);
                self.sqr2_initial_vol = value.bit_range(12..16) as usize;
            }

            REG_SOUND2CNT_H => {
                self.sqr2_rate = value.bit_range(0..11) as usize;
                let length_enable_edge = !self.sqr2_timed && value.bit(14);
                self.sqr2_timed = value.bit(14);
                let mut length_reloaded = false;
                if value.bit(15) {
                    self.sqr2_phase_cycles = 0;
                    self.sqr2_cur_vol = self.sqr2_initial_vol;
                    if self.sqr2_length <= 0.0 {
                        self.sqr2_length = (64 - self.sqr2_length_reg) as f32 / 256.0;
                        length_reloaded = true;
                    }
                }
                if self.sqr2_timed && length_enable_needs_extra_clock(self.cycles)
                    && (length_enable_edge || length_reloaded)
                {
                    if clock_length_once(&mut self.sqr2_length) {
                        self.sqr2_cur_vol = 16;
                    }
                }
            }

            REG_SOUND3CNT_L => {
                self.wave_enabled = value.bit(7);
                self.wave_bank = value.bit(6) as usize;
                self.wave_dimension_64 = value.bit(5);
                if !self.wave_enabled {
                    self.wave_active = false;
                    self.wave_phase_cycles = 0;
                }
            }

            REG_SOUND3CNT_H => {
                self.wave_length_reg = value.bit_range(0..8) as usize;
                self.wave_length = (256 - self.wave_length_reg) as f32 / 256.0;
                self.wave_volume = value.bit_range(13..15) as usize;
                self.wave_force_volume = value.bit(15);
            }

            REG_SOUND3CNT_X => {
                self.wave_rate = value.bit_range(0..11) as usize;
                let length_enable_edge = !self.wave_timed && value.bit(14);
                self.wave_timed = value.bit(14);
                let mut length_reloaded = false;
                if value.bit(15) {
                    self.wave_phase_cycles = 0;
                    self.wave_active = self.wave_enabled;
                    if self.wave_length <= 0.0 {
                        self.wave_length = (256 - self.wave_length_reg) as f32 / 256.0;
                        length_reloaded = true;
                    }
                }
                if self.wave_timed && length_enable_needs_extra_clock(self.cycles)
                    && (length_enable_edge || length_reloaded)
                {
                    if clock_length_once(&mut self.wave_length) {
                        self.wave_active = false;
                    }
                }
            }

            REG_SOUND4CNT_L => {
                self.noise_length_reg = value.bit_range(0..6) as usize;
                self.noise_length = (64 - self.noise_length_reg) as f32 / 256.0;
                self.noise_step_time = value.bit_range(8..11) as usize;
                self.noise_step_increase = value.bit(11);
                self.noise_initial_vol = value.bit_range(12..16) as usize;
            }

            REG_SOUND4CNT_H => {
                self.noise_divisor = value.bit_range(0..3) as usize;
                self.noise_short = value.bit(3);
                self.noise_shift = value.bit_range(4..8) as usize;
                let length_enable_edge = !self.noise_timed && value.bit(14);
                self.noise_timed = value.bit(14);
                let mut length_reloaded = false;
                if value.bit(15) {
                    self.noise_phase_cycles = 0;
                    self.noise_lfsr = if self.noise_short { 0x40 } else { 0x4000 };
                    self.noise_output_high = false;
                    self.noise_cur_vol = self.noise_initial_vol;
                    self.noise_active = true;
                    if self.noise_length <= 0.0 {
                        self.noise_length = (64 - self.noise_length_reg) as f32 / 256.0;
                        length_reloaded = true;
                    }
                }
                if self.noise_timed && length_enable_needs_extra_clock(self.cycles)
                    && (length_enable_edge || length_reloaded)
                {
                    if clock_length_once(&mut self.noise_length) {
                        self.noise_active = false;
                    }
                }
            }

            REG_WAVE_RAM..=REG_WAVE_RAM_END => {
                let offset = (io_addr - REG_WAVE_RAM) as usize;
                let start = ((self.wave_bank & 1) ^ 1) * 16 + offset;
                self.wave_ram[start..start + 2].copy_from_slice(&value.to_le_bytes());
            }

            REG_FIFO_A_L | REG_FIFO_A_H => {
                self.write_fifo(0, value as u8 as i8);
                self.write_fifo(0, (value >> 8) as u8 as i8);
            }

            REG_FIFO_B_L | REG_FIFO_B_H => {
                self.write_fifo(1, value as u8 as i8);
                self.write_fifo(1, (value >> 8) as u8 as i8);
            }

            REG_SOUNDBIAS => {
                self.sound_bias = value & 0xc3fe;
                let resolution = self.sound_bias.bit_range(14..16) as usize;
                self.sample_rate = (32768 << resolution) as f32;
                if self.sample_rate != self.resampler.in_freq {
                    self.resampler.set_input_rate(self.sample_rate);
                }
                self.cycles_per_sample = 512 >> resolution;
                info!("bias - setting sample frequency to {}hz", self.sample_rate);
                // IoDevices reschedules the pending sample event when this period changes.
            }

            _ => {}
        }
    }

    /// Generate one sample for the implemented channel-1 square oscillator.
    /// The hardware timer advances through eight duty steps at 16 CPU cycles
    /// per (2048 - frequency) unit.
    fn square1_sample(&self) -> i16 {
        if !self.mse || self.sqr1_cur_vol > 15 || self.sqr1_rate >= 2048 {
            return 0;
        }

        let step_period = (2048 - self.sqr1_rate) * 16;
        let phase = (self.sqr1_phase_cycles / step_period) % 8;
        let duty_steps = square_duty_steps(self.sqr1_duty);
        let amplitude = self.sqr1_cur_vol as i16 * 16;

        if phase < duty_steps {
            amplitude
        } else {
            -amplitude
        }
    }

    fn noise_period(&self) -> usize {
        // NR43 stores a three-bit divisor and a four-bit clock shift. Save
        // states are untrusted input, so constrain both fields to their
        // hardware widths before multiplying or shifting.
        let divisor = self.noise_divisor.min(7);
        let shift = self.noise_shift.min(15);
        let base_period = if divisor == 0 { 32 } else { 64 * divisor };
        base_period << shift
    }

    fn normalize_noise_lfsr(&mut self) {
        // A maximal-length LFSR must never enter the all-zero state. A corrupt
        // or legacy save state can contain zero (or bits outside the selected
        // 7/15-bit register), which would otherwise produce permanent silence.
        let mask = if self.noise_short { 0x007f } else { 0x7fff };
        self.noise_lfsr &= mask;
        if self.noise_lfsr == 0 {
            self.noise_lfsr = if self.noise_short { 0x0040 } else { 0x4000 };
        }
    }

    fn clock_noise(&mut self) {
        self.normalize_noise_lfsr();
        self.noise_output_high = self.noise_lfsr & 1 != 0;
        self.noise_lfsr = next_noise_lfsr_state(self.noise_lfsr, self.noise_short);
    }

    fn noise_sample(&self) -> i16 {
        if !self.mse || !self.noise_active || self.noise_cur_vol == 0 || self.noise_cur_vol > 15 {
            return 0;
        }

        let amplitude = self.noise_cur_vol as i16 * 16;
        if self.noise_output_high {
            amplitude
        } else {
            -amplitude
        }
    }

    fn wave3_sample(&self) -> i16 {
        if !self.mse
            || !self.wave_active
            || (self.wave_volume == 0 && !self.wave_force_volume)
            || self.wave_rate >= 2048
        {
            return 0;
        }

        let step_period = (2048 - self.wave_rate) * 8;
        let sample_count = if self.wave_dimension_64 { 64 } else { 32 };
        let sample_index = (self.wave_phase_cycles / step_period) % sample_count;
        // The bank selector is one hardware bit; constrain restored state
        // before it participates in wave-RAM indexing.
        let active_bank = self.wave_bank & 1;
        let (bank, index) = if self.wave_dimension_64 {
            (active_bank ^ (sample_index / 32), sample_index % 32)
        } else {
            (active_bank, sample_index)
        };
        let packed = self.wave_ram[bank * 16 + index / 2];
        let nibble = if index & 1 == 0 {
            packed >> 4
        } else {
            packed & 0x0f
        };
        let level = if self.wave_force_volume {
            0.75
        } else {
            match self.wave_volume {
                1 => 1.0,
                2 => 0.5,
                3 => 0.25,
                _ => 0.0,
            }
        };

        (((nibble as i16 - 8) * 16) as f32 * level).round() as i16
    }

    fn square2_sample(&self) -> i16 {
        if !self.mse || self.sqr2_cur_vol > 15 || self.sqr2_rate >= 2048 {
            return 0;
        }

        let step_period = (2048 - self.sqr2_rate) * 16;
        let phase = (self.sqr2_phase_cycles / step_period) % 8;
        let duty_steps = square_duty_steps(self.sqr2_duty);
        let amplitude = self.sqr2_cur_vol as i16 * 16;

        if phase < duty_steps {
            amplitude
        } else {
            -amplitude
        }
    }

    fn calculate_sweep_frequency(&mut self, frequency: usize) -> Option<usize> {
        // NR10 exposes a three-bit shift field. Save states are untrusted input:
        // shifting by a corrupted usize value can panic on supported targets.
        let shift = self.sqr1_sweep_shift.min(7);
        let delta = frequency >> shift;
        let next = if self.sqr1_sweep_negate {
            self.sqr1_sweep_negate_used = true;
            frequency.saturating_sub(delta)
        } else {
            frequency.saturating_add(delta)
        };

        (next <= 2047).then_some(next)
    }

    fn clock_square1_sweep(&mut self) {
        if self.sqr1_sweep_shift == 0 || self.sqr1_cur_vol > 15 {
            return;
        }

        let Some(next_frequency) =
            self.calculate_sweep_frequency(self.sqr1_sweep_shadow)
        else {
            self.sqr1_cur_vol = 16;
            return;
        };

        self.sqr1_sweep_shadow = next_frequency;
        self.sqr1_rate = next_frequency;

        // Hardware performs a second overflow check after updating the shadow
        // frequency, even though the second result is not committed.
        if self.calculate_sweep_frequency(next_frequency).is_none() {
            self.sqr1_cur_vol = 16;
        }
    }

    /// Advance PSG oscillator phases, length counters, and envelopes by one output sample.
    fn advance_channels(&mut self) {
        self.advance_channels_by(self.cycles_per_sample);
    }

    /// Synchronize PSG channel state by an exact number of emulated CPU cycles.
    /// This is also used before mid-sample MMIO writes so register changes do
    /// not retroactively affect time that elapsed before the write.
    pub(crate) fn advance_channels_by(&mut self, elapsed_cycles: usize) {
        if elapsed_cycles == 0 {
            return;
        }
        if !self.mse {
            self.cycles = 0;
            self.sqr1_phase_cycles = 0;
            self.sqr2_phase_cycles = 0;
            return;
        }

        let previous_cycles = self.cycles;
        self.cycles = self.cycles.wrapping_add(elapsed_cycles);
        let length_clock_edges =
            elapsed_clock_edges(previous_cycles, elapsed_cycles, PSG_LENGTH_CLOCK_PERIOD);
        let noise_envelope_edges = if self.noise_active && self.noise_step_time != 0 {
            let period = self.noise_step_time.saturating_mul(262_144).max(1);
            if self.noise_timed {
                elapsed_clock_edges_before_length_expiration(
                    previous_cycles, elapsed_cycles, period, PSG_ENVELOPE_FIRST_EDGE,
                    self.noise_length,
                )
            } else {
                elapsed_clock_edges_at_offset(
                    previous_cycles, elapsed_cycles, period, PSG_ENVELOPE_FIRST_EDGE,
                )
            }
        } else {
            0
        };
        let sqr1_sweep_edges = if self.sqr1_sweep_enabled
            && self.sqr1_sweep_time != 0
            && self.sqr1_cur_vol <= 15
            && (!self.sqr1_timed || self.sqr1_length > 0.0)
        {
            let period = self.sqr1_sweep_time.saturating_mul(131_072).max(1);
            if self.sqr1_timed {
                elapsed_clock_edges_before_length_expiration(
                    previous_cycles, elapsed_cycles, period, PSG_SWEEP_FIRST_EDGE,
                    self.sqr1_length,
                )
            } else {
                elapsed_clock_edges_at_offset(
                    previous_cycles, elapsed_cycles, period, PSG_SWEEP_FIRST_EDGE,
                )
            }
        } else {
            0
        };
        let sqr1_envelope_edges = if self.sqr1_step_time != 0
            && self.sqr1_cur_vol <= 15
            && (!self.sqr1_timed || self.sqr1_length > 0.0)
        {
            let period = self.sqr1_step_time.saturating_mul(262_144).max(1);
            if self.sqr1_timed {
                elapsed_clock_edges_before_length_expiration(
                    previous_cycles, elapsed_cycles, period, PSG_ENVELOPE_FIRST_EDGE,
                    self.sqr1_length,
                )
            } else {
                elapsed_clock_edges_at_offset(
                    previous_cycles, elapsed_cycles, period, PSG_ENVELOPE_FIRST_EDGE,
                )
            }
        } else {
            0
        };
        let sqr2_envelope_edges = if self.sqr2_step_time != 0
            && self.sqr2_cur_vol <= 15
            && (!self.sqr2_timed || self.sqr2_length > 0.0)
        {
            let period = self.sqr2_step_time.saturating_mul(262_144).max(1);
            if self.sqr2_timed {
                elapsed_clock_edges_before_length_expiration(
                    previous_cycles, elapsed_cycles, period, PSG_ENVELOPE_FIRST_EDGE,
                    self.sqr2_length,
                )
            } else {
                elapsed_clock_edges_at_offset(
                    previous_cycles, elapsed_cycles, period, PSG_ENVELOPE_FIRST_EDGE,
                )
            }
        } else {
            0
        };
        self.sqr1_phase_cycles = self.sqr1_phase_cycles.wrapping_add(elapsed_cycles);
        self.sqr2_phase_cycles = self.sqr2_phase_cycles.wrapping_add(elapsed_cycles);
        if self.wave_active {
            self.wave_phase_cycles = self.wave_phase_cycles.wrapping_add(elapsed_cycles);
            if self.wave_timed {
                advance_length_counter(&mut self.wave_length, length_clock_edges);
                if self.wave_length <= 0.0 {
                    self.wave_length = 0.0;
                    self.wave_active = false;
                }
            }
        }

        if self.noise_active {
            // Recover invalid restored state even when this sample does not
            // cross an LFSR clock edge.
            self.normalize_noise_lfsr();
            let period = self.noise_period().max(1);
            let elapsed_steps =
                elapsed_clock_edges(self.noise_phase_cycles, elapsed_cycles, period);
            self.noise_phase_cycles =
                advance_phase(self.noise_phase_cycles, elapsed_cycles, period);

            // The maximal non-zero LFSR periods are 2^15-1 and 2^7-1.
            // Reducing the number of clocks first keeps malformed restored
            // phase values from turning one audio sample into unbounded work.
            let lfsr_period = if self.noise_short { 127 } else { 32_767 };
            let lfsr_remainder = elapsed_steps % lfsr_period;
            // A whole LFSR period returns to the same register state, but it
            // still changes the output bit to the bit emitted by its last edge.
            let lfsr_steps = if elapsed_steps != 0 && lfsr_remainder == 0 {
                lfsr_period
            } else {
                lfsr_remainder
            };
            if lfsr_steps != 0 {
                // Preserve the output bit from the final transition while
                // jumping over all preceding transitions logarithmically.
                let state_before_last = advance_noise_lfsr(
                    self.noise_lfsr,
                    lfsr_steps - 1,
                    self.noise_short,
                );
                self.noise_lfsr = state_before_last;
                self.clock_noise();
            }

            // Apply envelope edges that occurred before the length counter
            // expired. The edge count is clipped to the channel's active
            // interval above, so this must happen before clearing noise_active.
            if noise_envelope_edges != 0 {
                self.noise_cur_vol = advance_envelope_volume(
                    self.noise_cur_vol,
                    self.noise_step_increase,
                    noise_envelope_edges,
                );
            }

            if self.noise_timed {
                advance_length_counter(&mut self.noise_length, length_clock_edges);
                if self.noise_length <= 0.0 {
                    self.noise_length = 0.0;
                    self.noise_active = false;
                }
            }
        }

        if self.sqr1_sweep_enabled && self.sqr1_sweep_time != 0 && self.sqr1_cur_vol <= 15 {
            let sweep_period = self.sqr1_sweep_time.saturating_mul(131_072).max(1);
            // Sweep is one divider of the shared APU frame-sequencer clock.
            // It must not restart its phase when channel 1 is triggered.
            self.sqr1_sweep_cycles =
                advance_phase(previous_cycles, elapsed_cycles, sweep_period);
            for _ in 0..sqr1_sweep_edges {
                let previous = (self.sqr1_sweep_shadow, self.sqr1_rate);
                self.clock_square1_sweep();
                if self.sqr1_cur_vol > 15
                    || previous == (self.sqr1_sweep_shadow, self.sqr1_rate)
                {
                    break;
                }
            }
        }

        // Envelope edges are counted only while each channel is active.
        // Apply those earlier edges before a later length edge can disable it.
        if self.sqr1_cur_vol <= 15 && sqr1_envelope_edges != 0 {
            self.sqr1_cur_vol = advance_envelope_volume(
                self.sqr1_cur_vol,
                self.sqr1_step_increase,
                sqr1_envelope_edges,
            );
        }
        // The length divider continues running after sweep overflow disables
        // channel 1. Keeping it independent from channel activity makes a large
        // synchronization batch produce the same counter state as many small
        // batches, and matches the hardware's shared frame-sequencer clock.
        if self.sqr1_timed {
            advance_length_counter(&mut self.sqr1_length, length_clock_edges);
            if self.sqr1_length <= 0.0 {
                self.sqr1_length = 0.0;
                self.sqr1_cur_vol = 16;
            }
        }

        if self.sqr2_cur_vol <= 15 && sqr2_envelope_edges != 0 {
            self.sqr2_cur_vol = advance_envelope_volume(
                self.sqr2_cur_vol,
                self.sqr2_step_increase,
                sqr2_envelope_edges,
            );
        }
        if self.sqr2_timed && self.sqr2_cur_vol <= 15 {
            advance_length_counter(&mut self.sqr2_length, length_clock_edges);
            if self.sqr2_length <= 0.0 {
                self.sqr2_length = 0.0;
                self.sqr2_cur_vol = 16;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn fifo_sample_count(&self, id: usize) -> usize {
        self.dma_sound[id].fifo.count()
    }

    pub fn write_fifo(&mut self, id: usize, val: i8) {
        assert!(id == 0 || id == 1);
        // Keep every bus access width consistent: the byte-write path in
        // IoDevices and DMA writes both enter here, so powered-down Direct
        // Sound FIFOs must reject data just like the 16-bit register path.
        if self.mse {
            self.dma_sound[id].fifo.write(val);
        }
    }

    pub fn handle_timer_overflow(
        &mut self,
        dmac: &mut DmaController,
        timer_id: usize,
        num_overflows: usize,
    ) {
        if !self.mse || num_overflows == 0 {
            return;
        }

        static FIFO_INDEX_TO_REG: [u32; 2] = [REG_FIFO_A, REG_FIFO_B];
        for (fifo, reg) in FIFO_INDEX_TO_REG.iter().enumerate() {
            let dma = &mut self.dma_sound[fifo];

            if timer_id == (dma.timer_select & 1) {
                // A delayed timer callback may represent several elapsed
                // overflows. Consume only bytes that exist in the FIFO; once
                // it underflows, the DAC receives silence for the final tick.
                let available_samples = dma.fifo.count();
                let samples_to_consume = num_overflows.min(available_samples);
                for _ in 0..samples_to_consume {
                    dma.value = dma.fifo.read();
                }
                if num_overflows > available_samples {
                    dma.value = 0;
                }

                if dma.fifo.count() <= 16 {
                    dmac.notify_sound_fifo(*reg);
                }
            }
        }
    }

    /// Rebuild the APU sample clock from SOUNDBIAS instead of trusting redundant
    /// timing fields restored from a save state. A zero period would otherwise
    /// reschedule samples forever at the same scheduler timestamp.
    #[inline]
    fn normalize_sample_timing(&mut self) {
        self.sound_bias &= 0xc3fe;
        let resolution = self.sound_bias.bit_range(14..16) as u32;
        self.sample_rate = (32_768u32 << resolution) as f32;
        self.cycles_per_sample = 512usize >> resolution;
        self.resampler.set_input_rate(self.sample_rate);
    }

    #[inline]
    fn on_sample(&mut self, audio_device: &mut DynAudioInterface) -> FutureEvent {
        self.normalize_sample_timing();

        // Audio backends may be reconfigured while the emulator is running.
        // Observe their current output rate at a sample boundary so the
        // resampler does not keep producing at the device's previous rate.
        self.resampler
            .set_output_rate(audio_device.get_sample_rate() as f32);

        // These fields are normally constrained by SOUNDCNT_H writes, but
        // save states are external input. Recover invalid restored mixer
        // controls before they can panic on a shift or poison PSG samples.
        if !DMG_RATIOS.contains(&self.dmg_volume_ratio) {
            self.dmg_volume_ratio = DMG_RATIOS[0];
        }
        for dma in &mut self.dma_sound {
            dma.volume_shift = dma.volume_shift.clamp(0, 1);
        }
        // SOUNDCNT_L exposes three-bit master volume fields. A malformed
        // restored usize must not overflow when converted and incremented
        // during channel mixing.
        self.left_volume = self.left_volume.min(7);
        self.right_volume = self.right_volume.min(7);

        let mut sample = [0f32, 0f32];

        for (channel, out_sample) in sample.iter_mut().enumerate() {
            let mut dma_sample = 0;
            if self.mse {
                let psg1_routed = if channel == 0 {
                    self.left_sqr1
                } else {
                    self.right_sqr1
                };
                if psg1_routed {
                    let master_volume = if channel == 0 {
                        self.left_volume
                    } else {
                        self.right_volume
                    };
                    let channel_sample =
                        (self.square1_sample() as f32 * self.dmg_volume_ratio).round() as i16;
                    dma_sample += channel_sample * (master_volume as i16 + 1) / 8;
                }

                let noise_routed = if channel == 0 {
                    self.left_noise
                } else {
                    self.right_noise
                };
                if noise_routed {
                    let master_volume = if channel == 0 {
                        self.left_volume
                    } else {
                        self.right_volume
                    };
                    let channel_sample =
                        (self.noise_sample() as f32 * self.dmg_volume_ratio).round() as i16;
                    dma_sample += channel_sample * (master_volume as i16 + 1) / 8;
                }

                let wave_routed = if channel == 0 {
                    self.left_wave
                } else {
                    self.right_wave
                };
                if wave_routed {
                    let master_volume = if channel == 0 {
                        self.left_volume
                    } else {
                        self.right_volume
                    };
                    let channel_sample =
                        (self.wave3_sample() as f32 * self.dmg_volume_ratio).round() as i16;
                    dma_sample += channel_sample * (master_volume as i16 + 1) / 8;
                }

                let psg2_routed = if channel == 0 {
                    self.left_sqr2
                } else {
                    self.right_sqr2
                };
                if psg2_routed {
                    let master_volume = if channel == 0 {
                        self.left_volume
                    } else {
                        self.right_volume
                    };
                    let channel_sample =
                        (self.square2_sample() as f32 * self.dmg_volume_ratio).round() as i16;
                    dma_sample += channel_sample * (master_volume as i16 + 1) / 8;
                }

                for dma in &mut self.dma_sound {
                    if dma.is_stereo_channel_enabled(channel) {
                        let value = dma.value as i16;
                        dma_sample += value * (2 << dma.volume_shift);
                    }
                }
                apply_bias(&mut dma_sample, self.sound_bias.bit_range(0..10) as i16);
            }
            *out_sample = dma_sample as i32 as f32;
        }

        self.advance_channels();
        self.resampler.feed(&sample, &mut self.output_buffer);

        self.output_buffer.drain(..).for_each(|[left, right]| {
            audio_device.push_sample(&[
                scale_output_sample(left),
                scale_output_sample(right),
            ]);
        });
        (EventType::Apu(ApuEvent::Sample), self.cycles_per_sample)
    }

    pub fn on_event(
        &mut self,
        event: ApuEvent,
        audio_device: &mut DynAudioInterface,
    ) -> Option<FutureEvent> {
        match event {
            ApuEvent::Sample => Some(self.on_sample(audio_device)),
            legacy_event => {
                warn!(
                    "ignored obsolete per-channel PSG event {:?}; PSG channels are sampled together",
                    legacy_event
                );
                None
            }
        }
    }
}

#[inline]
fn scale_output_sample(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }

    let scale = i32::from(i16::MAX / 512);
    (sample.round() as i32)
        .saturating_mul(scale)
        .clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

#[inline(always)]
fn apply_bias(sample: &mut i16, level: i16) {
    // Keep the offset/clamp/subtract sequence in a wider type. The current
    // mixer normally stays well inside i16, but restored or future mixer
    // configurations must not make the bias addition overflow in debug builds
    // or wrap in optimized builds.
    let biased = i32::from(*sample) + i32::from(level);
    let clamped = biased.clamp(0, 0x3ff);
    *sample = (clamped - i32::from(level)) as i16;
}

fn cbit(idx: u8, value: bool) -> u16 {
    if value { 1 << idx } else { 0 }
}

fn bit(idx: u8) -> u16 {
    1 << idx
}


#[cfg(test)]
mod dma_fifo_trigger_tests {
    use super::*;
    use super::interface::NullAudio;
    use crate::interrupt::SharedInterruptFlags;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct CapturingAudio {
        samples: Rc<std::cell::RefCell<Vec<StereoSample<i16>>>>,
    }

    impl AudioInterface for CapturingAudio {
        fn get_sample_rate(&self) -> i32 {
            32_768
        }

        fn push_sample(&mut self, sample: &StereoSample<i16>) {
            self.samples.borrow_mut().push(*sample);
        }
    }

    struct RateChangingAudio {
        sample_rate: Rc<Cell<i32>>,
    }

    impl AudioInterface for RateChangingAudio {
        fn get_sample_rate(&self) -> i32 {
            self.sample_rate.get()
        }
    }

    #[test]
    fn host_sample_rate_changes_reconfigure_resampler_at_sample_boundaries() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.resampler.set_output_rate(44_100.0);
        let mut initial_output = Vec::new();
        sound.resampler.feed(&[0.25, -0.25], &mut initial_output);
        assert_ne!(sound.resampler.phase(), 0.0);

        let sample_rate = Rc::new(Cell::new(8_192));
        let mut audio: DynAudioInterface = Box::new(RateChangingAudio {
            sample_rate: sample_rate.clone(),
        });

        sound.on_sample(&mut audio);
        assert_eq!(sound.resampler.output_rate(), 8_192.0);
        assert_eq!(sound.resampler.phase(), 3.0);

        sample_rate.set(48_000);
        sound.on_sample(&mut audio);
        assert_eq!(sound.resampler.output_rate(), 48_000.0);
        assert!(
            (sound.resampler.phase() - (32_768.0 / 48_000.0 * 2.0 - 1.0)).abs() < 0.0001,
            "phase must be rebuilt using the new host rate",
        );
    }

    #[test]
    fn restored_sample_clock_is_rebuilt_from_sound_bias() {
        for (resolution, expected_cycles) in [(0u16, 512usize), (1, 256), (2, 128), (3, 64)] {
            let mut scheduler = Scheduler::new();
            let mut sound = SoundController::new(&mut scheduler, 32_768.0);
            sound.sound_bias = (resolution << 14) | 0x3fff; // Reserved bits are deliberately set.
            sound.cycles_per_sample = 0;
            sound.sample_rate = f32::NAN;
            sound.resampler.set_output_rate(44_100.0);
            let mut resampler_output = Vec::new();
            sound.resampler.feed(&[0.25, -0.25], &mut resampler_output);
            assert_ne!(sound.resampler.phase(), 0.0);
            sound.resampler.in_freq = 0.0;

            let mut audio: DynAudioInterface = NullAudio::new();
            let next_event = sound.on_sample(&mut audio);

            assert_eq!(next_event.1, expected_cycles, "resolution {resolution}");
            assert_eq!(sound.cycles_per_sample, expected_cycles);
            assert_eq!(sound.sample_rate, (32_768usize << resolution) as f32);
            assert_eq!(sound.resampler.in_freq, sound.sample_rate);
            // on_sample feeds one fresh input interval after rebuilding the
            // restored clock, so the accumulator now contains that interval's
            // residual phase at the default 44.1 kHz host rate.
            let phase_step = sound.sample_rate / 44_100.0;
            let expected_phase = (1.0 / phase_step).ceil() * phase_step - 1.0;
            assert!(
                (sound.resampler.phase() - expected_phase).abs() < 0.0001,
                "resolution {resolution}: phase {} != {expected_phase}",
                sound.resampler.phase(),
            );
            assert_eq!(sound.sound_bias, ((resolution << 14) | 0x03fe));
        }
    }

    #[test]
    fn corrupted_master_volumes_are_clamped_before_mixing() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.dmg_volume_ratio = 1.0;
        sound.left_volume = 32_767;
        sound.right_volume = usize::MAX;
        sound.left_sqr1 = true;
        sound.right_sqr1 = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 0;
        sound.sqr1_duty = 0.75;

        assert_eq!(sound.handle_read(REG_SOUNDCNT_L), 0x1177);

        let captured = Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut audio: DynAudioInterface = Box::new(CapturingAudio {
            samples: captured,
        });
        sound.on_sample(&mut audio);

        assert_eq!(sound.left_volume, 7);
        assert_eq!(sound.right_volume, 7);
    }

    #[test]
    fn mixer_applies_independent_left_and_right_psg_routing_and_volume() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.dmg_volume_ratio = 1.0;
        sound.left_volume = 7;
        sound.right_volume = 3;
        sound.left_sqr1 = true;
        sound.right_sqr1 = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 0;
        sound.sqr1_duty = 0.75;

        let captured = Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut audio: DynAudioInterface = Box::new(CapturingAudio {
            samples: captured.clone(),
        });

        // The FIR resampler has a deliberate group delay. Feed enough
        // constant-wave samples to reach its steady state before checking the
        // independent left/right routing and master-volume gains.
        for _ in 0..64 {
            sound.on_sample(&mut audio);
        }

        let samples = captured.borrow();
        assert!(!samples.is_empty());
        assert_eq!(
            samples.last(),
            Some(&[15_120, 7_560]),
            "left and right PSG routes must use their own master volume"
        );
    }

    fn make_dmac() -> DmaController {
        let flags: SharedInterruptFlags = Rc::new(Cell::new(Default::default()));
        let mut dmac = DmaController::new(flags);
        let mut scheduler = Scheduler::new();
        dmac.channels[1].dst = REG_FIFO_A;

        // DMA1: enabled, repeat, special timing (sound FIFO).
        dmac.write_16(1, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut scheduler);
        dmac
    }

    #[test]
    fn corrupted_noise_volume_is_silenced_before_i16_scaling() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.noise_active = true;
        sound.noise_output_high = true;
        sound.noise_cur_vol = 2_048;

        // A valid envelope volume is four bits. Do not cast and multiply an
        // arbitrary restored usize into i16, where debug builds can overflow.
        assert_eq!(sound.noise_sample(), 0);
    }

    #[test]
    fn corrupted_wave_bank_is_constrained_before_wave_ram_access() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.wave_bank = usize::MAX;
        sound.wave_active = true;
        sound.wave_dimension_64 = true;
        sound.wave_volume = 1;
        sound.wave_rate = 2_047;
        sound.wave_ram[0] = 0x12;
        sound.wave_ram[16] = 0xf0;

        assert_eq!(sound.wave3_sample(), 112);
        assert_eq!(sound.handle_read(REG_WAVE_RAM), 0x0012);

        sound.handle_write(REG_WAVE_RAM, 0x3456);
        assert_eq!(sound.wave_ram[0], 0x56);
        assert_eq!(sound.wave_ram[1], 0x34);
    }

    #[test]
    fn mixer_output_scaling_saturates_without_signed_overflow() {
        assert_eq!(scale_output_sample(512.0), 32_256);
        assert_eq!(scale_output_sample(-512.0), -32_256);
        assert_eq!(scale_output_sample(1_023.0), i16::MAX);
        assert_eq!(scale_output_sample(-1_023.0), i16::MIN);
        assert_eq!(scale_output_sample(f32::NAN), 0);
        assert_eq!(scale_output_sample(f32::INFINITY), 0);
    }

    #[test]
    fn malformed_restored_mixer_controls_are_sanitized_before_sampling() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.dmg_volume_ratio = f32::NAN;
        sound.left_volume = 7;
        sound.left_sqr1 = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 0;
        sound.sqr1_duty = 0.75;
        sound.dma_sound[0].value = 127;
        sound.dma_sound[0].volume_shift = i16::MAX;
        sound.dma_sound[0].enable_left = true;
        sound.sound_bias = 0x0200;

        // Register readback must recover rather than panic on a corrupted
        // restored ratio, and the next sample must normalize both controls.
        assert_eq!(sound.handle_read(REG_SOUNDCNT_H) & 0x0003, 0);

        let captured = Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut audio: DynAudioInterface = Box::new(CapturingAudio {
            samples: captured.clone(),
        });
        for _ in 0..64 {
            sound.on_sample(&mut audio);
        }

        assert_eq!(sound.dmg_volume_ratio, DMG_RATIOS[0]);
        assert_eq!(sound.dma_sound[0].volume_shift, 1);
        assert_eq!(captured.borrow().last(), Some(&[32_193, 0]));
    }

    #[test]
    fn sound_bias_clamps_extreme_signed_samples_without_overflow() {
        let level = 0x03ff;
        let mut positive = i16::MAX;
        apply_bias(&mut positive, level);
        assert_eq!(positive, 0);

        let mut negative = i16::MIN;
        apply_bias(&mut negative, level);
        assert_eq!(negative, -level);

        let mut below_window = -2_000;
        apply_bias(&mut below_window, 0);
        assert_eq!(below_window, 0);
    }

    #[test]
    fn sound_bias_masks_reserved_bits_and_selects_all_pwm_rates() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);

        // SOUNDBIAS bit 0 and bits 10-13 are unused. Bits 1-9 hold
        // the bias value; bits 14-15 select the PWM sampling rate.
        for (resolution, expected_rate, expected_period) in [
            (0u16, 32_768.0f32, 512usize),
            (1, 65_536.0, 256),
            (2, 131_072.0, 128),
            (3, 262_144.0, 64),
        ] {
            let value = 0x03ff | (resolution << 14) | 0x3c01;
            sound.handle_write(REG_SOUNDBIAS, value);
            assert_eq!(sound.handle_read(REG_SOUNDBIAS), 0xc3fe & value);
            assert_eq!(sound.sample_period(), expected_period);
            assert_eq!(sound.sample_rate, expected_rate);
        }

        // SOUNDBIAS remains writable while master sound is disabled.
        sound.handle_write(REG_SOUNDCNT_X, 0);
        sound.handle_write(REG_SOUNDBIAS, 0x8200);
        assert_eq!(sound.handle_read(REG_SOUNDBIAS), 0x8200);
        assert_eq!(sound.sample_period(), 128);
        assert_eq!(sound.sample_rate, 131_072.0);
    }

    #[test]
    fn sound_status_reports_channel1_trigger_and_master_enable() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);

        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 0x81, 0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.handle_write(REG_SOUND1CNT_H, 0); // Initial volume zero is still a valid trigger.
        sound.handle_write(REG_SOUND1CNT_X, 1 << 15);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 0x81, 0x81);

        sound.handle_write(REG_SOUNDCNT_X, 0);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 0x81, 0);
    }

    #[test]
    fn noise_channel_uses_the_hardware_polynomial_counter_widths() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);

        sound.noise_short = true;
        sound.noise_lfsr = 0x40;
        for _ in 0..7 {
            sound.clock_noise();
        }
        assert_eq!(sound.noise_lfsr, 0x60);
        assert!(sound.noise_output_high);

        sound.noise_short = false;
        sound.noise_lfsr = 0x4000;
        for _ in 0..15 {
            sound.clock_noise();
        }
        assert_eq!(sound.noise_lfsr, 0x6000);
        assert!(sound.noise_output_high);
    }

    #[test]
    fn noise_lfsr_fast_forward_matches_single_clock_transitions() {
        for short in [true, false] {
            let mask = if short { 0x007f } else { 0x7fff };
            let period = if short { 127usize } else { 32_767usize };
            let seeds = [1u16, 0x002a, 0x0040, 0x1234, 0x4000, mask];

            for seed in seeds {
                let seed = seed & mask;
                if seed == 0 {
                    continue;
                }

                for clocks in [
                    0usize, 1, 2, 6, 7, 126, 127, 128, 255, 1_024, 32_766, 32_767,
                    32_768, 100_003,
                ] {
                    let expected = (0..clocks)
                        .fold(seed, |state, _| next_noise_lfsr_state(state, short));
                    assert_eq!(
                        advance_noise_lfsr(seed, clocks, short),
                        expected,
                        "seed={seed:#06x}, clocks={clocks}, short={short}",
                    );
                }

                // Both hardware polynomial widths have maximal non-zero periods.
                assert_eq!(advance_noise_lfsr(seed, period, short), seed);
            }

            // Invalid all-zero restored state is repaired to the hardware seed.
            assert_eq!(
                advance_noise_lfsr(0, 0, short),
                if short { 0x0040 } else { 0x4000 },
            );
        }
    }

    #[test]
    fn noise_channel_large_sync_batches_match_fragmented_clocking() {
        for short in [false, true] {
            let mut scheduler = Scheduler::new();
            let mut batched = SoundController::new(&mut scheduler, 32_768.0);
            batched.mse = true;
            batched.noise_active = true;
            batched.noise_short = short;
            batched.noise_divisor = 3;
            batched.noise_shift = 2;
            batched.noise_phase_cycles = batched.noise_period() - 1;
            batched.noise_lfsr = if short { 0x0053 } else { 0x5123 };
            batched.noise_output_high = false;
            batched.noise_cur_vol = 11;
            batched.noise_initial_vol = 11;
            batched.noise_step_time = 0;
            batched.noise_timed = false;

            let mut fragmented = batched.clone();
            batched.advance_channels_by(2_000_003);
            for _ in 0..2_000 {
                fragmented.advance_channels_by(1_000);
            }
            fragmented.advance_channels_by(3);

            assert_eq!(batched.noise_lfsr, fragmented.noise_lfsr, "short={short}");
            assert_eq!(
                batched.noise_output_high,
                fragmented.noise_output_high,
                "short={short}",
            );
            assert_eq!(
                batched.noise_phase_cycles,
                fragmented.noise_phase_cycles,
                "short={short}",
            );
            assert_eq!(batched.noise_active, fragmented.noise_active, "short={short}");
            assert_eq!(batched.cycles, fragmented.cycles, "short={short}");
        }
    }

    #[test]
    fn noise_channel_trigger_sets_status_and_generates_signed_output() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.handle_write(REG_SOUND4CNT_L, 15 << 12);
        sound.handle_write(REG_SOUND4CNT_H, (1 << 3) | (1 << 15));

        assert!(sound.noise_active);
        assert_eq!(sound.noise_lfsr, 0x40);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 0x08, 0x08);
        assert_eq!(sound.noise_sample(), -240);

        sound.noise_lfsr = 0x41;
        sound.clock_noise();
        assert!(sound.noise_output_high);
        assert_eq!(sound.noise_sample(), 240);
    }

    #[test]
    fn noise_divisor_and_shift_produce_expected_timer_periods() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);

        assert_eq!(sound.noise_period(), 32); // r=0 means r=0.5.
        sound.noise_divisor = 1;
        assert_eq!(sound.noise_period(), 64);
        sound.noise_divisor = 7;
        sound.noise_shift = 3;
        assert_eq!(sound.noise_period(), 3584);
    }

    #[test]
    fn wave3_reads_wave_ram_and_generates_signed_samples() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        // Select bank 1 for playback so the CPU can populate bank 0.
        sound.handle_write(REG_SOUND3CNT_L, (1 << 7) | (1 << 6));
        sound.handle_write(REG_WAVE_RAM, 0x00f0);
        // Switch playback to bank 0; bank 1 becomes CPU-accessible.
        sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
        sound.handle_write(REG_SOUND3CNT_H, 1 << 13);
        sound.handle_write(REG_SOUND3CNT_X, 2047 | (1 << 15));

        assert_eq!(sound.wave_ram[0], 0xf0);
        assert_eq!(sound.wave_ram[16], 0);
        assert!(sound.wave_active);
        assert_eq!(sound.handle_read(REG_WAVE_RAM), 0x0000);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 0x04, 0x04);
        assert_eq!(sound.wave3_sample(), 112);

        sound.wave_phase_cycles = 8;
        assert_eq!(sound.wave3_sample(), -128);
    }

    #[test]
    fn wave3_64_sample_mode_reads_both_wave_ram_banks() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.wave_active = true;
        sound.wave_dimension_64 = true;
        sound.wave_bank = 1;
        sound.wave_volume = 1;
        sound.wave_rate = 2047;
        sound.wave_ram[0] = 0x00;
        sound.wave_ram[16] = 0xf0;

        assert_eq!(sound.wave3_sample(), 112);
        sound.wave_phase_cycles = 32 * 8;
        assert_eq!(sound.wave3_sample(), -128);
    }

    #[test]
    fn wave3_force_volume_overrides_a_muted_level_setting() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.wave_active = true;
        sound.wave_volume = 0;
        sound.wave_force_volume = true;
        sound.wave_rate = 2047;
        sound.wave_ram[0] = 0xf0;

        assert_eq!(sound.wave3_sample(), 84);
    }

    #[test]
    fn wave3_plays_high_and_low_nibbles_from_wave_ram() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.handle_write(REG_SOUND3CNT_L, (1 << 7) | (1 << 6));
        sound.handle_write(REG_WAVE_RAM, 0x00f0);
        sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
        sound.handle_write(REG_SOUND3CNT_H, 1 << 13);
        sound.handle_write(REG_SOUND3CNT_X, 2047 | (1 << 15));

        assert!(sound.wave_active);
        assert_eq!(sound.wave3_sample(), 112);
        sound.wave_phase_cycles = 8;
        assert_eq!(sound.wave3_sample(), -128);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 0x04, 0x04);
    }

    #[test]
    fn square2_registers_trigger_and_generate_a_duty_waveform() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.handle_write(
            REG_SOUND2CNT_L,
            0 | (2 << 6) | (0 << 8) | (15 << 12),
        );
        sound.handle_write(REG_SOUND2CNT_H, 2047 | (1 << 14) | (1 << 15));

        assert_eq!(sound.sqr2_cur_vol, 15);
        assert_eq!(sound.sqr2_phase_cycles, 0);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 0x02, 0x02);
        assert_eq!(sound.square2_sample(), 240);

        sound.sqr2_phase_cycles = 64;
        assert_eq!(sound.square2_sample(), -240);
    }

    #[test]
    fn psg_length_counters_advance_on_shared_256_hz_sequencer_edges() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.cycles = PSG_LENGTH_CLOCK_PERIOD - 1;
        sound.cycles_per_sample = 1;

        sound.sqr1_timed = true;
        sound.sqr1_length = 2.0 / 256.0;
        sound.sqr1_cur_vol = 15;
        sound.sqr2_timed = true;
        sound.sqr2_length = 2.0 / 256.0;
        sound.sqr2_cur_vol = 15;
        sound.wave_active = true;
        sound.wave_timed = true;
        sound.wave_length = 2.0 / 256.0;
        sound.noise_active = true;
        sound.noise_timed = true;
        sound.noise_length = 2.0 / 256.0;

        // The first shared 256 Hz edge occurs at cycle 65,536.
        sound.advance_channels();
        for length in [
            sound.sqr1_length,
            sound.sqr2_length,
            sound.wave_length,
            sound.noise_length,
        ] {
            assert_eq!(length, 1.0 / 256.0);
        }

        // The next length clock occurs exactly one full period later.
        sound.cycles_per_sample = PSG_LENGTH_CLOCK_PERIOD;
        sound.advance_channels();
        assert_eq!(sound.sqr1_length, 0.0);
        assert_eq!(sound.sqr2_length, 0.0);
        assert_eq!(sound.wave_length, 0.0);
        assert_eq!(sound.noise_length, 0.0);
        assert_eq!(sound.sqr1_cur_vol, 16);
        assert_eq!(sound.sqr2_cur_vol, 16);
        assert!(!sound.wave_active);
        assert!(!sound.noise_active);
    }


    #[test]
    fn square1_length_clock_continues_after_sweep_overflow_in_large_batches() {
        let mut scheduler = Scheduler::new();
        let mut batched = SoundController::new(&mut scheduler, 32_768.0);
        let mut fragmented = batched.clone();

        for sound in [&mut batched, &mut fragmented] {
            sound.mse = true;
            sound.sqr1_timed = true;
            sound.sqr1_length = 6.0 / 256.0;
            sound.sqr1_cur_vol = 8;
            sound.sqr1_sweep_enabled = true;
            sound.sqr1_sweep_time = 1;
            sound.sqr1_sweep_shift = 1;
            sound.sqr1_sweep_shadow = 2_000;
            sound.sqr1_rate = 2_000;
        }

        // Sweep overflows on the first step-2 edge. Length still receives
        // four shared divider clocks before the end of this interval.
        batched.advance_channels_by(PSG_LENGTH_CLOCK_PERIOD * 4);
        for _ in 0..8 {
            fragmented.advance_channels_by(PSG_FRAME_SEQUENCER_STEP_CYCLES);
        }

        assert_eq!(batched.sqr1_cur_vol, 16);
        assert_eq!(fragmented.sqr1_cur_vol, 16);
        assert_eq!(batched.sqr1_length, 2.0 / 256.0);
        assert_eq!(batched.sqr1_length, fragmented.sqr1_length);
        assert_eq!(batched.sqr1_sweep_shadow, fragmented.sqr1_sweep_shadow);
        assert_eq!(batched.sqr1_rate, fragmented.sqr1_rate);
    }

    #[test]
    fn psg_length_sweep_and_envelope_clocks_share_one_sequencer_epoch() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.cycles_per_sample = PSG_LENGTH_CLOCK_PERIOD;

        sound.sqr1_timed = true;
        sound.sqr1_length = 1.0;
        sound.sqr1_cur_vol = 0;
        sound.sqr1_initial_vol = 0;
        sound.sqr1_step_time = 1;
        sound.sqr1_step_increase = true;
        sound.sqr1_sweep_time = 1;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_shadow = 400;
        sound.sqr1_sweep_enabled = true;

        // Step 2 clocks both length and sweep; step 4 clocks length only.
        sound.advance_channels();
        assert_eq!(sound.sqr1_length, 1.0 - 1.0 / 256.0);
        assert_eq!(sound.sqr1_sweep_shadow, 600);
        assert_eq!(sound.sqr1_cur_vol, 0);

        sound.advance_channels();
        assert_eq!(sound.sqr1_length, 1.0 - 2.0 / 256.0);
        assert_eq!(sound.sqr1_sweep_shadow, 600);
        assert_eq!(sound.sqr1_cur_vol, 0);

        // Step 6 clocks length and sweep; step 7 clocks the envelope.
        sound.advance_channels();
        assert_eq!(sound.sqr1_sweep_shadow, 900);
        sound.advance_channels();
        assert_eq!(sound.sqr1_length, 1.0 - 4.0 / 256.0);
        assert_eq!(sound.sqr1_cur_vol, 1);
    }

    #[test]
    fn square_channel_envelopes_clock_on_frame_sequencer_step_seven() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.cycles = 7 * 32_768 - 2;
        sound.cycles_per_sample = 1;

        sound.sqr1_cur_vol = 4;
        sound.sqr1_step_time = 1;
        sound.sqr1_step_increase = true;
        sound.sqr2_cur_vol = 9;
        sound.sqr2_step_time = 1;
        sound.sqr2_step_increase = false;

        // The envelope must not clock one cycle before sequencer step 7.
        sound.advance_channels();
        assert_eq!(sound.sqr1_cur_vol, 4);
        assert_eq!(sound.sqr2_cur_vol, 9);

        // Both square channels clock at the shared step-7 edge.
        sound.cycles_per_sample = 1;
        sound.advance_channels();
        assert_eq!(sound.sqr1_cur_vol, 5);
        assert_eq!(sound.sqr2_cur_vol, 8);
    }

    #[test]
    fn envelope_edges_before_length_expiration_match_cycle_by_cycle_reference() {
        let length_period = PSG_LENGTH_CLOCK_PERIOD;
        let edge_period = PSG_FRAME_SEQUENCER_STEP_CYCLES * 8;
        let first_edge_offset = PSG_ENVELOPE_FIRST_EDGE;

        for previous_cycles in (0..=PSG_FRAME_SEQUENCER_STEP_CYCLES * 2).step_by(2_048) {
            for elapsed_cycles in (0..=PSG_FRAME_SEQUENCER_STEP_CYCLES * 9).step_by(2_048) {
                for remaining_length_clocks in 1..=4 {
                    let length = remaining_length_clocks as f32 / 256.0;
                    let actual = elapsed_clock_edges_before_length_expiration(
                        previous_cycles,
                        elapsed_cycles,
                        edge_period,
                        first_edge_offset,
                        length,
                    );

                    let mut length_edges = 0;
                    let mut expected = 0;
                    for delta in 1..=elapsed_cycles {
                        let absolute_cycle = previous_cycles + delta;
                        if absolute_cycle % length_period == 0 {
                            length_edges += 1;
                            if length_edges == remaining_length_clocks {
                                break;
                            }
                        }
                        if absolute_cycle % edge_period == first_edge_offset {
                            expected += 1;
                        }
                    }

                    assert_eq!(
                        actual, expected,
                        "previous={previous_cycles}, elapsed={elapsed_cycles}, length_clocks={remaining_length_clocks}"
                    );
                }
            }
        }
    }

    #[test]
    fn frame_sequencer_advances_through_all_eight_steps() {
        for step in 0..PSG_FRAME_SEQUENCER_STEPS {
            let cycles = step * PSG_FRAME_SEQUENCER_STEP_CYCLES;
            assert_eq!(next_frame_sequencer_step(cycles), (step + 1) % 8);
        }
    }

    #[test]
    fn length_enable_extra_clock_depends_on_next_frame_sequencer_step() {
        assert!(length_enable_needs_extra_clock(0)); // next step 1
        assert!(!length_enable_needs_extra_clock(32_768)); // next step 2
        assert!(length_enable_needs_extra_clock(65_536)); // next step 3
        assert!(!length_enable_needs_extra_clock(7 * 32_768)); // wraps to step 0
    }

    #[test]
    fn psg_length_counter_clocks_on_even_frame_sequencer_steps_only() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.wave_active = true;
        sound.wave_timed = true;
        sound.wave_length = 10.0 / 256.0;

        // The current phase begins at step 0. Advancing one 32,768-cycle
        // step reaches step 1 (no length clock); the next reaches step 2.
        for step in 1..=8 {
            sound.advance_channels_by(PSG_FRAME_SEQUENCER_STEP_CYCLES);
            let expected_clocks = step / 2;
            assert_eq!(
                sound.wave_length,
                (10 - expected_clocks) as f32 / 256.0,
                "length counter after frame sequencer step {step}",
            );
        }
    }

    #[test]
    fn psg_length_clock_survives_global_cycle_counter_wraparound() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.cycles = usize::MAX;
        sound.cycles_per_sample = 1;

        sound.sqr1_timed = true;
        sound.sqr1_length = 2.0 / 256.0;
        sound.sqr1_cur_vol = 15;
        sound.sqr2_timed = true;
        sound.sqr2_length = 2.0 / 256.0;
        sound.sqr2_cur_vol = 15;
        sound.wave_active = true;
        sound.wave_timed = true;
        sound.wave_length = 2.0 / 256.0;
        sound.noise_active = true;
        sound.noise_timed = true;
        sound.noise_length = 2.0 / 256.0;

        sound.advance_channels();

        assert_eq!(sound.cycles, 0);
        assert_eq!(sound.sqr1_length, 1.0 / 256.0);
        assert_eq!(sound.sqr2_length, 1.0 / 256.0);
        assert_eq!(sound.wave_length, 1.0 / 256.0);
        assert_eq!(sound.noise_length, 1.0 / 256.0);
    }

    #[test]
    fn psg_length_counters_recover_non_finite_restored_values() {
        let mut length = f32::NAN;
        advance_length_counter(&mut length, 1);
        assert_eq!(length, 0.0);

        let mut length = f32::INFINITY;
        advance_length_counter(&mut length, 1);
        assert_eq!(length, 0.0);
    }

    #[test]
    fn square_channels_reload_the_programmed_length_on_trigger() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);

        sound.handle_write(REG_SOUND1CNT_H, 16);
        sound.sqr1_length = 0.0;
        sound.handle_write(REG_SOUND1CNT_X, (1 << 14) | (1 << 15));
        assert_eq!(sound.sqr1_length, 47.0 / 256.0);

        sound.handle_write(REG_SOUND2CNT_L, 24);
        sound.sqr2_length = 0.0;
        sound.handle_write(REG_SOUND2CNT_H, (1 << 14) | (1 << 15));
        assert_eq!(sound.sqr2_length, 39.0 / 256.0);
    }

    #[test]
    fn psg_trigger_reloads_zero_length_while_length_counting_is_disabled() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.cycles = 0;

        // Trigger all four channels with length counting disabled. Hardware
        // reloads a zero counter on trigger independently of the enable bit.
        sound.handle_write(REG_SOUND1CNT_X, 1 << 15);
        sound.handle_write(REG_SOUND2CNT_H, 1 << 15);
        sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
        sound.handle_write(REG_SOUND3CNT_X, 1 << 15);
        sound.handle_write(REG_SOUND4CNT_H, 1 << 15);

        assert_eq!(sound.sqr1_length, 64.0 / 256.0);
        assert_eq!(sound.sqr2_length, 64.0 / 256.0);
        assert_eq!(sound.wave_length, 256.0 / 256.0);
        assert_eq!(sound.noise_length, 64.0 / 256.0);

        // Enabling length during a non-length step applies exactly one
        // extra clock to the already reloaded counters.
        sound.handle_write(REG_SOUND1CNT_X, 1 << 14);
        sound.handle_write(REG_SOUND2CNT_H, 1 << 14);
        sound.handle_write(REG_SOUND3CNT_X, 1 << 14);
        sound.handle_write(REG_SOUND4CNT_H, 1 << 14);
        assert_eq!(sound.sqr1_length, 63.0 / 256.0);
        assert_eq!(sound.sqr2_length, 63.0 / 256.0);
        assert_eq!(sound.wave_length, 255.0 / 256.0);
        assert_eq!(sound.noise_length, 63.0 / 256.0);
    }

    #[test]
    fn extra_length_clock_disables_channels_when_it_expires_the_counter() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.cycles = 0; // Next step is 1, so enabling length applies an extra clock.

        sound.handle_write(REG_SOUND1CNT_H, 63 | (15 << 12));
        sound.handle_write(REG_SOUND1CNT_X, (1 << 14) | (1 << 15));
        assert_eq!(sound.sqr1_length, 0.0);
        assert_eq!(sound.sqr1_cur_vol, 16);

        sound.handle_write(REG_SOUND2CNT_L, 63 | (15 << 12));
        sound.handle_write(REG_SOUND2CNT_H, (1 << 14) | (1 << 15));
        assert_eq!(sound.sqr2_length, 0.0);
        assert_eq!(sound.sqr2_cur_vol, 16);

        sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
        sound.handle_write(REG_SOUND3CNT_H, 255);
        sound.handle_write(REG_SOUND3CNT_X, (1 << 14) | (1 << 15));
        assert_eq!(sound.wave_length, 0.0);
        assert!(!sound.wave_active);

        sound.handle_write(REG_SOUND4CNT_L, 63 | (15 << 12));
        sound.handle_write(REG_SOUND4CNT_H, (1 << 14) | (1 << 15));
        assert_eq!(sound.noise_length, 0.0);
        assert!(!sound.noise_active);
    }

    #[test]
    fn psg_length_trigger_does_not_extra_clock_before_a_length_step() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.cycles = 32_768; // next sequencer step is step 2 (length clocks)

        sound.handle_write(REG_SOUND1CNT_H, 16);
        sound.sqr1_length = 0.0;
        sound.handle_write(REG_SOUND1CNT_X, (1 << 14) | (1 << 15));
        assert_eq!(sound.sqr1_length, 48.0 / 256.0);

        // Turning length off and on with a non-zero counter also avoids the
        // extra decrement when the next sequencer step itself clocks length.
        sound.handle_write(REG_SOUND1CNT_X, 0);
        sound.handle_write(REG_SOUND1CNT_X, 1 << 14);
        assert_eq!(sound.sqr1_length, 48.0 / 256.0);
    }

    #[test]
    fn enabling_length_mid_sequence_applies_exactly_one_extra_clock() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.cycles = 0; // next step does not clock length
        sound.handle_write(REG_SOUND1CNT_H, 16);
        sound.sqr1_length = 20.0 / 256.0;
        sound.handle_write(REG_SOUND1CNT_X, 1 << 14);
        assert_eq!(sound.sqr1_length, 19.0 / 256.0);

        // Rewriting the already-enabled bit does not clock a second time.
        sound.handle_write(REG_SOUND1CNT_X, 1 << 14);
        assert_eq!(sound.sqr1_length, 19.0 / 256.0);
    }

    #[test]
    fn wave_and_noise_channels_reload_their_programmed_lengths() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);

        sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
        sound.handle_write(REG_SOUND3CNT_H, 100 | (1 << 13));
        sound.wave_length = 0.0;
        sound.handle_write(REG_SOUND3CNT_X, (1 << 14) | (1 << 15));
        assert_eq!(sound.wave_length, 155.0 / 256.0);

        sound.handle_write(REG_SOUND4CNT_L, 20 | (15 << 12));
        sound.noise_length = 0.0;
        sound.handle_write(REG_SOUND4CNT_H, (1 << 14) | (1 << 15));
        assert_eq!(sound.noise_length, 43.0 / 256.0);
    }

    #[test]
    fn square1_sweep_updates_frequency_in_both_directions() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 800;
        sound.sqr1_sweep_shadow = 800;
        sound.sqr1_sweep_time = 1;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_enabled = true;
        sound.cycles_per_sample = 131_072;

        sound.advance_channels();
        assert_eq!(sound.sqr1_rate, 1200);
        assert_eq!(sound.sqr1_cur_vol, 15);

        sound.sqr1_sweep_negate = true;
        sound.sqr1_sweep_shadow = 1000;
        sound.sqr1_rate = 1000;
        sound.sqr1_sweep_cycles = 0;
        sound.sqr1_sweep_negate_used = false;
        sound.advance_channels();
        assert_eq!(sound.sqr1_rate, 500);
        assert!(sound.sqr1_sweep_negate_used);
    }


    #[test]
    fn square1_sweep_uses_shared_sequencer_phase_after_channel_trigger() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.cycles = 65_536 - 50;
        sound.cycles_per_sample = 100;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_initial_vol = 15;
        sound.sqr1_rate = 800;
        sound.sqr1_sweep_time = 1;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_enabled = true;

        // Triggering 50 cycles before the shared sweep edge must not restart
        // the sequencer: the next 100-cycle sample crosses that edge.
        sound.handle_write(REG_SOUND1CNT_X, 800 | (1 << 15));

        sound.advance_channels();

        assert_eq!(sound.sqr1_sweep_shadow, 1_200);
        assert_eq!(sound.sqr1_rate, 1_200);
        assert_eq!(sound.sqr1_sweep_cycles, 65_586);
    }

    #[test]
    fn square1_sweep_period_does_not_overflow_for_corrupt_restored_state() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 800;
        sound.sqr1_sweep_shadow = 800;
        sound.sqr1_sweep_time = usize::MAX;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_enabled = true;
        sound.sqr1_sweep_cycles = 65_436;
        sound.cycles = 65_436;
        sound.cycles_per_sample = 200;

        sound.advance_channels();

        assert_eq!(sound.sqr1_sweep_cycles, 65_636);
        assert_eq!(sound.sqr1_rate, 1_200);
        assert_eq!(sound.sqr1_sweep_shadow, 1_200);
    }

    #[test]
    fn square1_sweep_time_zero_disables_frequency_updates() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 800;
        sound.sqr1_sweep_shadow = 800;
        sound.sqr1_sweep_time = 0;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_enabled = false;
        sound.cycles_per_sample = 131_072;

        sound.advance_channels();

        assert_eq!(sound.sqr1_rate, 800);
        assert_eq!(sound.sqr1_cur_vol, 15);
    }

    #[test]
    fn square1_sweep_overflow_disables_the_channel() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 1800;
        sound.sqr1_sweep_shadow = 1800;
        sound.sqr1_sweep_time = 1;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_enabled = true;
        sound.cycles_per_sample = 131_072;

        sound.advance_channels();
        assert_eq!(sound.sqr1_cur_vol, 16);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 1, 0);
    }

    #[test]
    fn square1_sweep_clock_survives_phase_counter_wraparound() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 800;
        sound.sqr1_sweep_shadow = 800;
        sound.sqr1_sweep_time = 1;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_enabled = true;
        sound.sqr1_sweep_cycles = usize::MAX - 49;
        sound.cycles = usize::MAX - 49;
        sound.cycles_per_sample = 65_586;

        sound.advance_channels();

        assert_eq!(sound.sqr1_rate, 1_200);
        assert_eq!(sound.sqr1_sweep_shadow, 1_200);
        assert_eq!(sound.sqr1_sweep_cycles, 65_536);
    }

    #[test]
    fn square1_sweep_disables_corrupt_shadow_frequency_without_overflow() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 1_800;
        sound.sqr1_sweep_shadow = usize::MAX;
        sound.sqr1_sweep_time = 1;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_enabled = true;
        sound.cycles_per_sample = 131_072;

        sound.advance_channels();

        assert_eq!(sound.sqr1_cur_vol, 16);
    }

    #[test]
    fn square1_sweep_clamps_corrupt_shift_to_hardware_width() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_cur_vol = 15;
        sound.sqr1_rate = 1_024;
        sound.sqr1_sweep_shadow = 1_024;
        sound.sqr1_sweep_time = 1;
        sound.sqr1_sweep_shift = usize::MAX;
        sound.sqr1_sweep_enabled = true;
        sound.cycles_per_sample = 65_536;

        sound.advance_channels();

        // A corrupt shift is constrained to NR10's maximum value (7).
        assert_eq!(sound.sqr1_rate, 1_032);
        assert_eq!(sound.sqr1_sweep_shadow, 1_032);
        assert_eq!(sound.sqr1_cur_vol, 15);
    }

    #[test]
    fn clearing_a_used_negative_sweep_disables_square1() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.sqr1_sweep_negate_used = true;
        sound.sqr1_sweep_negate = true;
        sound.sqr1_cur_vol = 15;

        sound.handle_write(REG_SOUND1CNT_L, 0);

        assert_eq!(sound.sqr1_cur_vol, 16);
    }

    #[test]
    fn square1_envelope_does_not_run_before_a_trigger() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_step_time = 1;
        sound.sqr1_step_increase = true;
        sound.cycles_per_sample = 262_144;

        assert_eq!(sound.sqr1_cur_vol, 16);
        sound.advance_channels();
        assert_eq!(sound.sqr1_cur_vol, 16);

        sound.sqr1_cur_vol = 0;
        sound.advance_channels();
        assert_eq!(sound.sqr1_cur_vol, 1);
    }

    #[test]
    fn noise_phase_counts_only_newly_elapsed_cycles() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.noise_active = true;
        sound.noise_short = false;
        sound.noise_divisor = 0;
        sound.noise_shift = 0;
        sound.noise_phase_cycles = 31;
        sound.cycles_per_sample = 1;
        sound.noise_lfsr = 0x4000;

        sound.advance_channels();

        assert_eq!(sound.noise_phase_cycles, 0);
        assert_eq!(sound.noise_lfsr, 0x2000);
    }

    #[test]
    fn noise_lfsr_jump_matches_iterative_clocks_for_both_register_widths() {
        for short in [false, true] {
            let width = if short { 7 } else { 15 };
            let mask = if short { 0x007f } else { 0x7fff };
            let seed = if short { 0x0040 } else { 0x4000 };
            let mut states = vec![seed, 1, 2, mask];
            for bit in 0..width {
                states.push(1 << bit);
            }

            for initial in states {
                for clocks in [0, 1, 2, 7, 31, 127, 128, 255, 1024, 16_383, 32_766, 32_767, 1_000_000] {
                    let mut expected = initial & mask;
                    if expected == 0 { expected = seed; }
                    for _ in 0..clocks {
                        expected = next_noise_lfsr_state(expected, short);
                    }
                    assert_eq!(
                        advance_noise_lfsr(initial, clocks, short),
                        expected,
                        "short={short}, initial={initial:#06x}, clocks={clocks}"
                    );
                }
            }
        }
    }

    #[test]
    fn noise_lfsr_full_period_keeps_the_final_output_transition() {
        for short in [false, true] {
            let period = if short { 127 } else { 32_767 };
            let seed = if short { 0x0040 } else { 0x4000 };
            let state_before_last = advance_noise_lfsr(seed, period - 1, short);
            let final_output = state_before_last & 1 != 0;
            let final_state = next_noise_lfsr_state(state_before_last, short);
            let mut reference_state = seed;
            let mut reference_output = false;
            for _ in 0..period {
                reference_output = reference_state & 1 != 0;
                reference_state = next_noise_lfsr_state(reference_state, short);
            }

            assert_eq!(advance_noise_lfsr(seed, period, short), reference_state);
            assert_eq!(final_state, reference_state);
            assert_eq!(final_output, reference_output);
        }
    }

    #[test]
    fn zero_noise_lfsr_is_recovered_without_waiting_for_a_clock_edge() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.noise_active = true;
        sound.noise_short = false;
        sound.noise_phase_cycles = 0;
        sound.cycles_per_sample = 1;
        sound.noise_lfsr = 0;

        sound.advance_channels();

        assert_eq!(sound.noise_lfsr, 0x4000);
        assert_eq!(sound.noise_phase_cycles, 1);
    }

    #[test]
    fn zero_noise_lfsr_recovers_to_nonzero_long_mode_sequence() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.noise_active = true;
        sound.noise_short = false;
        sound.noise_phase_cycles = sound.noise_period() - 1;
        sound.cycles_per_sample = 1;
        sound.noise_lfsr = 0;

        sound.advance_channels();

        assert_eq!(sound.noise_lfsr, 0x2000);
        assert!(!sound.noise_output_high);
    }

    #[test]
    fn zero_noise_lfsr_recovers_to_nonzero_short_mode_sequence() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.noise_active = true;
        sound.noise_short = true;
        sound.noise_phase_cycles = sound.noise_period() - 1;
        sound.cycles_per_sample = 1;
        // Upper corrupt bits are discarded; the valid 7-bit register is zero.
        sound.noise_lfsr = 0xff80;

        sound.advance_channels();

        assert_eq!(sound.noise_lfsr, 0x0020);
        assert!(!sound.noise_output_high);
    }

    #[test]
    fn noise_period_clamps_corrupt_restored_register_fields() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);

        sound.noise_divisor = usize::MAX;
        sound.noise_shift = usize::MAX;

        // NR43 is 3 + 4 bits; the maximum valid period is 7 * 64 * 2^15.
        assert_eq!(sound.noise_period(), 7 * 64 * (1 << 15));

        sound.noise_divisor = 0;
        sound.noise_shift = 15;
        assert_eq!(sound.noise_period(), 32 * (1 << 15));
    }

    #[test]
    fn noise_phase_catch_up_is_bounded_for_corrupt_restored_state() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.noise_active = true;
        sound.noise_phase_cycles = usize::MAX;
        sound.cycles_per_sample = usize::MAX;
        sound.noise_lfsr = 0x7fff;
        sound.noise_short = false;

        sound.advance_channels();

        assert!(sound.noise_phase_cycles < sound.noise_period());
        assert_ne!(sound.noise_lfsr, 0x7fff);
    }

    #[test]
    fn envelope_advance_is_bounded_for_extreme_elapsed_cycle_counts() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.cycles_per_sample = usize::MAX;

        sound.sqr1_cur_vol = 0;
        sound.sqr1_step_time = 1;
        sound.sqr1_step_increase = true;

        sound.sqr2_cur_vol = 15;
        sound.sqr2_step_time = 1;
        sound.sqr2_step_increase = false;

        sound.advance_channels();

        assert_eq!(sound.sqr1_cur_vol, 15);
        assert_eq!(sound.sqr2_cur_vol, 0);
    }

    #[test]
    fn envelope_clocks_survive_global_cycle_counter_wraparound() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;

        // Place the wrapped counter 50 cycles before the step-7 envelope
        // edge, then advance far enough to cross both that edge and usize wrap.
        sound.cycles = usize::MAX - 32_817;
        sound.cycles_per_sample = 32_818;

        sound.sqr1_cur_vol = 0;
        sound.sqr1_step_time = 1;
        sound.sqr1_step_increase = true;

        sound.sqr2_cur_vol = 0;
        sound.sqr2_step_time = 1;
        sound.sqr2_step_increase = true;

        sound.noise_active = true;
        sound.noise_cur_vol = 0;
        sound.noise_step_time = 1;
        sound.noise_step_increase = true;

        sound.advance_channels();

        assert_eq!(sound.cycles, 0);
        assert_eq!(sound.sqr1_cur_vol, 1);
        assert_eq!(sound.sqr2_cur_vol, 1);
        assert_eq!(sound.noise_cur_vol, 1);
    }

    #[test]
    fn corrupted_square_duty_values_fall_back_to_reset_hardware_pattern() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_rate = 2047;
        sound.sqr2_rate = 2047;
        sound.sqr1_cur_vol = 8;
        sound.sqr2_cur_vol = 8;
        sound.sqr1_duty = f32::NAN;
        sound.sqr2_duty = f32::INFINITY;

        // Invalid restored duty values use the 1/8 reset pattern: one
        // positive phase followed by seven negative phases.
        assert_eq!(sound.square1_sample(), 128);
        assert_eq!(sound.square2_sample(), 128);
        sound.sqr1_phase_cycles = 16;
        sound.sqr2_phase_cycles = 16;
        assert_eq!(sound.square1_sample(), -128);
        assert_eq!(sound.square2_sample(), -128);

        assert_eq!(square_duty_steps(0.125), 1);
        assert_eq!(square_duty_steps(0.25), 2);
        assert_eq!(square_duty_steps(0.5), 4);
        assert_eq!(square_duty_steps(0.75), 6);
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 2.0] {
            assert_eq!(square_duty_steps(invalid), 1);
        }
    }

    #[test]
    fn square1_generates_the_configured_duty_waveform() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;
        sound.sqr1_rate = 2047;
        sound.sqr1_duty = DUTY_RATIOS[2];
        sound.sqr1_cur_vol = 8;

        assert_eq!(sound.square1_sample(), 128);
        sound.sqr1_phase_cycles = 64;
        assert_eq!(sound.square1_sample(), -128);
    }

    #[test]
    fn master_sound_disable_resets_wave_registers_but_preserves_wave_ram() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.wave_ram[0] = 0xa5;
        sound.handle_write(REG_SOUND3CNT_L, (1 << 7) | (1 << 6) | (1 << 5));

        sound.handle_write(REG_SOUNDCNT_X, 0);

        assert_eq!(sound.handle_read(REG_SOUND3CNT_L), 0);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_X) & 0x8f, 0);
        assert_eq!(sound.wave_ram[0], 0xa5);
    }

    #[test]
    fn obsolete_per_channel_events_are_ignored_without_panicking() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut audio: DynAudioInterface = NullAudio::new();

        for event in [
            ApuEvent::Psg1Generate,
            ApuEvent::Psg2Generate,
            ApuEvent::Psg3Generate,
            ApuEvent::Psg4Generate,
        ] {
            assert!(sound.on_event(event, &mut audio).is_none());
        }
    }

    #[test]
    fn sound_register_readback_hides_write_only_fields() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);

        let square1_h = 16 | (3 << 6) | (7 << 8) | (1 << 11) | (15 << 12);
        sound.handle_write(REG_SOUND1CNT_H, square1_h);
        assert_eq!(
            sound.handle_read(REG_SOUND1CNT_H),
            square1_h & !0x003f
        );

        let square1_x = 0x7ff | (1 << 14) | (1 << 15);
        sound.handle_write(REG_SOUND1CNT_X, square1_x);
        assert_eq!(sound.handle_read(REG_SOUND1CNT_X), 1 << 14);

        let square2_l = 24 | (1 << 6) | (5 << 8) | (10 << 12);
        sound.handle_write(REG_SOUND2CNT_L, square2_l);
        assert_eq!(sound.handle_read(REG_SOUND2CNT_L), square2_l & !0x003f);

        let square2_h = 0x321 | (1 << 14) | (1 << 15);
        sound.handle_write(REG_SOUND2CNT_H, square2_h);
        assert_eq!(sound.handle_read(REG_SOUND2CNT_H), 1 << 14);

        sound.handle_write(REG_SOUND3CNT_H, 100 | (2 << 13) | (1 << 15));
        assert_eq!(sound.handle_read(REG_SOUND3CNT_H), (2 << 13) | (1 << 15));
        sound.handle_write(REG_SOUND3CNT_X, 0x456 | (1 << 14) | (1 << 15));
        assert_eq!(sound.handle_read(REG_SOUND3CNT_X), 1 << 14);

        sound.handle_write(REG_SOUND4CNT_L, 20 | (7 << 8) | (1 << 11) | (15 << 12));
        assert_eq!(
            sound.handle_read(REG_SOUND4CNT_L),
            (7 << 8) | (1 << 11) | (15 << 12)
        );
        sound.handle_write(REG_SOUND4CNT_H, 7 | (1 << 3) | (15 << 4) | (1 << 14) | (1 << 15));
        assert_eq!(sound.handle_read(REG_SOUND4CNT_H), 7 | (1 << 3) | (15 << 4) | (1 << 14));
    }

    #[test]
    fn sound_register_fields_use_the_full_hardware_bit_widths() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);

        sound.handle_write(REG_SOUNDCNT_L, 7 | (5 << 4));
        assert_eq!(sound.left_volume, 7);
        assert_eq!(sound.right_volume, 5);

        sound.handle_write(REG_SOUNDCNT_H, 3);
        assert_eq!(sound.dmg_volume_ratio, DMG_RATIOS[3]);

        let channel1 = 63 | (3 << 6) | (7 << 8) | (1 << 11) | (15 << 12);
        sound.handle_write(REG_SOUND1CNT_H, channel1);
        assert_eq!(sound.sqr1_length, 1.0 / 256.0);
        assert_eq!(sound.sqr1_duty, DUTY_RATIOS[3]);
        assert_eq!(sound.sqr1_step_time, 7);
        assert!(sound.sqr1_step_increase);
        assert_eq!(sound.sqr1_initial_vol, 15);

        // Keep this register-width test away from the extra length clock edge.
        sound.cycles = PSG_FRAME_SEQUENCER_STEP_CYCLES;
        sound.handle_write(REG_SOUND1CNT_X, 0x7ff | (1 << 14) | (1 << 15));
        assert_eq!(sound.sqr1_rate, 0x7ff);
        assert!(sound.sqr1_timed);
        assert_eq!(sound.sqr1_cur_vol, 15);
    }

    #[test]
    fn disabling_master_sound_resets_direct_sound_and_ignores_channel_writes() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.handle_write(REG_SOUNDCNT_H, (1 << 9) | (1 << 8));
        sound.handle_write(REG_FIFO_A_L, 0x1234);
        assert!(sound.mse);
        assert!(sound.dma_sound[0].enable_left);
        assert_eq!(sound.dma_sound[0].fifo.count(), 2);

        sound.handle_write(REG_SOUNDCNT_X, 0);
        assert!(!sound.mse);
        assert!(!sound.dma_sound[0].enable_left);
        assert_eq!(sound.dma_sound[0].fifo.count(), 0);

        // Writes to powered-down channel/FIFO registers have no effect.
        sound.handle_write(REG_SOUNDCNT_H, (1 << 9) | (1 << 8));
        sound.handle_write(REG_FIFO_A_L, 0x5678);
        assert!(!sound.dma_sound[0].enable_left);
        assert_eq!(sound.dma_sound[0].fifo.count(), 0);
    }

    #[test]
    fn direct_sound_fifo_writes_are_ignored_while_master_sound_is_disabled() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);

        sound.write_fifo(0, 0x12);
        sound.write_fifo(1, 0x34);
        assert_eq!(sound.dma_sound[0].fifo.count(), 0);
        assert_eq!(sound.dma_sound[1].fifo.count(), 0);

        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.write_fifo(0, 0x56);
        sound.write_fifo(1, 0x78);
        assert_eq!(sound.dma_sound[0].fifo.count(), 1);
        assert_eq!(sound.dma_sound[1].fifo.count(), 1);
    }

    #[test]
    fn sound_control_fifo_reset_bits_clear_only_the_selected_fifo() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);

        for value in 0..8 {
            sound.write_fifo(0, value);
            sound.write_fifo(1, value + 16);
        }
        assert_eq!(sound.dma_sound[0].fifo.count(), 8);
        assert_eq!(sound.dma_sound[1].fifo.count(), 8);

        // FIFO A reset is write-only and must not disturb FIFO B.
        sound.handle_write(REG_SOUNDCNT_H, 1 << 11);
        assert_eq!(sound.dma_sound[0].fifo.count(), 0);
        assert_eq!(sound.dma_sound[1].fifo.count(), 8);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_H) & (1 << 11), 0);

        // FIFO B has an independent reset bit.
        sound.handle_write(REG_SOUNDCNT_H, 1 << 15);
        assert_eq!(sound.dma_sound[0].fifo.count(), 0);
        assert_eq!(sound.dma_sound[1].fifo.count(), 0);
        assert_eq!(sound.handle_read(REG_SOUNDCNT_H) & (1 << 15), 0);
    }

    #[test]
    fn corrupted_direct_sound_timer_select_is_constrained_to_one_bit() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = DmaController::new(Rc::new(std::cell::Cell::new(Default::default())));
        sound.mse = true;
        sound.dma_sound[0].timer_select = usize::MAX;
        sound.dma_sound[0].fifo.write(0x5a);

        // The timer selector is a one-bit hardware field. Corrupt restored
        // values must still select timer 1 when their low bit is set.
        assert_ne!(sound.handle_read(REG_SOUNDCNT_H) & (1 << 10), 0);
        sound.handle_timer_overflow(&mut dmac, 1, 1);

        assert_eq!(sound.dma_sound[0].fifo.count(), 0);
        assert_eq!(sound.dma_sound[0].value, 0x5a);
    }

    #[test]
    fn fifo_dma_is_requested_when_remaining_count_reaches_sixteen() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;

        for _ in 0..17 {
            sound.dma_sound[0].fifo.write(0);
        }

        // The timer consumes one sample: 17 -> 16 bytes.
        sound.handle_timer_overflow(&mut dmac, 0, 1);

        assert_eq!(sound.dma_sound[0].fifo.count(), 16);
        assert!(dmac.is_active());
    }

    #[test]
    fn fifo_dma_is_not_requested_above_sixteen_remaining_bytes() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;

        for _ in 0..18 {
            sound.dma_sound[0].fifo.write(0);
        }

        // The timer consumes one sample: 18 -> 17 bytes.
        sound.handle_timer_overflow(&mut dmac, 0, 1);

        assert_eq!(sound.dma_sound[0].fifo.count(), 17);
        assert!(!dmac.is_active());
    }

    #[test]
    fn simultaneous_fifo_a_and_b_overflows_request_both_dma_channels() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;

        dmac.channels[2].dst = REG_FIFO_B;
        dmac.write_16(2, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut scheduler);

        for _ in 0..17 {
            sound.dma_sound[0].fifo.write(0x11);
            sound.dma_sound[1].fifo.write(0x22);
        }

        sound.handle_timer_overflow(&mut dmac, 0, 1);

        assert_eq!(sound.dma_sound[0].fifo.count(), 16);
        assert_eq!(sound.dma_sound[1].fifo.count(), 16);
        // Both FIFO low-water events must survive the same timer callback.
        // DMA1 (FIFO A) and DMA2 (FIFO B) are independently pending.
        assert!(dmac.is_channel_pending(1));
        assert!(dmac.is_channel_pending(2));
    }

    #[test]
    fn disabled_sound_master_does_not_consume_direct_sound_fifo_or_request_dma() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();

        for _ in 0..17 {
            sound.dma_sound[0].fifo.write(0x5a);
        }

        sound.handle_timer_overflow(&mut dmac, 0, 1);

        assert_eq!(sound.dma_sound[0].fifo.count(), 17);
        assert!(!dmac.is_active());
    }

    #[test]
    fn zero_timer_overflows_do_not_consume_fifo_or_request_dma() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;

        for value in 0..17 {
            sound.dma_sound[0].fifo.write(value);
        }

        sound.handle_timer_overflow(&mut dmac, 0, 0);

        assert_eq!(sound.dma_sound[0].fifo.count(), 17);
        assert_eq!(sound.dma_sound[0].value, 0);
        assert!(!dmac.is_active());
    }

    #[test]
    fn delayed_timer_overflows_consume_all_available_fifo_samples() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;

        for value in 0..17 {
            sound.dma_sound[0].fifo.write(value);
        }

        sound.handle_timer_overflow(&mut dmac, 0, 3);

        assert_eq!(sound.dma_sound[0].fifo.count(), 14);
        assert_eq!(sound.dma_sound[0].value, 2);
        assert!(dmac.is_active());
    }

    #[test]
    fn fifo_outputs_last_sample_until_the_first_overflow_after_emptying() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;
        sound.dma_sound[0].fifo.write(0x35);
        sound.dma_sound[0].fifo.write(0x46);

        // The second tick consumes the final available sample. Silence begins
        // on the following tick, not on the tick that empties the queue.
        sound.handle_timer_overflow(&mut dmac, 0, 2);
        assert_eq!(sound.dma_sound[0].fifo.count(), 0);
        assert_eq!(sound.dma_sound[0].value, 0x46);

        sound.handle_timer_overflow(&mut dmac, 0, 1);
        assert_eq!(sound.dma_sound[0].value, 0);
    }

    #[test]
    fn delayed_timer_overflow_fifo_underflow_outputs_silence() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;
        sound.dma_sound[0].fifo.write(0x35);
        sound.dma_sound[0].fifo.write(0x46);

        sound.handle_timer_overflow(&mut dmac, 0, 3);

        assert_eq!(sound.dma_sound[0].fifo.count(), 0);
        assert_eq!(sound.dma_sound[0].value, 0);
        assert!(dmac.is_active());
    }

    #[test]
    fn direct_sound_fifos_consume_only_on_their_independently_selected_timers() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;

        dmac.channels[2].dst = REG_FIFO_B;
        dmac.write_16(2, 10, (1 << 15) | (1 << 9) | (3 << 12), &mut scheduler);
        sound.dma_sound[0].timer_select = 0;
        sound.dma_sound[1].timer_select = 1;

        for value in 0..17 {
            sound.dma_sound[0].fifo.write(value);
            sound.dma_sound[1].fifo.write(value + 32);
        }

        sound.handle_timer_overflow(&mut dmac, 0, 1);
        assert_eq!(sound.dma_sound[0].fifo.count(), 16);
        assert_eq!(sound.dma_sound[1].fifo.count(), 17);
        assert_eq!(sound.dma_sound[0].value, 0);
        assert_eq!(sound.dma_sound[1].value, 0);

        sound.handle_timer_overflow(&mut dmac, 1, 1);
        assert_eq!(sound.dma_sound[0].fifo.count(), 16);
        assert_eq!(sound.dma_sound[1].fifo.count(), 16);
        assert_eq!(sound.dma_sound[1].value, 32);
        assert!(dmac.is_active());
    }

    #[test]
    fn envelope_edges_before_length_expiration_are_preserved_in_large_batches() {
        let mut scheduler = Scheduler::new();
        let mut batched = SoundController::new(&mut scheduler, 32_768.0);
        batched.mse = true;
        batched.sqr1_timed = true;
        batched.sqr1_length = 5.0 / 256.0;
        batched.sqr1_cur_vol = 5;
        batched.sqr1_step_time = 1;
        batched.sqr1_step_increase = true;

        let mut stepped = batched.clone();

        // Step 7's envelope edge (cycle 229,376) occurs in this interval,
        // before the fifth length clock at cycle 327,680.
        batched.advance_channels_by(300_000);
        stepped.advance_channels_by(229_376);
        stepped.advance_channels_by(70_624);

        assert_eq!(batched.sqr1_cur_vol, 6);
        assert_eq!(batched.sqr1_cur_vol, stepped.sqr1_cur_vol);
        assert_eq!(batched.sqr1_length, 1.0 / 256.0);
        assert_eq!(batched.sqr1_length, stepped.sqr1_length);
    }

    #[test]
    fn sweep_edge_before_length_expiration_is_not_lost() {
        let mut scheduler = Scheduler::new();
        let mut batched = SoundController::new(&mut scheduler, 32_768.0);
        batched.mse = true;
        batched.sqr1_timed = true;
        batched.sqr1_length = 2.0 / 256.0;
        batched.sqr1_cur_vol = 5;
        batched.sqr1_sweep_enabled = true;
        batched.sqr1_sweep_time = 1;
        batched.sqr1_sweep_shift = 1;
        batched.sqr1_sweep_shadow = 500;
        batched.sqr1_rate = 500;

        let mut stepped = batched.clone();

        // Sweep's first edge at 65,536 cycles precedes length expiration
        // at 131,072 cycles, despite both being inside this large batch.
        batched.advance_channels_by(140_000);
        stepped.advance_channels_by(65_536);
        stepped.advance_channels_by(74_464);

        assert_eq!(batched.sqr1_sweep_shadow, 750);
        assert_eq!(batched.sqr1_sweep_shadow, stepped.sqr1_sweep_shadow);
        assert_eq!(batched.sqr1_length, 0.0);
        assert_eq!(batched.sqr1_length, stepped.sqr1_length);
        assert_eq!(batched.sqr1_cur_vol, 16);
        assert_eq!(batched.sqr1_cur_vol, stepped.sqr1_cur_vol);
    }

    #[test]
    fn square2_envelope_edge_before_length_expiration_is_not_lost() {
        let mut scheduler = Scheduler::new();
        let mut batched = SoundController::new(&mut scheduler, 32_768.0);
        batched.mse = true;
        batched.sqr2_timed = true;
        batched.sqr2_length = 5.0 / 256.0;
        batched.sqr2_cur_vol = 5;
        batched.sqr2_step_time = 1;
        batched.sqr2_step_increase = true;

        let mut stepped = batched.clone();

        // The envelope edge at cycle 229,376 occurs before the fifth
        // length edge at 327,680, both relative to this batched interval.
        batched.advance_channels_by(300_000);
        stepped.advance_channels_by(229_376);
        stepped.advance_channels_by(70_624);

        assert_eq!(batched.sqr2_cur_vol, 6);
        assert_eq!(batched.sqr2_cur_vol, stepped.sqr2_cur_vol);
        assert_eq!(batched.sqr2_length, 1.0 / 256.0);
        assert_eq!(batched.sqr2_length, stepped.sqr2_length);
    }

    #[test]
    fn noise_envelope_edge_before_length_expiration_is_not_lost() {
        let mut scheduler = Scheduler::new();
        let mut batched = SoundController::new(&mut scheduler, 32_768.0);
        batched.mse = true;
        batched.noise_active = true;
        batched.noise_timed = true;
        batched.noise_length = 5.0 / 256.0;
        batched.noise_cur_vol = 5;
        batched.noise_step_time = 1;
        batched.noise_step_increase = true;

        let mut stepped = batched.clone();

        // The envelope edge at cycle 229,376 precedes the fifth length
        // clock at cycle 327,680, even though both occur in the large batch.
        batched.advance_channels_by(400_000);
        stepped.advance_channels_by(229_376);
        stepped.advance_channels_by(170_624);

        assert_eq!(batched.noise_cur_vol, 6);
        assert_eq!(batched.noise_cur_vol, stepped.noise_cur_vol);
        assert_eq!(batched.noise_length, 0.0);
        assert_eq!(batched.noise_length, stepped.noise_length);
        assert!(!batched.noise_active);
        assert!(!stepped.noise_active);
    }

    #[test]
    fn envelope_cannot_reactivate_a_channel_after_length_expiration() {
        let mut scheduler = Scheduler::new();
        let mut batched = SoundController::new(&mut scheduler, 32_768.0);
        batched.mse = true;
        batched.sqr1_timed = true;
        batched.sqr1_length = 4.0 / 256.0;
        batched.sqr1_cur_vol = 5;
        batched.sqr1_step_time = 1;
        batched.sqr1_step_increase = true;

        let mut stepped = batched.clone();
        batched.advance_channels_by(300_000);
        stepped.advance_channels_by(229_376);
        stepped.advance_channels_by(70_624);

        assert_eq!(batched.sqr1_cur_vol, 16);
        assert_eq!(batched.sqr1_cur_vol, stepped.sqr1_cur_vol);
        assert_eq!(batched.sqr1_length, 0.0);
        assert_eq!(batched.sqr1_length, stepped.sqr1_length);
    }

    #[test]
    fn length_expiration_edge_count_rejects_invalid_lengths() {
        for length in [
            0.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            assert_eq!(
                elapsed_clock_edges_before_length_expiration(
                    0,
                    1_000_000,
                    262_144,
                    PSG_ENVELOPE_FIRST_EDGE,
                    length,
                ),
                0,
                "invalid channel length {length:?} must not clock its envelope",
            );
        }
    }

    #[test]
    fn sequencer_edges_stop_at_length_expiration_for_all_phase_offsets() {
        fn reference_edges_before_expiration(
            previous_cycles: usize,
            elapsed_cycles: usize,
            edge_period: usize,
            first_edge_offset: usize,
            length: f32,
        ) -> usize {
            let length_clocks = (length * 256.0).ceil() as usize;
            if length_clocks == 0 {
                return 0;
            }

            let first_length_edge =
                PSG_LENGTH_CLOCK_PERIOD - previous_cycles % PSG_LENGTH_CLOCK_PERIOD;
            let expiration = first_length_edge
                + (length_clocks - 1) * PSG_LENGTH_CLOCK_PERIOD;
            let phase = previous_cycles % edge_period;
            let offset = first_edge_offset % edge_period;
            let mut next_edge = (offset + edge_period - phase) % edge_period;
            if next_edge == 0 {
                next_edge = edge_period;
            }

            let mut count = 0;
            while next_edge <= elapsed_cycles && next_edge < expiration {
                count += 1;
                next_edge += edge_period;
            }
            count
        }

        // Include boundaries immediately before/after each frame-sequencer
        // step and timestamps close to usize wraparound.
        let phases = [
            0,
            1,
            PSG_FRAME_SEQUENCER_STEP_CYCLES - 1,
            PSG_FRAME_SEQUENCER_STEP_CYCLES,
            PSG_LENGTH_CLOCK_PERIOD - 1,
            PSG_LENGTH_CLOCK_PERIOD,
            PSG_ENVELOPE_FIRST_EDGE - 1,
            PSG_ENVELOPE_FIRST_EDGE,
            usize::MAX - 1_000,
        ];
        let lengths = [1.0 / 256.0, 2.0 / 256.0, 5.0 / 256.0, 64.0 / 256.0];
        let elapsed_intervals = [1, 32_768, 65_536, 300_000, 1_000_000];
        let clocks = [
            (262_144, PSG_ENVELOPE_FIRST_EDGE),
            (524_288, PSG_ENVELOPE_FIRST_EDGE),
            (131_072, PSG_SWEEP_FIRST_EDGE),
            (262_144, PSG_SWEEP_FIRST_EDGE),
        ];

        for previous in phases {
            for length in lengths {
                for elapsed in elapsed_intervals {
                    for (period, offset) in clocks {
                        let actual = elapsed_clock_edges_before_length_expiration(
                            previous, elapsed, period, offset, length,
                        );
                        let expected = reference_edges_before_expiration(
                            previous, elapsed, period, offset, length,
                        );
                        assert_eq!(
                            actual, expected,
                            "phase={previous}, elapsed={elapsed}, period={period}, offset={offset}, length={length}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fifo_dma_trigger_uses_the_fifo_selected_timer() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        let mut dmac = make_dmac();
        sound.mse = true;
        sound.dma_sound[0].timer_select = 1;

        for _ in 0..17 {
            sound.dma_sound[0].fifo.write(0);
        }

        sound.handle_timer_overflow(&mut dmac, 0, 1);
        assert_eq!(sound.dma_sound[0].fifo.count(), 17);
        assert!(!dmac.is_active());

        sound.handle_timer_overflow(&mut dmac, 1, 1);
        assert_eq!(sound.dma_sound[0].fifo.count(), 16);
        assert!(dmac.is_active());
    }
    #[test]
    fn psg_shared_frame_sequencer_orders_length_sweep_and_envelope_edges() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.mse = true;

        // Wave length clocks on steps 2, 4, 6 and 0 (the eighth elapsed step).
        sound.wave_active = true;
        sound.wave_timed = true;
        sound.wave_length = 10.0 / 256.0;

        // Square 1 sweep clocks on steps 2 and 6; its envelope clocks on step 7.
        sound.sqr1_sweep_enabled = true;
        sound.sqr1_sweep_time = 1;
        sound.sqr1_sweep_shift = 1;
        sound.sqr1_sweep_shadow = 256;
        sound.sqr1_rate = 256;
        sound.sqr1_cur_vol = 4;
        sound.sqr1_step_time = 1;
        sound.sqr1_step_increase = true;

        for step in 1..=8 {
            sound.advance_channels_by(PSG_FRAME_SEQUENCER_STEP_CYCLES);
            match step {
                2 => assert_eq!(sound.sqr1_rate, 384, "sweep must clock on step 2"),
                6 => assert_eq!(sound.sqr1_rate, 576, "sweep must clock again on step 6"),
                7 => assert_eq!(sound.sqr1_cur_vol, 5, "envelope must clock on step 7"),
                _ => {}
            }
        }

        assert_eq!(
            sound.wave_length,
            6.0 / 256.0,
            "length must clock on steps 2, 4, 6 and 0",
        );
    }

    #[test]
    fn all_psg_channels_apply_trigger_length_extra_clock_consistently() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);

        // At cycle zero, the next frame-sequencer step is step 1, which
        // does not clock length. Triggering with length enabled therefore
        // applies exactly one immediate extra length clock.
        sound.handle_write(REG_SOUND1CNT_H, 44);
        sound.handle_write(REG_SOUND1CNT_X, (1 << 14) | (1 << 15));

        sound.handle_write(REG_SOUND2CNT_L, 44);
        sound.handle_write(REG_SOUND2CNT_H, (1 << 14) | (1 << 15));

        sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
        sound.handle_write(REG_SOUND3CNT_H, 236);
        sound.handle_write(REG_SOUND3CNT_X, (1 << 14) | (1 << 15));

        sound.handle_write(REG_SOUND4CNT_L, 44);
        sound.handle_write(REG_SOUND4CNT_H, (1 << 14) | (1 << 15));

        let expected = 19.0 / 256.0;
        assert_eq!(sound.sqr1_length, expected, "square 1");
        assert_eq!(sound.sqr2_length, expected, "square 2");
        assert_eq!(sound.wave_length, expected, "wave");
        assert_eq!(sound.noise_length, expected, "noise");
        assert!(sound.wave_active);
        assert!(sound.noise_active);
    }

    #[test]
    fn all_psg_channels_skip_extra_length_clock_before_length_step() {
        let mut scheduler = Scheduler::new();
        let mut sound = SoundController::new(&mut scheduler, 32_768.0);
        sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        sound.cycles = PSG_FRAME_SEQUENCER_STEP_CYCLES;

        sound.handle_write(REG_SOUND1CNT_H, 44);
        sound.handle_write(REG_SOUND1CNT_X, (1 << 14) | (1 << 15));

        sound.handle_write(REG_SOUND2CNT_L, 44);
        sound.handle_write(REG_SOUND2CNT_H, (1 << 14) | (1 << 15));

        sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
        sound.handle_write(REG_SOUND3CNT_H, 236);
        sound.handle_write(REG_SOUND3CNT_X, (1 << 14) | (1 << 15));

        sound.handle_write(REG_SOUND4CNT_L, 44);
        sound.handle_write(REG_SOUND4CNT_H, (1 << 14) | (1 << 15));

        let expected = 20.0 / 256.0;
        assert_eq!(sound.sqr1_length, expected, "square 1");
        assert_eq!(sound.sqr2_length, expected, "square 2");
        assert_eq!(sound.wave_length, expected, "wave");
        assert_eq!(sound.noise_length, expected, "noise");
    }

    #[test]
    fn psg_channel_state_is_independent_of_audio_sync_batch_partitioning() {
        fn configured_sound() -> SoundController {
            let mut scheduler = Scheduler::new();
            let mut sound = SoundController::new(&mut scheduler, 32_768.0);
            sound.handle_write(REG_SOUNDCNT_X, 1 << 7);

            sound.handle_write(REG_SOUND1CNT_L, (1 << 4) | 1);
            sound.handle_write(REG_SOUND1CNT_H, (1 << 11) | (8 << 12));
            sound.handle_write(REG_SOUND1CNT_X, 100 | (1 << 14) | (1 << 15));

            sound.handle_write(REG_SOUND2CNT_L, (1 << 11) | (9 << 12));
            sound.handle_write(REG_SOUND2CNT_H, 520 | (1 << 14) | (1 << 15));

            sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
            sound.handle_write(REG_SOUND3CNT_H, 180);
            sound.handle_write(REG_SOUND3CNT_X, 300 | (1 << 14) | (1 << 15));

            sound.handle_write(REG_SOUND4CNT_L, (1 << 11) | (7 << 12));
            sound.handle_write(REG_SOUND4CNT_H, 3 | (1 << 14) | (1 << 15));
            sound
        }

        let mut batched = configured_sound();
        let mut fragmented = configured_sound();
        const TOTAL_CYCLES: usize = 500_003;

        batched.advance_channels_by(TOTAL_CYCLES);
        let mut remaining = TOTAL_CYCLES;
        let mut chunk = 1_009;
        while remaining != 0 {
            let elapsed = chunk.min(remaining);
            fragmented.advance_channels_by(elapsed);
            remaining -= elapsed;
            chunk = (chunk * 73) % 4_093 + 1;
        }

        assert_eq!(batched.cycles, fragmented.cycles);
        assert_eq!(batched.sqr1_phase_cycles, fragmented.sqr1_phase_cycles);
        assert_eq!(batched.sqr2_phase_cycles, fragmented.sqr2_phase_cycles);
        assert_eq!(batched.wave_phase_cycles, fragmented.wave_phase_cycles);
        assert_eq!(batched.noise_phase_cycles, fragmented.noise_phase_cycles);
        assert_eq!(batched.noise_lfsr, fragmented.noise_lfsr);
        assert_eq!(batched.noise_output_high, fragmented.noise_output_high);
        assert_eq!(batched.sqr1_sweep_shadow, 505, "four non-overflowing sweep clocks must be applied");
        assert_eq!(batched.sqr1_sweep_shadow, fragmented.sqr1_sweep_shadow);
        assert_eq!(batched.sqr1_rate, fragmented.sqr1_rate);
        assert_eq!(batched.sqr1_cur_vol, fragmented.sqr1_cur_vol);
        assert_eq!(batched.sqr2_cur_vol, fragmented.sqr2_cur_vol);
        assert_eq!(batched.noise_cur_vol, fragmented.noise_cur_vol);
        assert_eq!(batched.sqr1_length, fragmented.sqr1_length);
        assert_eq!(batched.sqr2_length, fragmented.sqr2_length);
        assert_eq!(batched.wave_length, fragmented.wave_length);
        assert_eq!(batched.noise_length, fragmented.noise_length);
        assert_eq!(batched.wave_active, fragmented.wave_active);
        assert_eq!(batched.noise_active, fragmented.noise_active);
    }


    #[test]
    fn psg_register_writes_at_sequencer_boundaries_match_cycle_reference() {
        fn configured_sound() -> SoundController {
            let mut scheduler = Scheduler::new();
            let mut sound = SoundController::new(&mut scheduler, 32_768.0);
            sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
            sound.handle_write(REG_SOUND1CNT_L, (1 << 4) | 1);
            sound.handle_write(REG_SOUND1CNT_H, (1 << 11) | (8 << 12));
            sound.handle_write(REG_SOUND1CNT_X, 1800 | (1 << 14) | (1 << 15));
            sound.handle_write(REG_SOUND2CNT_L, (1 << 11) | (9 << 12));
            sound.handle_write(REG_SOUND2CNT_H, 520 | (1 << 14) | (1 << 15));
            sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
            sound.handle_write(REG_SOUND3CNT_H, 236);
            sound.handle_write(REG_SOUND3CNT_X, 300 | (1 << 14) | (1 << 15));
            sound.handle_write(REG_SOUND4CNT_L, (1 << 11) | (7 << 12));
            sound.handle_write(REG_SOUND4CNT_H, 3 | (1 << 14) | (1 << 15));
            sound
        }

        fn advance_pair(
            batched: &mut SoundController,
            reference: &mut SoundController,
            cycles: usize,
        ) {
            batched.advance_channels_by(cycles);
            for _ in 0..cycles {
                reference.advance_channels_by(1);
            }
        }

        let mut batched = configured_sound();
        let mut reference = configured_sound();

        // Change sweep immediately before its first edge, then retrigger and
        // change envelope/length controls on later shared-sequencer boundaries.
        advance_pair(&mut batched, &mut reference, 65_535);
        batched.handle_write(REG_SOUND1CNT_L, (2 << 4) | 2);
        reference.handle_write(REG_SOUND1CNT_L, (2 << 4) | 2);

        advance_pair(&mut batched, &mut reference, 1);
        batched.handle_write(REG_SOUND1CNT_X, 900 | (1 << 14) | (1 << 15));
        reference.handle_write(REG_SOUND1CNT_X, 900 | (1 << 14) | (1 << 15));

        advance_pair(&mut batched, &mut reference, 163_840);
        batched.handle_write(REG_SOUND1CNT_H, (1 << 11) | (6 << 12));
        reference.handle_write(REG_SOUND1CNT_H, (1 << 11) | (6 << 12));

        advance_pair(&mut batched, &mut reference, 32_768);
        batched.handle_write(REG_SOUND2CNT_H, 760 | (1 << 14) | (1 << 15));
        reference.handle_write(REG_SOUND2CNT_H, 760 | (1 << 14) | (1 << 15));
        batched.handle_write(REG_SOUND3CNT_X, 420 | (1 << 14) | (1 << 15));
        reference.handle_write(REG_SOUND3CNT_X, 420 | (1 << 14) | (1 << 15));

        advance_pair(&mut batched, &mut reference, 229_376);

        assert_eq!(batched.cycles, reference.cycles);
        assert_eq!(batched.sqr1_phase_cycles, reference.sqr1_phase_cycles);
        assert_eq!(batched.sqr2_phase_cycles, reference.sqr2_phase_cycles);
        assert_eq!(batched.wave_phase_cycles, reference.wave_phase_cycles);
        assert_eq!(batched.noise_phase_cycles, reference.noise_phase_cycles);
        assert_eq!(batched.sqr1_sweep_cycles, reference.sqr1_sweep_cycles);
        assert_eq!(batched.sqr1_sweep_shadow, reference.sqr1_sweep_shadow);
        assert_eq!(batched.sqr1_sweep_enabled, reference.sqr1_sweep_enabled);
        assert_eq!(batched.sqr1_sweep_negate_used, reference.sqr1_sweep_negate_used);
        assert_eq!(batched.sqr1_rate, reference.sqr1_rate);
        assert_eq!(batched.sqr1_cur_vol, reference.sqr1_cur_vol);
        assert_eq!(batched.sqr2_cur_vol, reference.sqr2_cur_vol);
        assert_eq!(batched.noise_cur_vol, reference.noise_cur_vol);
        assert_eq!(batched.sqr1_length, reference.sqr1_length);
        assert_eq!(batched.sqr2_length, reference.sqr2_length);
        assert_eq!(batched.wave_length, reference.wave_length);
        assert_eq!(batched.noise_length, reference.noise_length);
        assert_eq!(batched.noise_lfsr, reference.noise_lfsr);
        assert_eq!(batched.noise_output_high, reference.noise_output_high);
        assert_eq!(batched.wave_active, reference.wave_active);
        assert_eq!(batched.noise_active, reference.noise_active);
    }

    #[test]
    fn psg_sequencer_batch_matches_one_cycle_reference_across_sweep_overflow() {
        fn configured_sound() -> SoundController {
            let mut scheduler = Scheduler::new();
            let mut sound = SoundController::new(&mut scheduler, 32_768.0);
            sound.handle_write(REG_SOUNDCNT_X, 1 << 7);

            // A sweep overflow occurs on the first step-2 edge. The channel's
            // length divider must nevertheless continue, while envelope
            // updates must stop once sweep disables the channel.
            sound.handle_write(REG_SOUND1CNT_L, (1 << 4) | 1);
            sound.handle_write(REG_SOUND1CNT_H, (1 << 11) | (8 << 12));
            sound.handle_write(REG_SOUND1CNT_X, 1800 | (1 << 14) | (1 << 15));

            sound.handle_write(REG_SOUND2CNT_L, (1 << 11) | (9 << 12));
            sound.handle_write(REG_SOUND2CNT_H, 520 | (1 << 14) | (1 << 15));

            sound.handle_write(REG_SOUND3CNT_L, 1 << 7);
            sound.handle_write(REG_SOUND3CNT_H, 236);
            sound.handle_write(REG_SOUND3CNT_X, 300 | (1 << 14) | (1 << 15));

            sound.handle_write(REG_SOUND4CNT_L, (1 << 11) | (7 << 12));
            sound.handle_write(REG_SOUND4CNT_H, 3 | (1 << 14) | (1 << 15));
            sound
        }

        let mut batched = configured_sound();
        let mut cycle_reference = configured_sound();
        const TOTAL_CYCLES: usize = 1_100_003;

        batched.advance_channels_by(TOTAL_CYCLES);
        for _ in 0..TOTAL_CYCLES {
            cycle_reference.advance_channels_by(1);
        }

        assert_eq!(batched.cycles, cycle_reference.cycles);
        assert_eq!(batched.sqr1_phase_cycles, cycle_reference.sqr1_phase_cycles);
        assert_eq!(batched.sqr2_phase_cycles, cycle_reference.sqr2_phase_cycles);
        assert_eq!(batched.wave_phase_cycles, cycle_reference.wave_phase_cycles);
        assert_eq!(batched.noise_phase_cycles, cycle_reference.noise_phase_cycles);
        assert_eq!(batched.noise_lfsr, cycle_reference.noise_lfsr);
        assert_eq!(batched.noise_output_high, cycle_reference.noise_output_high);
        assert_eq!(batched.sqr1_sweep_shadow, cycle_reference.sqr1_sweep_shadow);
        assert_eq!(batched.sqr1_rate, cycle_reference.sqr1_rate);
        assert_eq!(batched.sqr1_cur_vol, 16, "sweep overflow disables square 1");
        assert_eq!(batched.sqr1_cur_vol, cycle_reference.sqr1_cur_vol);
        assert_eq!(batched.sqr1_length, cycle_reference.sqr1_length);
        assert_eq!(batched.sqr2_cur_vol, cycle_reference.sqr2_cur_vol);
        assert_eq!(batched.noise_cur_vol, cycle_reference.noise_cur_vol);
        assert_eq!(batched.sqr2_length, cycle_reference.sqr2_length);
        assert_eq!(batched.wave_length, cycle_reference.wave_length);
        assert_eq!(batched.noise_length, cycle_reference.noise_length);
        assert_eq!(batched.wave_active, cycle_reference.wave_active);
        assert_eq!(batched.noise_active, cycle_reference.noise_active);
    }


}

#[cfg(test)]
mod psg_frame_sequencer_math_tests {
    use super::elapsed_clock_edges_at_offset;

    #[test]
    fn offset_sequencer_edge_count_matches_cycle_by_cycle_reference() {
        // Sweep, envelope and length dividers use different phase offsets but
        // share the same absolute APU cycle timeline. Compare the O(1) edge
        // counter with a deliberately simple per-cycle reference.
        let periods = [1usize, 2, 3, 7, 32_768, 65_536];
        for period in periods {
            let offsets = [0, period / 3, period / 2, period.saturating_sub(1)];
            let previous_values = [
                0usize,
                1,
                period.saturating_sub(1),
                period,
                period.saturating_mul(3).saturating_add(5),
                usize::MAX - 17,
                usize::MAX,
            ];
            let elapsed_values = [0usize, 1, period.saturating_sub(1), period, period + 1, period * 3 + 11];

            for offset in offsets {
                for previous in previous_values {
                    for elapsed in elapsed_values {
                        let actual = elapsed_clock_edges_at_offset(
                            previous, elapsed, period, offset,
                        );
                        let mut expected = 0;
                        for delta in 1..=elapsed {
                            let phase = ((previous % period) + (delta % period)) % period;
                            if phase == offset % period {
                                expected += 1;
                            }
                        }
                        assert_eq!(
                            actual, expected,
                            "period={period}, offset={offset}, previous={previous}, elapsed={elapsed}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod psg_length_expiration_math_tests {
    use super::{
        elapsed_clock_edges_before_length_expiration, PSG_LENGTH_CLOCK_PERIOD,
    };

    #[test]
    fn envelope_and_sweep_edges_stop_at_the_exact_length_expiration_boundary() {
        let edge_periods = [65_536usize, 262_144];
        let offsets = [65_536usize, 229_376usize];
        // Keep the cycle-by-cycle oracle bounded while still crossing several
        // length edges from different frame-sequencer phases.
        let lengths = [1.0_f32 / 256.0, 2.0 / 256.0, 3.0 / 256.0];
        let starts = [0usize, 65_535, 229_375];

        for edge_period in edge_periods {
            for offset in offsets {
                for length in lengths {
                    for previous in starts {
                        let remaining_clocks = (length * 256.0).ceil() as usize;
                        let first_length_edge = PSG_LENGTH_CLOCK_PERIOD
                            - previous % PSG_LENGTH_CLOCK_PERIOD;
                        let expiration_delta = first_length_edge
                            + (remaining_clocks - 1) * PSG_LENGTH_CLOCK_PERIOD;
                        for elapsed in [
                            0,
                            1,
                            expiration_delta.saturating_sub(1),
                            expiration_delta,
                            expiration_delta.saturating_add(1),
                            expiration_delta.saturating_add(edge_period * 3),
                        ] {
                            let actual = elapsed_clock_edges_before_length_expiration(
                                previous, elapsed, edge_period, offset, length,
                            );
                            let mut expected = 0;
                            let mut remaining = remaining_clocks;
                            for delta in 1..=elapsed {
                                if delta % PSG_LENGTH_CLOCK_PERIOD
                                    == (PSG_LENGTH_CLOCK_PERIOD
                                        - previous % PSG_LENGTH_CLOCK_PERIOD)
                                        % PSG_LENGTH_CLOCK_PERIOD
                                {
                                    remaining -= 1;
                                    if remaining == 0 {
                                        break;
                                    }
                                }
                                let phase = ((previous % edge_period)
                                    + (delta % edge_period))
                                    % edge_period;
                                if phase == offset % edge_period {
                                    expected += 1;
                                }
                            }
                            assert_eq!(
                                actual, expected,
                                "period={edge_period}, offset={offset}, length={length}, previous={previous}, elapsed={elapsed}"
                            );
                        }
                    }
                }
            }
        }
    }
}
