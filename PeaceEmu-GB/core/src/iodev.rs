use std::cmp;
use std::sync::Mutex;

use arm7tdmi::memory::{Addr, BusIO, DebugRead};

use super::dma::DmaController;
use super::gpu::regs::GpuMemoryMappedIO;
use super::gpu::regs::WindowFlags;
use super::gpu::*;
use super::interrupt::{signal_irq, Interrupt, InterruptConnect, InterruptController, SharedInterruptFlags};
use super::keypad;
use super::mgba_debug::DebugPort;
use super::sched::{ApuEvent, EventType, Scheduler, SchedulerConnect, SharedScheduler};
use super::sound::SoundController;
use super::sysbus::SysBusPtr;
use super::timer::Timers;

use serde::{Deserialize, Serialize};

/// Game Boy Advance CPU clock frequency in hertz.
pub const GBA_CPU_CLOCK_HZ: u32 = 16_777_216;

use self::consts::*;

const DEFAULT_EXTENDED_WAITCNT: u32 = 0x0d00_0020;

fn default_gpio_external_inputs() -> u8 { 0x0f }
fn default_multiplayer_si_terminal() -> bool { true }
fn default_uart_cts_ready() -> bool { false }

/// Process-wide callback identity allocator. UART callback tokens are deliberately
/// not serialized: a callback queued before a save-state restore must never acquire
/// the same identity as a frame started after that restore.
static UART_TX_GENERATION_COUNTER: Mutex<u64> = Mutex::new(0);

fn next_uart_tx_generation() -> u64 {
    let mut generation = UART_TX_GENERATION_COUNTER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *generation = generation.wrapping_add(1);
    if *generation == 0 {
        *generation = 1;
    }
    *generation
}

/// A UART frame represented as electrical line levels, least-significant data bit first.
/// The host link adapter clocks these levels using the rational CPU-cycle period
/// returned by `GameBoyAdvance::uart_bit_period_cpu_cycles`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UartFrame {
    bits: [bool; 11],
    len: u8,
}

/// Drift-free integer-cycle clock for UART bit periods.
///
/// The GBA CPU clock is not an integer multiple of every supported baud rate.
/// This accumulator distributes fractional cycles across successive bit periods
/// so the total elapsed cycles remain equal to the exact rational duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UartBitClock {
    cpu_hz: u64,
    baud: u64,
    remainder: u64,
}

impl UartBitClock {
    /// Create a bit clock from the CPU frequency and UART baud rate.
    pub fn new(cpu_hz: u32, baud: u32) -> Option<Self> {
        if cpu_hz == 0 || baud == 0 || baud > cpu_hz {
            return None;
        }
        Some(Self { cpu_hz: cpu_hz as u64, baud: baud as u64, remainder: 0 })
    }

    /// Restore a bit clock from a previously saved fractional remainder.
    /// The remainder must be smaller than the baud divisor.
    pub fn new_with_remainder(cpu_hz: u32, baud: u32, remainder: u32) -> Option<Self> {
        let mut clock = Self::new(cpu_hz, baud)?;
        if remainder >= baud {
            return None;
        }
        clock.remainder = remainder as u64;
        Some(clock)
    }

    /// Advance one bit and return the integer CPU cycles until its next edge.
    /// Across N calls, the returned periods sum to floor(N * cpu_hz / baud).
    #[inline]
    pub fn next_bit_cycles(&mut self) -> u32 {
        let accumulated = self.remainder + self.cpu_hz;
        let cycles = accumulated / self.baud;
        self.remainder = accumulated % self.baud;
        cycles as u32
    }

    /// Advance a complete frame and return its exact integer CPU-cycle duration.
    ///
    /// Unlike multiplying a rounded single-bit period, this carries the
    /// fractional remainder across frame boundaries. Host adapters can use it
    /// when they schedule whole UART frames rather than individual bit edges.
    #[inline]
    pub fn next_frame_cycles(&mut self, bit_count: u32) -> u64 {
        let accumulated =
            self.remainder as u128 + self.cpu_hz as u128 * bit_count as u128;
        let cycles = accumulated / self.baud as u128;
        self.remainder = (accumulated % self.baud as u128) as u64;
        cycles as u64
    }

    /// Fractional remainder retained for deterministic save/restore by a host adapter.
    #[inline]
    pub fn remainder(&self) -> u32 { self.remainder as u32 }
}

/// Errors detected while decoding a sampled UART frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UartFrameError {
    InvalidDataWidth,
    InvalidLength,
    StartBitHigh,
    ParityMismatch,
    StopBitLow,
}

impl UartFrame {
    /// Build a start/data/optional-parity/stop frame. `odd_parity` is true
    /// for odd parity and false for even parity.
    pub fn encode(data: u8, data_bits: u8, odd_parity: Option<bool>) -> Option<Self> {
        if data_bits != 7 && data_bits != 8 {
            return None;
        }

        let mask = if data_bits == 7 { 0x7f } else { 0xff };
        let data = data & mask;
        let mut frame = Self { bits: [true; 11], len: 0 };
        frame.push(false); // Start bit.
        for bit_index in 0..data_bits {
            frame.push(data & (1 << bit_index) != 0);
        }
        if let Some(odd) = odd_parity {
            let even_parity_bit = data.count_ones() & 1 != 0;
            frame.push(if odd { !even_parity_bit } else { even_parity_bit });
        }
        frame.push(true); // Stop bit / idle level.
        Some(frame)
    }

    #[inline]
    fn push(&mut self, level: bool) {
        self.bits[self.len as usize] = level;
        self.len += 1;
    }

    /// Number of bit periods in this frame.
    pub fn bit_count(&self) -> usize { self.len as usize }

    /// The complete start-to-stop line-level sequence.
    pub fn bits(&self) -> &[bool] { &self.bits[..self.len as usize] }

    /// Decode sampled line levels and validate start, parity and stop bits.
    pub fn decode(
        bits: &[bool],
        data_bits: u8,
        odd_parity: Option<bool>,
    ) -> Result<u8, UartFrameError> {
        if data_bits != 7 && data_bits != 8 {
            return Err(UartFrameError::InvalidDataWidth);
        }
        let expected_len = 1 + data_bits as usize + usize::from(odd_parity.is_some()) + 1;
        if bits.len() != expected_len {
            return Err(UartFrameError::InvalidLength);
        }
        if bits[0] {
            return Err(UartFrameError::StartBitHigh);
        }

        let mut data = 0u8;
        for bit_index in 0..data_bits as usize {
            if bits[bit_index + 1] {
                data |= 1 << bit_index;
            }
        }

        let mut stop_index = 1 + data_bits as usize;
        if let Some(odd) = odd_parity {
            let even_parity_bit = data.count_ones() & 1 != 0;
            let expected_parity = if odd { !even_parity_bit } else { even_parity_bit };
            if bits[stop_index] != expected_parity {
                return Err(UartFrameError::ParityMismatch);
            }
            stop_index += 1;
        }
        if !bits[stop_index] {
            return Err(UartFrameError::StopBitLow);
        }
        Ok(data)
    }
}

const INTERRUPT_REGISTER_MASK: u16 = 0x3fff;
const WAITCNT_WRITABLE_MASK: u16 = 0x5fff;

#[inline]
fn mask_waitcnt_write(value: u16) -> u16 {
    value & WAITCNT_WRITABLE_MASK
}

#[inline]
fn mask_extended_waitcnt_low(value: u16) -> u16 {
    value & 0x002f
}

#[inline]
fn mask_extended_waitcnt_high(value: u16) -> u16 {
    // Bits 24-27 control EWRAM timing; bits 28-31 are undocumented but
    // documented as read/write-able by GBATEK. Bits 16-23 are unused.
    value & 0xff00
}
fn default_extended_waitcnt() -> u32 { DEFAULT_EXTENDED_WAITCNT }

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum HaltState {
    Running,
    Halt, // In Halt mode, the CPU is paused as long as (IE AND IF)=0.
    Stop(u16), // Last KEYINPUT sample, used to detect a new keypad interrupt while clocks are stopped.
}


/// Register and completion state for the GBA JOYBUS slave endpoint.
/// Host command timing and connection state deliberately remain outside the core.
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct JoyBusController {
    control: u16,
    receive: u32,
    transmit: u32,
    status: u16,
}

impl Default for JoyBusController {
    fn default() -> Self { Self { control: 0, receive: 0, transmit: 0, status: 0 } }
}

impl JoyBusController {
    // Nintendo's AGB Programming Manual specifies JOYCNT bit 5 as the JOYBUS IRQ enable.
    const IRQ_ENABLE: u16 = 1 << 5;
    const COMPLETION_FLAGS: u16 = 0x0007;
    const STATUS_WRITABLE: u16 = 0x0030;

    fn read_register(&self, addr: Addr) -> u16 {
        match addr {
            REG_JOYCNT => self.control,
            REG_JOY_RECV => self.receive as u16,
            REG_JOY_RECV_H => (self.receive >> 16) as u16,
            REG_JOY_TRANS => self.transmit as u16,
            REG_JOY_TRANS_H => (self.transmit >> 16) as u16,
            REG_JOYSTAT => self.status,
            _ => 0,
        }
    }

    fn write_register(&mut self, addr: Addr, value: u16) {
        match addr {
            REG_JOYCNT => {
                self.control = (self.control & !Self::IRQ_ENABLE) | (value & Self::IRQ_ENABLE);
                self.control &= !(value & Self::COMPLETION_FLAGS);
            }
            REG_JOY_RECV => self.receive = (self.receive & 0xffff_0000) | value as u32,
            REG_JOY_RECV_H => self.receive = (self.receive & 0x0000_ffff) | ((value as u32) << 16),
            REG_JOY_TRANS => self.transmit = (self.transmit & 0xffff_0000) | value as u32,
            REG_JOY_TRANS_H => self.transmit = (self.transmit & 0x0000_ffff) | ((value as u32) << 16),
            REG_JOYSTAT => self.status = (self.status & !Self::STATUS_WRITABLE) | (value & Self::STATUS_WRITABLE),
            _ => {}
        }
    }

    fn read_receive_word(&mut self) -> u32 {
        self.status &= !(1 << 3);
        self.receive
    }

    fn write_transmit_word(&mut self, value: u32) {
        self.transmit = value;
        self.status |= 1 << 1;
    }

    fn execute_host_command(&mut self, command: u8, payload: [u8; 4]) -> Option<([u8; 5], usize, bool)> {
        let mut response = [0; 5];
        let (len, request_irq) = match command {
            0xff => {
                self.control |= 1;
                response[0] = 0x00; response[1] = 0x04; response[2] = self.status as u8;
                (3, self.control & Self::IRQ_ENABLE != 0)
            }
            0x00 => {
                response[0] = 0x00; response[1] = 0x04; response[2] = self.status as u8;
                (3, false)
            }
            0x15 => {
                self.receive = u32::from_le_bytes(payload);
                self.control |= 1 << 1;
                self.status |= 1 << 3;
                response[0] = self.status as u8;
                (1, self.control & Self::IRQ_ENABLE != 0)
            }
            0x14 => {
                response[..4].copy_from_slice(&self.transmit.to_le_bytes());
                response[4] = self.status as u8;
                self.status &= !(1 << 1);
                self.control |= 1 << 2;
                (5, self.control & Self::IRQ_ENABLE != 0)
            }
            _ => return None,
        };
        Some((response, len, request_irq))
    }
}

/// Runtime state for the GBA serial port. Serialized separately by the outer
/// save-state format so legacy IoDevices bincode layouts remain unchanged.
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct SerialController {
    data32: u32,
    data8: u8,
    // SIOMLT_SEND shares the SIODATA8 address in multiplayer mode.
    multi_send: u16,
    // SIOMULTI0..3 receive/result registers, initialized to the idle bus value.
    multi_data: [u16; 4],
    control: u16,
    rcnt: u16,
    transfer_active: bool,
    // These are driven by the host link endpoint and are deliberately excluded
    // from save states, like GPIO input levels.
    #[serde(skip, default = "default_multiplayer_si_terminal")]
    multiplayer_si_terminal: bool,
    #[serde(skip)]
    multiplayer_sd_terminal: bool,
    multiplayer_player_id: Option<u8>,
    multiplayer_error: bool,
    uart_tx_data: u8,
    uart_rx_data: u8,
    uart_tx_full: bool,
    uart_tx_in_flight: bool,
    // Runtime-only identity for host callbacks; not part of hardware save states.
    #[serde(skip)]
    uart_tx_generation: u64,
    uart_rx_ready: bool,
    uart_error: bool,
    uart_tx_fifo: [u8; 4],
    uart_tx_len: u8,
    uart_rx_fifo: [u8; 4],
    uart_rx_len: u8,
    // Fractional CPU-cycle remainder carried between scheduled UART frames.
    uart_tx_clock_remainder: u32,
    uart_tx_clock_baud: u32,
    #[serde(skip, default = "default_uart_cts_ready")]
    uart_cts_ready: bool,
    // External pin levels are supplied by the host/link endpoint, not hardware state.
    #[serde(skip, default = "default_gpio_external_inputs")]
    gpio_external_inputs: u8,
    joybus: JoyBusController,
}

/// Serialized UART/multiplayer fields from the save-state layout immediately
/// before JOYBUS state was appended to SerialController.
#[derive(Serialize, Deserialize)]
pub(crate) struct SerialControllerV10 {
    data32: u32,
    data8: u8,
    multi_send: u16,
    multi_data: [u16; 4],
    control: u16,
    rcnt: u16,
    transfer_active: bool,
    multiplayer_player_id: Option<u8>,
    multiplayer_error: bool,
    uart_tx_data: u8,
    uart_rx_data: u8,
    uart_tx_full: bool,
    uart_tx_in_flight: bool,
    uart_rx_ready: bool,
    uart_error: bool,
    uart_tx_fifo: [u8; 4],
    uart_tx_len: u8,
    uart_rx_fifo: [u8; 4],
    uart_rx_len: u8,
}

/// Serialized controller layout immediately before fractional UART frame timing.
#[derive(Serialize, Deserialize)]
pub(crate) struct SerialControllerV11 {
    data32: u32,
    data8: u8,
    multi_send: u16,
    multi_data: [u16; 4],
    control: u16,
    rcnt: u16,
    transfer_active: bool,
    multiplayer_player_id: Option<u8>,
    multiplayer_error: bool,
    uart_tx_data: u8,
    uart_rx_data: u8,
    uart_tx_full: bool,
    uart_tx_in_flight: bool,
    uart_rx_ready: bool,
    uart_error: bool,
    uart_tx_fifo: [u8; 4],
    uart_tx_len: u8,
    uart_rx_fifo: [u8; 4],
    uart_rx_len: u8,
    joybus: JoyBusController,
}

impl Default for SerialController {
    fn default() -> Self {
        Self {
            data32: 0,
            data8: 0,
            multi_send: 0,
            multi_data: [u16::MAX; 4],
            control: 0,
            rcnt: 0,
            transfer_active: false,
            multiplayer_si_terminal: true,
            multiplayer_sd_terminal: false,
            multiplayer_player_id: None,
            multiplayer_error: false,
            uart_tx_data: 0,
            uart_rx_data: 0,
            uart_tx_full: false,
            uart_tx_in_flight: false,
            uart_tx_generation: 0,
            uart_rx_ready: false,
            uart_error: false,
            uart_tx_fifo: [0; 4],
            uart_tx_len: 0,
            uart_rx_fifo: [0; 4],
            uart_rx_len: 0,
            uart_tx_clock_remainder: 0,
            uart_tx_clock_baud: 0,
            uart_cts_ready: default_uart_cts_ready(),
            gpio_external_inputs: default_gpio_external_inputs(),
            joybus: JoyBusController::default(),
        }
    }
}

impl SerialController {
    pub(crate) fn to_v10_state(&self) -> SerialControllerV10 {
        SerialControllerV10 {
            data32: self.data32,
            data8: self.data8,
            multi_send: self.multi_send,
            multi_data: self.multi_data,
            control: self.control,
            rcnt: self.rcnt,
            transfer_active: self.transfer_active,
            multiplayer_player_id: self.multiplayer_player_id,
            multiplayer_error: self.multiplayer_error,
            uart_tx_data: self.uart_tx_data,
            uart_rx_data: self.uart_rx_data,
            uart_tx_full: self.uart_tx_full,
            uart_tx_in_flight: self.uart_tx_in_flight,
            uart_rx_ready: self.uart_rx_ready,
            uart_error: self.uart_error,
            uart_tx_fifo: self.uart_tx_fifo,
            uart_tx_len: self.uart_tx_len,
            uart_rx_fifo: self.uart_rx_fifo,
            uart_rx_len: self.uart_rx_len,
        }
    }

    pub(crate) fn from_v10_state(previous: SerialControllerV10) -> Self {
        Self {
            data32: previous.data32,
            data8: previous.data8,
            multi_send: previous.multi_send,
            multi_data: previous.multi_data,
            control: previous.control,
            rcnt: previous.rcnt,
            transfer_active: previous.transfer_active,
            multiplayer_si_terminal: default_multiplayer_si_terminal(),
            multiplayer_sd_terminal: false,
            multiplayer_player_id: previous.multiplayer_player_id,
            multiplayer_error: previous.multiplayer_error,
            uart_tx_data: previous.uart_tx_data,
            uart_rx_data: previous.uart_rx_data,
            uart_tx_full: previous.uart_tx_full,
            uart_tx_in_flight: previous.uart_tx_in_flight,
            uart_tx_generation: 0,
            uart_rx_ready: previous.uart_rx_ready,
            uart_error: previous.uart_error,
            uart_tx_fifo: previous.uart_tx_fifo,
            uart_tx_len: previous.uart_tx_len,
            uart_rx_fifo: previous.uart_rx_fifo,
            uart_rx_len: previous.uart_rx_len,
            uart_tx_clock_remainder: 0,
            uart_tx_clock_baud: 0,
            uart_cts_ready: default_uart_cts_ready(),
            gpio_external_inputs: default_gpio_external_inputs(),
            joybus: JoyBusController::default(),
        }
    }

    pub(crate) fn to_v11_state(&self) -> SerialControllerV11 {
        SerialControllerV11 {
            data32: self.data32,
            data8: self.data8,
            multi_send: self.multi_send,
            multi_data: self.multi_data,
            control: self.control,
            rcnt: self.rcnt,
            transfer_active: self.transfer_active,
            multiplayer_player_id: self.multiplayer_player_id,
            multiplayer_error: self.multiplayer_error,
            uart_tx_data: self.uart_tx_data,
            uart_rx_data: self.uart_rx_data,
            uart_tx_full: self.uart_tx_full,
            uart_tx_in_flight: self.uart_tx_in_flight,
            uart_rx_ready: self.uart_rx_ready,
            uart_error: self.uart_error,
            uart_tx_fifo: self.uart_tx_fifo,
            uart_tx_len: self.uart_tx_len,
            uart_rx_fifo: self.uart_rx_fifo,
            uart_rx_len: self.uart_rx_len,
            joybus: self.joybus,
        }
    }

    pub(crate) fn from_v11_state(previous: SerialControllerV11) -> Self {
        Self {
            data32: previous.data32,
            data8: previous.data8,
            multi_send: previous.multi_send,
            multi_data: previous.multi_data,
            control: previous.control,
            rcnt: previous.rcnt,
            transfer_active: previous.transfer_active,
            multiplayer_si_terminal: default_multiplayer_si_terminal(),
            multiplayer_sd_terminal: false,
            multiplayer_player_id: previous.multiplayer_player_id,
            multiplayer_error: previous.multiplayer_error,
            uart_tx_data: previous.uart_tx_data,
            uart_rx_data: previous.uart_rx_data,
            uart_tx_full: previous.uart_tx_full,
            uart_tx_in_flight: previous.uart_tx_in_flight,
            uart_tx_generation: 0,
            uart_rx_ready: previous.uart_rx_ready,
            uart_error: previous.uart_error,
            uart_tx_fifo: previous.uart_tx_fifo,
            uart_tx_len: previous.uart_tx_len,
            uart_rx_fifo: previous.uart_rx_fifo,
            uart_rx_len: previous.uart_rx_len,
            uart_tx_clock_remainder: 0,
            uart_tx_clock_baud: 0,
            uart_cts_ready: default_uart_cts_ready(),
            gpio_external_inputs: default_gpio_external_inputs(),
            joybus: previous.joybus,
        }
    }

    const SIOCNT_WRITABLE_MASK: u16 = 0x7f8f;
    const RCNT_WRITABLE_MASK: u16 = 0xc1ff;

    #[inline]
    fn normal_mode(&self) -> u16 {
        if self.rcnt & 0x8000 != 0 { 0xffff } else { self.control & 0x3000 }
    }

    /// Save states can be corrupted or truncated. Clamp serialized FIFO
    /// lengths before they are used to index the fixed-size hardware FIFOs.
    #[inline]
    fn normalize_uart_fifo_lengths(&mut self) {
        self.uart_tx_len = self.uart_tx_len.min(self.uart_tx_fifo.len() as u8);
        self.uart_rx_len = self.uart_rx_len.min(self.uart_rx_fifo.len() as u8);
    }

    fn read_register(&mut self, addr: Addr) -> u16 {
        if self.rcnt & 0xc000 == 0xc000
            && matches!(addr, REG_JOYCNT | REG_JOY_RECV | REG_JOY_RECV_H | REG_JOY_TRANS | REG_JOY_TRANS_H | REG_JOYSTAT)
        {
            return self.joybus.read_register(addr);
        }
        if self.normal_mode() == 0x3000 {
            self.normalize_uart_fifo_lengths();
            match addr {
                REG_SIODATA8 => {
                    if self.control & 0x0100 != 0 {
                        if self.uart_rx_len == 0 { return 0; }
                        let value = self.uart_rx_fifo[0];
                        self.uart_rx_fifo.copy_within(1..4, 0);
                        self.uart_rx_len -= 1;
                        return value as u16;
                    }
                    if !self.uart_rx_ready { return 0; }
                    self.uart_rx_ready = false;
                    return self.uart_rx_data as u16;
                }
                REG_SIOCNT => {
                    let mut status = self.control & Self::SIOCNT_WRITABLE_MASK;
                    if self.uart_tx_full || (self.control & 0x0100 != 0 && self.uart_tx_len == 4) { status |= 0x0010; }
                    let rx_empty = if self.control & 0x0100 != 0 { self.uart_rx_len == 0 } else { !self.uart_rx_ready };
                    if rx_empty { status |= 0x0020; }
                    if self.uart_error { status |= 0x0040; }
                    self.uart_error = false;
                    return status;
                }
                _ => {}
            }
        }
        match addr {
            REG_SIODATA32_L if self.normal_mode() == 0x1000 => self.data32 as u16,
            REG_SIODATA32_H if self.normal_mode() == 0x1000 => (self.data32 >> 16) as u16,
            REG_SIODATA8 if self.normal_mode() == 0 => self.data8 as u16,
            REG_SIODATA8 if self.normal_mode() == 0x2000 => self.multi_send,
            REG_SIOCNT if self.normal_mode() == 0x2000 => {
                // SI/SD, player ID, error and busy are endpoint/hardware status,
                // never writable latches in multiplayer mode.
                let si_status = if self.multiplayer_si_terminal { 0x0004 } else { 0 };
                let sd_status = if self.multiplayer_sd_terminal { 0x0008 } else { 0 };
                let player_id = u16::from(self.multiplayer_player_id.unwrap_or(0) & 3) << 4;
                let error_status = if self.multiplayer_error { 0x0040 } else { 0 };
                let busy_status = if self.transfer_active { 0x0080 } else { 0 };
                (self.control & (Self::SIOCNT_WRITABLE_MASK & !0x00fc))
                    | si_status
                    | sd_status
                    | player_id
                    | error_status
                    | busy_status
            }
            REG_SIOCNT => (self.control & Self::SIOCNT_WRITABLE_MASK) | 0x0004,
            REG_RCNT if self.rcnt & 0xc000 == 0x8000 => {
                let directions = (self.rcnt >> 4) & 0x0f;
                let output_values = self.rcnt & 0x0f;
                // Disconnected input pins use their internal pull-ups.
                let input_levels = self.gpio_external_inputs as u16 & 0x0f;
                let pin_values = (output_values & directions) | (input_levels & !directions & 0x0f);
                (self.rcnt & !0x000f) | pin_values
            }
            REG_RCNT => self.rcnt & Self::RCNT_WRITABLE_MASK,
            addr @ REG_SIODATA32_L..=REG_SIOMULTI3 if self.normal_mode() == 0x2000 => {
                self.multi_data[((addr - REG_SIODATA32_L) / 2) as usize]
            }
            REG_SIODATA32_L..=REG_SIOMULTI3 | REG_SIODATA8 => 0,
            _ => 0,
        }
    }

    fn write_register(&mut self, addr: Addr, value: u16, scheduler: &mut SharedScheduler) {
        if self.rcnt & 0xc000 == 0xc000
            && matches!(addr, REG_JOYCNT | REG_JOY_RECV | REG_JOY_RECV_H | REG_JOY_TRANS | REG_JOY_TRANS_H | REG_JOYSTAT)
        {
            self.joybus.write_register(addr, value);
            return;
        }
        if self.normal_mode() == 0x3000 {
            self.normalize_uart_fifo_lengths();
        }
        match addr {
            REG_SIODATA32_L if self.normal_mode() == 0x1000 => {
                self.data32 = (self.data32 & 0xffff_0000) | value as u32;
            }
            REG_SIODATA32_H if self.normal_mode() == 0x1000 => {
                self.data32 = (self.data32 & 0x0000_ffff) | ((value as u32) << 16);
            }
            REG_SIODATA8 if self.normal_mode() == 0 => self.data8 = value as u8,
            REG_SIODATA8 if self.normal_mode() == 0x2000 => self.multi_send = value,
            REG_SIODATA8 if self.normal_mode() == 0x3000 => {
                if self.control & 0x0400 != 0 {
                    let byte = if self.control & 0x0080 != 0 { value as u8 } else { value as u8 & 0x7f };
                    if self.control & 0x0100 != 0 {
                        if self.uart_tx_len < 4 { self.uart_tx_fifo[self.uart_tx_len as usize] = byte; self.uart_tx_len += 1; }
                    } else if !self.uart_tx_full { self.uart_tx_data = byte; self.uart_tx_full = true; }
                }
            }
            addr @ REG_SIODATA32_L..=REG_SIOMULTI3 if self.normal_mode() == 0x2000 => {
                self.multi_data[((addr - REG_SIODATA32_L) / 2) as usize] = value;
            }
            REG_SIOCNT => self.write_control(value, scheduler),
            REG_RCNT => {
                let requested_rcnt = if value & 0xc000 == 0x8000 {
                    // GPIO mode: bit 14 must be zero.
                    value & 0x81ff
                } else {
                    value & Self::RCNT_WRITABLE_MASK
                };
                // UART send/receive must be disabled before RCNT selects GPIO
                // or JOYBUS mode. Keep the serial-mode selector until then.
                self.rcnt = if self.normal_mode() == 0x3000
                    && requested_rcnt & 0x8000 != 0
                    && self.control & 0x0c00 != 0
                {
                    requested_rcnt & !0x8000
                } else {
                    requested_rcnt
                };
                self.abort_transfer(scheduler);
            }
            _ => {}
        }
    }

    fn abort_transfer(&mut self, scheduler: &mut SharedScheduler) {
        scheduler.cancel_pending(EventType::SerialTransferComplete);
        self.transfer_active = false;
        if self.normal_mode() != 0x3000 || self.control & 0x0400 == 0 {
            scheduler.cancel_pending(EventType::UartTransmitComplete);
            self.uart_tx_in_flight = false;
            self.uart_tx_full = false;
            self.uart_tx_clock_remainder = 0;
            self.uart_tx_clock_baud = 0;
        }
        // SIOCNT bit 7 is UART data width, not Start/Busy.
        if self.normal_mode() != 0x3000 { self.control &= !0x0080; }
    }

    fn write_control(&mut self, value: u16, scheduler: &mut SharedScheduler) {
        let previous_mode = self.normal_mode();
        let previous_transfer_active = self.transfer_active;
        scheduler.cancel_pending(EventType::SerialTransferComplete);
        self.transfer_active = false;
        let requested_control = value & Self::SIOCNT_WRITABLE_MASK;
        // Nintendo's programming manual requires both UART directions to be
        // disabled before selecting another serial mode. Accept the disable
        // write, but defer the mode change until a subsequent SIOCNT write.
        self.control = if previous_mode == 0x3000
            && requested_control & 0x3000 != 0x3000
            && self.control & 0x0c00 != 0
        {
            (requested_control & !0x3000) | 0x3000
        } else {
            requested_control
        };
        if self.control & 0x3000 != 0x3000 { self.control |= 0x0004; }

        if previous_mode == 0x3000
            && (self.control & 0x3000 != 0x3000 || self.control & 0x0400 == 0)
        {
            // A disabled or mode-switched transmitter cannot leave a stale
            // completion event that might finish a later UART byte.
            scheduler.cancel_pending(EventType::UartTransmitComplete);
            self.uart_tx_in_flight = false;
            self.uart_tx_full = false;
            self.uart_tx_clock_remainder = 0;
            self.uart_tx_clock_baud = 0;
        }
        if previous_mode == 0x3000 && self.control & 0x3000 != 0x3000 {
            self.uart_rx_ready = false;
        }

        if self.control & 0x3000 == 0x3000 && self.rcnt & 0x8000 == 0 {
            // Enter UART mode with FIFO disabled before enabling its sequencer.
            if previous_mode != 0x3000 && value & 0x0100 != 0 { self.control &= !0x0100; }
            if self.control & 0x0100 == 0 { self.uart_tx_fifo = [0; 4]; self.uart_tx_len = 0; self.uart_rx_fifo = [0; 4]; self.uart_rx_len = 0; }
            if self.control & 0x0400 == 0 { self.uart_tx_in_flight = false; self.uart_tx_full = false; }
            if self.control & 0x0800 == 0 { self.uart_rx_ready = false; self.uart_rx_len = 0; }
            return;
        }

        if self.rcnt & 0x8000 != 0 {
            self.control &= !0x0080;
            return;
        }

        // Multiplayer Start/Busy is writable only on the parent. A child
        // cannot clear a transfer already started by its parent by writing
        // another SIOCNT control value with bit 7 clear.
        if self.control & 0x3000 == 0x2000 {
            self.control &= !0x0080;
            if self.multiplayer_si_terminal {
                self.transfer_active =
                    previous_mode == 0x2000 && previous_transfer_active;
            } else if value & 0x0080 != 0 {
                if previous_mode != 0x2000 || !previous_transfer_active {
                    self.multi_data = [u16::MAX; 4];
                    self.multiplayer_error = false;
                }
                self.transfer_active = true;
            }
            return;
        }

        if value & 0x0080 == 0 {
            self.control &= !0x0080;
            return;
        }

        self.transfer_active = true;
        // External-clock mode remains busy until an external peer supplies edges.
        if self.control & 0x0001 == 0 {
            return;
        }

        let bits = if self.control & 0x1000 != 0 { 32 } else { 8 };
        let cycles_per_bit = if self.control & 0x0002 != 0 { 8 } else { 64 };
        scheduler.schedule((EventType::SerialTransferComplete, bits * cycles_per_bit));
    }

    /// Completes an internally-clocked transfer with no connected peer.
    /// The disconnected SI line is pulled high, so each received bit is one.
    pub(crate) fn complete_transfer(&mut self) -> bool {
        if !self.transfer_active || self.rcnt & 0x8000 != 0 {
            return false;
        }

        // This scheduler event belongs only to internally-clocked normal
        // 8/32-bit transfers. Multiplayer, UART and JOYBUS have independent
        // link/line completion paths and must not be mutated by a stale event.
        let disconnected_data = match self.control & 0x3000 {
            0x0000 => {
                self.data8 = u8::MAX;
                true
            }
            0x1000 => {
                self.data32 = u32::MAX;
                true
            }
            _ => false,
        };
        if !disconnected_data {
            return false;
        }

        self.transfer_active = false;
        self.control &= !0x0080;
        self.control & 0x4000 != 0
    }

    /// Complete a normal-mode transfer clocked by an external serial peer.
    /// The host adapter supplies the bits sampled on SI after the final clock
    /// edge; UART and multiplayer transfers use their dedicated interfaces.
    pub(crate) fn complete_external_transfer(&mut self, received_data: u32) -> Option<bool> {
        if !self.transfer_active || self.control & 0x0001 != 0 || self.rcnt & 0x8000 != 0 {
            return None;
        }

        match self.control & 0x3000 {
            0x0000 => self.data8 = received_data as u8,
            0x1000 => self.data32 = received_data,
            _ => return None,
        }

        self.transfer_active = false;
        self.control &= !0x0080;
        Some(self.control & 0x4000 != 0)
    }

    /// Move the next UART transmit byte to the host-side line adapter.
    pub(crate) fn uart_take_transmit_byte(&mut self) -> Option<u8> {
        self.normalize_uart_fifo_lengths();
        if self.normal_mode() != 0x3000 || self.control & 0x0400 == 0 || self.uart_tx_in_flight { return None; }
        if self.control & 0x0004 != 0 && !self.uart_cts_ready { return None; }
        let byte = if self.control & 0x0100 != 0 {
            if self.uart_tx_len == 0 { return None; }
            let value = self.uart_tx_fifo[0];
            self.uart_tx_fifo.copy_within(1..4, 0);
            self.uart_tx_len -= 1;
            Some(value)
        } else if self.uart_tx_full {
            Some(self.uart_tx_data)
        } else { None };
        if byte.is_some() {
            self.uart_tx_in_flight = true;
            self.uart_tx_generation = next_uart_tx_generation();
        }
        byte
    }

    /// Identity of the active UART frame for rejecting stale host callbacks.
    #[inline]
    pub(crate) fn uart_transmit_generation(&self) -> Option<u64> {
        self.uart_transmit_in_flight().then_some(self.uart_tx_generation)
    }

    /// Whether a UART frame is currently owned by the transmitter.
    #[inline]
    pub(crate) fn uart_transmit_in_flight(&self) -> bool {
        self.normal_mode() == 0x3000 && self.uart_tx_in_flight
    }

    /// Notify the core that a UART frame has finished leaving the TX pin.
    pub(crate) fn uart_transmit_completed(&mut self) -> bool {
        if self.normal_mode() != 0x3000 || !self.uart_tx_in_flight { return false; }
        self.uart_tx_in_flight = false;
        if self.control & 0x0100 == 0 { self.uart_tx_full = false; }
        self.control & 0x4000 != 0 && self.control & 0x0100 == 0
    }

    pub(crate) fn uart_tx_fifo_empty_interrupt(&self) -> bool {
        self.normal_mode() == 0x3000
            && self.control & 0x4000 != 0
            && self.control & 0x0100 != 0
            && self.uart_tx_len == 0
    }

    /// Inject a completed frame from the external UART line decoder.
    /// The caller reports parity/framing errors detected from the sampled bits.
    pub(crate) fn uart_receive_byte(&mut self, value: u8, frame_error: bool) -> bool {
        if self.normal_mode() != 0x3000 || self.control & 0x0800 == 0 { return false; }
        self.normalize_uart_fifo_lengths();
        let value = if self.control & 0x0080 != 0 { value } else { value & 0x7f };
        if frame_error {
            self.uart_error = true;
            return self.control & 0x4000 != 0;
        }
        if self.control & 0x0100 != 0 {
            if self.uart_rx_len == 4 {
                self.uart_error = true;
                return self.control & 0x4000 != 0;
            }
            self.uart_rx_fifo[self.uart_rx_len as usize] = value;
            self.uart_rx_len += 1;
            self.control & 0x4000 != 0 && self.uart_rx_len == 4
        } else if self.uart_rx_ready {
            self.uart_error = true;
            self.control & 0x4000 != 0
        } else {
            self.uart_rx_data = value;
            self.uart_rx_ready = true;
            self.control & 0x4000 != 0
        }
    }

    pub(crate) fn set_uart_cts_ready(&mut self, ready: bool) { self.uart_cts_ready = ready; }

    pub(crate) fn uart_baud_rate(&self) -> Option<u32> {
        if self.normal_mode() != 0x3000 { return None; }
        Some(match self.control & 3 { 0 => 9_600, 1 => 38_400, 2 => 57_600, _ => 115_200 })
    }

    /// Compute the next whole-frame deadline while carrying fractional CPU
    /// cycles across frames at the same baud rate. This keeps the core's
    /// scheduler aligned with the host adapter's `UartBitClock`.
    pub(crate) fn uart_next_frame_cycles(&mut self, bit_count: u32) -> Option<u64> {
        let baud = self.uart_baud_rate()?;
        if self.uart_tx_clock_baud != baud {
            self.uart_tx_clock_baud = baud;
            self.uart_tx_clock_remainder = 0;
        }
        let accumulated = self.uart_tx_clock_remainder as u128
            + GBA_CPU_CLOCK_HZ as u128 * bit_count as u128;
        let cycles = accumulated / baud as u128;
        self.uart_tx_clock_remainder = (accumulated % baud as u128) as u32;
        Some(cycles as u64)
    }

    pub(crate) fn uart_data_bits(&self) -> Option<u8> {
        (self.normal_mode() == 0x3000).then_some(if self.control & 0x0080 != 0 { 8 } else { 7 })
    }

    pub(crate) fn uart_parity(&self) -> Option<Option<bool>> {
        if self.normal_mode() != 0x3000 { return None; }
        Some(if self.control & 0x0200 == 0 { None } else { Some(self.control & 0x0008 != 0) })
    }

    /// Update the externally driven multiplayer terminal and player status.
    /// SI low identifies this unit as the parent; SD high means the entire
    /// connected chain is ready. A player ID is undefined until a transfer
    /// has completed.
    pub fn set_multiplayer_link_status(
        &mut self,
        si_terminal: bool,
        sd_terminal: bool,
        player_id: Option<u8>,
    ) {
        self.multiplayer_si_terminal = si_terminal;
        self.multiplayer_sd_terminal = sd_terminal;
        self.multiplayer_player_id = player_id.filter(|id| *id < 4);
    }

    /// Return the local 16-bit multiplayer send word when multiplayer mode is active.
    pub fn multiplayer_send_data(&self) -> Option<u16> {
        (self.normal_mode() == 0x2000).then_some(self.multi_send)
    }

    pub fn multiplayer_transfer_active(&self) -> bool {
        self.normal_mode() == 0x2000 && self.transfer_active
    }

    /// Mark a slave endpoint busy after the host link adapter observes the
    /// parent's start condition. Slaves cannot set their own Start/Busy bit.
    pub(crate) fn begin_multiplayer_transfer_from_link(&mut self) -> bool {
        if self.normal_mode() != 0x2000
            || !self.multiplayer_si_terminal
            || self.transfer_active
        {
            return false;
        }

        self.multi_data = [u16::MAX; 4];
        self.multiplayer_error = false;
        self.transfer_active = true;
        true
    }

    /// Complete a host-synchronized multiplayer transfer. The host supplies
    /// the received word for each player; the local slot is always the value
    /// transmitted by this console.
    pub(crate) fn complete_multiplayer_transfer(
        &mut self,
        mut received_data: [u16; 4],
        player_id: u8,
        error: bool,
    ) -> Option<bool> {
        if self.normal_mode() != 0x2000 || !self.transfer_active || player_id >= 4 {
            return None;
        }

        received_data[player_id as usize] = self.multi_send;
        self.multi_data = received_data;
        self.multiplayer_player_id = Some(player_id);
        self.multiplayer_error = error;
        self.transfer_active = false;
        self.control &= !0x0080;
        Some(self.control & 0x4000 != 0)
    }

    /// Execute a complete host-driven JOYBUS command while RCNT selects JOYBUS mode.
    /// The host owns electrical timing and performs the byte-level MSB-first transfer.
    pub(crate) fn joybus_execute_host_command(&mut self, command: u8, payload: [u8; 4]) -> Option<([u8; 5], usize, bool)> {
        if self.rcnt & 0xc000 != 0xc000 { return None; }
        self.joybus.execute_host_command(command, payload)
    }

    pub(crate) fn joybus_read_receive_word(&mut self) -> Option<u32> {
        (self.rcnt & 0xc000 == 0xc000).then(|| self.joybus.read_receive_word())
    }

    pub(crate) fn joybus_write_transmit_word(&mut self, value: u32) -> bool {
        if self.rcnt & 0xc000 != 0xc000 { return false; }
        self.joybus.write_transmit_word(value);
        true
    }

    /// Return the GPIO output-enable mask and driven-high output levels.
    /// Bit order is RCNT bits 0 through 3 (SC, SD, SI, SO); a set direction
    /// bit means the corresponding pin is driven by the GBA.
    fn gpio_output_state(&self) -> Option<(u8, u8)> {
        if self.rcnt & 0xc000 != 0x8000 {
            return None;
        }
        let output_mask = ((self.rcnt >> 4) & 0x0f) as u8;
        let output_levels = (self.rcnt as u8) & output_mask;
        Some((output_mask, output_levels))
    }

    /// Update the four externally-driven GPIO input levels (SC, SD, SI, SO).
    /// Returns true only for an enabled high-to-low SI transition in GPIO mode.
    fn set_gpio_inputs(&mut self, input_levels: u8) -> bool {
        let gpio_mode = self.rcnt & 0xc000 == 0x8000;
        let si_is_output = self.rcnt & 0x0040 != 0;
        let old_si = if si_is_output {
            self.rcnt & 0x0004 != 0
        } else {
            self.gpio_external_inputs & 0x04 != 0
        };

        self.gpio_external_inputs = input_levels & 0x0f;

        let new_si = if si_is_output {
            self.rcnt & 0x0004 != 0
        } else {
            self.gpio_external_inputs & 0x04 != 0
        };

        gpio_mode && !si_is_output && self.rcnt & 0x0100 != 0 && old_si && !new_si
    }

    /// Rebuild the serial controller from the save-state layout that already
    /// contained SIOMULTI0..3 but predated persistent player ID/error status.
    pub(crate) fn from_v9_state(
        data32: u32,
        data8: u8,
        multi_send: u16,
        multi_data: [u16; 4],
        control: u16,
        rcnt: u16,
        transfer_active: bool,
    ) -> Self {
        Self {
            data32,
            data8,
            multi_send,
            multi_data,
            control,
            rcnt,
            transfer_active,
            multiplayer_si_terminal: default_multiplayer_si_terminal(),
            multiplayer_sd_terminal: false,
            multiplayer_player_id: None,
            multiplayer_error: false,
            uart_tx_data: 0,
            uart_rx_data: 0,
            uart_tx_full: false,
            uart_tx_in_flight: false,
            uart_tx_generation: 0,
            uart_rx_ready: false,
            uart_error: false,
            uart_tx_fifo: [0; 4],
            uart_tx_len: 0,
            uart_rx_fifo: [0; 4],
            uart_rx_len: 0,
            uart_tx_clock_remainder: 0,
            uart_tx_clock_baud: 0,
            uart_cts_ready: default_uart_cts_ready(),
            gpio_external_inputs: default_gpio_external_inputs(),
            joybus: JoyBusController::default(),
        }
    }

    /// Rebuild the serial controller from the save-state layout used before
    /// the four multiplayer receive registers were modeled explicitly.
    pub(crate) fn from_legacy_state(
        data32: u32,
        data8: u8,
        multi_send: u16,
        control: u16,
        rcnt: u16,
        transfer_active: bool,
    ) -> Self {
        Self {
            data32,
            data8,
            multi_send,
            multi_data: [u16::MAX; 4],
            control,
            rcnt,
            transfer_active,
            multiplayer_si_terminal: true,
            multiplayer_sd_terminal: false,
            multiplayer_player_id: None,
            multiplayer_error: false,
            uart_tx_data: 0,
            uart_rx_data: 0,
            uart_tx_full: false,
            uart_tx_in_flight: false,
            uart_tx_generation: 0,
            uart_rx_ready: false,
            uart_error: false,
            uart_tx_fifo: [0; 4],
            uart_tx_len: 0,
            uart_rx_fifo: [0; 4],
            uart_rx_len: 0,
            uart_tx_clock_remainder: 0,
            uart_tx_clock_baud: 0,
            uart_cts_ready: default_uart_cts_ready(),
            gpio_external_inputs: default_gpio_external_inputs(),
            joybus: JoyBusController::default(),
        }
    }

    pub fn snapshot(&self) -> Self { *self }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct IoDevices {
    pub intc: InterruptController,
    pub gpu: Box<Gpu>,
    pub sound: Box<SoundController>,
    pub timers: Timers,
    pub dmac: DmaController,
    pub keyinput: u16,
    // KEYCNT is omitted from the legacy save-state wire format for compatibility.
    #[serde(skip)]
    pub keycnt: u16,
    pub post_boot_flag: bool,
    pub waitcnt: WaitControl,
    /// Physical cartridge-slot detect line sampled by the GBA BIOS (WAITCNT bit 15).
    #[serde(skip, default)]
    pub gb_cart_detected: bool,
    #[serde(skip, default = "default_extended_waitcnt")]
    pub extended_waitcnt: u32,
    #[serde(skip)]
    pub serial: SerialController,
    pub haltcnt: HaltState,
    pub debug: DebugPort,

    // HACK
    // my ownership design sucks
    #[serde(skip)]
    #[serde(default = "Scheduler::new_shared")]
    scheduler: SharedScheduler,
    #[serde(skip)]
    #[serde(default = "SysBusPtr::default")]
    sysbus_ptr: SysBusPtr,
    #[serde(skip)]
    sysbus_connected: bool,
}

impl IoDevices {
    pub fn new(
        intc: InterruptController,
        gpu: Box<Gpu>,
        dmac: DmaController,
        timers: Timers,
        sound_controller: Box<SoundController>,
        scheduler: SharedScheduler,
    ) -> IoDevices {
        IoDevices {
            intc,
            gpu,
            timers,
            dmac,
            sound: sound_controller,
            post_boot_flag: false,
            haltcnt: HaltState::Running,
            keyinput: keypad::KEYINPUT_ALL_RELEASED,
            keycnt: 0,
            waitcnt: WaitControl(0),
            gb_cart_detected: false,
            extended_waitcnt: DEFAULT_EXTENDED_WAITCNT,
            serial: SerialController::default(),
            debug: DebugPort::new(),
            scheduler,
            sysbus_ptr: Default::default(),
            sysbus_connected: false,
        }
    }

    pub(crate) fn joybus_read_receive_word(&mut self) -> Option<u32> {
        self.serial.joybus_read_receive_word()
    }

    pub(crate) fn joybus_write_transmit_word(&mut self, value: u32) -> bool {
        self.serial.joybus_write_transmit_word(value)
    }

    pub(crate) fn joybus_execute_host_command(&mut self, command: u8, payload: [u8; 4]) -> Option<([u8; 5], usize, bool)> {
        self.serial.joybus_execute_host_command(command, payload)
    }

    /// Feed external SIO pin levels from a link peripheral or host adapter.
    pub fn set_serial_gpio_inputs(&mut self, input_levels: u8) {
        if self.serial.set_gpio_inputs(input_levels) {
            signal_irq(&self.intc.interrupt_flags, Interrupt::SerialCommunication);
        }
    }

    /// Read the GBA-driven GPIO pins as (output-enable mask, output-high mask).
    /// Returns None unless RCNT currently selects GPIO mode.
    pub fn serial_gpio_output_state(&self) -> Option<(u8, u8)> {
        self.serial.gpio_output_state()
    }

    pub fn set_sysbus_ptr(&mut self, ptr: SysBusPtr) {
        self.sysbus_ptr = ptr;
        self.sysbus_connected = true;
    }
}

impl InterruptConnect for IoDevices {
    fn connect_irq(&mut self, interrupt_flags: SharedInterruptFlags) {
        self.intc.connect_irq(interrupt_flags.clone());
        self.gpu.connect_irq(interrupt_flags.clone());
        self.dmac.connect_irq(interrupt_flags.clone());
        self.timers.connect_irq(interrupt_flags);
    }
}

impl SchedulerConnect for IoDevices {
    fn connect_scheduler(&mut self, scheduler: SharedScheduler) {
        self.scheduler = scheduler;
    }
}

#[inline]
fn io_register_address(addr: Addr) -> Addr {
    match addr & 0xffff {
        0x0800 => REG_EXTWAITCNT_LO,
        0x0802 => REG_EXTWAITCNT_HI,
        _ => addr + IO_BASE,
    }
}

impl BusIO for IoDevices {
    fn read_32(&mut self, addr: Addr) -> u32 {
        // JOYSTAT's Send Status Flag is cleared by a word read of JOY_RECV,
        // not by either constituent halfword read. Preserve that distinction
        // instead of relying on BusIO's default two-read_16 implementation.
        if io_register_address(addr) == REG_JOY_RECV {
            if let Some(value) = self.serial.joybus_read_receive_word() {
                return value;
            }
        }
        self.read_16(addr) as u32 | ((self.read_16(addr + 2) as u32) << 16)
    }

    fn read_16(&mut self, addr: Addr) -> u16 {
        let io = self;
        let io_addr = io_register_address(addr);
        // if addr > 0x0800 {
        //     return 0;
        // }

        match io_addr {
            REG_DISPCNT => io.gpu.dispcnt.read(),
            REG_GREENSWAP => u16::from(io.gpu.green_swap),
            REG_DISPSTAT => io.gpu.dispstat.read(),
            REG_VCOUNT => io.gpu.vcount as u16,
            REG_BG0CNT => io.gpu.bgcnt[0].read(),
            REG_BG1CNT => io.gpu.bgcnt[1].read(),
            REG_BG2CNT => io.gpu.bgcnt[2].read(),
            REG_BG3CNT => io.gpu.bgcnt[3].read(),
            REG_WIN0H => (io.gpu.win0.left as u16) << 8 | (io.gpu.win0.right as u16),
            REG_WIN1H => (io.gpu.win1.left as u16) << 8 | (io.gpu.win1.right as u16),
            REG_WIN0V => (io.gpu.win0.top as u16) << 8 | (io.gpu.win0.bottom as u16),
            REG_WIN1V => (io.gpu.win1.top as u16) << 8 | (io.gpu.win1.bottom as u16),
            REG_WININ => (io.gpu.win1.flags.bits() << 8) | io.gpu.win0.flags.bits(),
            REG_WINOUT => (io.gpu.winobj_flags.bits() << 8) | io.gpu.winout_flags.bits(),
            REG_BLDCNT => io.gpu.bldcnt.read(),
            REG_BLDALPHA => io.gpu.bldalpha.read(),

            REG_IME => io.intc.interrupt_master_enable as u16,
            REG_IE => io.intc.interrupt_enable.0 & INTERRUPT_REGISTER_MASK,
            REG_IF => io.intc.interrupt_flags.get().value() & INTERRUPT_REGISTER_MASK,

            REG_TM0CNT_L..=REG_TM3CNT_H => io.timers.handle_read_at_access(
                io_addr,
                &mut io.sound,
                &mut io.dmac,
                &mut io.scheduler,
            ),

            SOUND_BASE..=SOUND_END => io.sound.handle_read(io_addr),
            DMA_BASE..=REG_DMA3CNT_H => {
                let ofs = io_addr - DMA_BASE;
                let channel_id = (ofs / 12) as usize;
                io.dmac.read_16(channel_id, ofs % 12)
            }

            REG_WAITCNT => {
                (io.waitcnt.0 & WAITCNT_WRITABLE_MASK)
                    | (u16::from(io.gb_cart_detected) << 15)
            },
            REG_EXTWAITCNT_LO => io.extended_waitcnt as u16,
            REG_EXTWAITCNT_HI => (io.extended_waitcnt >> 16) as u16,

            REG_POSTFLG => io.post_boot_flag as u16,
            REG_HALTCNT => 0,
            REG_SIODATA32_L..=REG_SIOMULTI3 | REG_SIOCNT | REG_SIODATA8 => io.serial.read_register(io_addr),
            REG_RCNT | REG_JOYCNT | REG_JOY_RECV | REG_JOY_RECV_H | REG_JOY_TRANS | REG_JOY_TRANS_H | REG_JOYSTAT => io.serial.read_register(io_addr),
            REG_KEYINPUT => io.keyinput & 0x03ff,
            REG_KEYCNT => io.keycnt,

            REG_BG0HOFS => io.gpu.bg_hofs[0],
            REG_BG0VOFS => io.gpu.bg_vofs[0],
            REG_BG1HOFS => io.gpu.bg_hofs[1],
            REG_BG1VOFS => io.gpu.bg_vofs[1],
            REG_BG2HOFS => io.gpu.bg_hofs[2],
            REG_BG2VOFS => io.gpu.bg_vofs[2],
            REG_BG3HOFS => io.gpu.bg_hofs[3],
            REG_BG3VOFS => io.gpu.bg_vofs[3],

            REG_BG2PA => io.gpu.bg_aff[0].pa as u16,
            REG_BG2PB => io.gpu.bg_aff[0].pb as u16,
            REG_BG2PC => io.gpu.bg_aff[0].pc as u16,
            REG_BG2PD => io.gpu.bg_aff[0].pd as u16,
            REG_BG3PA => io.gpu.bg_aff[1].pa as u16,
            REG_BG3PB => io.gpu.bg_aff[1].pb as u16,
            REG_BG3PC => io.gpu.bg_aff[1].pc as u16,
            REG_BG3PD => io.gpu.bg_aff[1].pd as u16,

            REG_BG2X_L => io.gpu.bg_aff[0].x as u16,
            REG_BG2X_H => (io.gpu.bg_aff[0].x >> 16) as u16,
            REG_BG2Y_L => io.gpu.bg_aff[0].y as u16,
            REG_BG2Y_H => (io.gpu.bg_aff[0].y >> 16) as u16,
            REG_BG3X_L => io.gpu.bg_aff[1].x as u16,
            REG_BG3X_H => (io.gpu.bg_aff[1].x >> 16) as u16,
            REG_BG3Y_L => io.gpu.bg_aff[1].y as u16,
            REG_BG3Y_H => (io.gpu.bg_aff[1].y >> 16) as u16,

            REG_MOSAIC => io.gpu.mosaic.0,
            REG_BLDY => io.gpu.bldy,

            x if DebugPort::is_debug_access(x) => io.debug.read(io_addr),

            _ => {
                trace!(
                    "Unimplemented read from {:x} {}",
                    io_addr,
                    io_reg_string(io_addr)
                );
                0
            }
        }
    }

    fn read_8(&mut self, addr: Addr) -> u8 {
        if addr + IO_BASE == REG_SIODATA8 {
            return self.serial.read_register(REG_SIODATA8) as u8;
        }
        if addr + IO_BASE == REG_SIODATA8 + 1 {
            return 0;
        }
        let t = self.read_16(addr & !1);
        if addr & 1 != 0 {
            (t >> 8) as u8
        } else {
            t as u8
        }
    }

    fn write_32(&mut self, addr: Addr, value: u32) {
        // JOYSTAT's Receive Status Flag is raised only by a word write to
        // JOY_TRANS. Two independent halfword writes must not emulate it.
        if io_register_address(addr) == REG_JOY_TRANS
            && self.serial.joybus_write_transmit_word(value)
        {
            return;
        }
        self.write_16(addr, value as u16);
        self.write_16(addr + 2, (value >> 16) as u16);
    }

    fn write_16(&mut self, addr: Addr, value: u16) {
        let io = self;
        let io_addr = io_register_address(addr);

        macro_rules! write_reference_point {
            (low bg $coord:ident $internal:ident) => {{
                let i = ((io_addr - REG_BG2X_L) / 0x10) as usize;
                let t = io.gpu.bg_aff[i].$coord as u32;
                io.gpu.bg_aff[i].$coord = ((t & 0xffff0000) + (value as u32)) as i32;
                let new_value = ((t & 0xffff0000) + (value as u32)) as i32;
                io.gpu.bg_aff[i].$coord = new_value;
                io.gpu.bg_aff[i].$internal = new_value;
            }};
            (high bg $coord:ident $internal:ident) => {{
                let i = ((io_addr - REG_BG2X_L) / 0x10) as usize;
                let t = io.gpu.bg_aff[i].$coord;
                let new_value =
                    (t & 0xffff) | ((sign_extend_i32((value & 0xfff) as i32, 12)) << 16);
                io.gpu.bg_aff[i].$coord = new_value;
                io.gpu.bg_aff[i].$internal = new_value;
            }};
        }

        match io_addr {
            REG_DISPCNT => {
                // The AGB-to-CGB mode request is protected: only BIOS code may set it.
                let value = if value & (1 << 3) == 0
                    || (io.sysbus_connected && (*io.sysbus_ptr).cpu_is_executing_bios())
                {
                    value
                } else {
                    value & !(1 << 3)
                };
                io.gpu.write_dispcnt(value);
            },
            REG_GREENSWAP => io.gpu.green_swap = value & 1 != 0,
            REG_DISPSTAT => io.gpu.dispstat.write(value),
            REG_BG0CNT => io.gpu.bgcnt[0].write(value),
            REG_BG1CNT => io.gpu.bgcnt[1].write(value),
            REG_BG2CNT => io.gpu.bgcnt[2].write(value),
            REG_BG3CNT => io.gpu.bgcnt[3].write(value),
            REG_BG0HOFS => io.gpu.bg_hofs[0] = value & 0x1ff,
            REG_BG0VOFS => io.gpu.bg_vofs[0] = value & 0x1ff,
            REG_BG1HOFS => io.gpu.bg_hofs[1] = value & 0x1ff,
            REG_BG1VOFS => io.gpu.bg_vofs[1] = value & 0x1ff,
            REG_BG2HOFS => io.gpu.bg_hofs[2] = value & 0x1ff,
            REG_BG2VOFS => io.gpu.bg_vofs[2] = value & 0x1ff,
            REG_BG3HOFS => io.gpu.bg_hofs[3] = value & 0x1ff,
            REG_BG3VOFS => io.gpu.bg_vofs[3] = value & 0x1ff,
            REG_BG2X_L | REG_BG3X_L => write_reference_point!(low bg x internal_x),
            REG_BG2Y_L | REG_BG3Y_L => write_reference_point!(low bg y internal_y),
            REG_BG2X_H | REG_BG3X_H => write_reference_point!(high bg x internal_x),
            REG_BG2Y_H | REG_BG3Y_H => write_reference_point!(high bg y internal_y),
            REG_BG2PA => io.gpu.bg_aff[0].pa = value as i16,
            REG_BG2PB => io.gpu.bg_aff[0].pb = value as i16,
            REG_BG2PC => io.gpu.bg_aff[0].pc = value as i16,
            REG_BG2PD => io.gpu.bg_aff[0].pd = value as i16,
            REG_BG3PA => io.gpu.bg_aff[1].pa = value as i16,
            REG_BG3PB => io.gpu.bg_aff[1].pb = value as i16,
            REG_BG3PC => io.gpu.bg_aff[1].pc = value as i16,
            REG_BG3PD => io.gpu.bg_aff[1].pd = value as i16,
            REG_WIN0H => {
                let right = value & 0xff;
                let left = value >> 8;
                io.gpu.win0.right = right as u8;
                io.gpu.win0.left = left as u8;
            }
            REG_WIN1H => {
                let right = value & 0xff;
                let left = value >> 8;
                io.gpu.win1.right = right as u8;
                io.gpu.win1.left = left as u8;
            }
            REG_WIN0V => {
                let bottom = value & 0xff;
                let top = value >> 8;
                io.gpu.win0.bottom = bottom as u8;
                io.gpu.win0.top = top as u8;
            }
            REG_WIN1V => {
                let bottom = value & 0xff;
                let top = value >> 8;
                io.gpu.win1.bottom = bottom as u8;
                io.gpu.win1.top = top as u8;
            }
            REG_WININ => {
                let value = value & !0xc0c0;
                io.gpu.win0.flags = WindowFlags::from(value & 0xff);
                io.gpu.win1.flags = WindowFlags::from(value >> 8);
            }
            REG_WINOUT => {
                let value = value & !0xc0c0;
                io.gpu.winout_flags = WindowFlags::from(value & 0xff);
                io.gpu.winobj_flags = WindowFlags::from(value >> 8);
            }
            REG_MOSAIC => io.gpu.mosaic.0 = value,
            REG_BLDCNT => io.gpu.bldcnt.write(value),
            REG_BLDALPHA => io.gpu.bldalpha.write(value),
            REG_BLDY => io.gpu.bldy = cmp::min(value & 0b11111, 16),

            REG_IME => io.intc.interrupt_master_enable = value & 1 != 0,
            REG_IE => io.intc.interrupt_enable.0 = value & INTERRUPT_REGISTER_MASK,
            REG_IF => io.intc.clear(value & INTERRUPT_REGISTER_MASK),

            REG_TM0CNT_L..=REG_TM3CNT_H => {
                io.timers.handle_write_at_access(
                    io_addr,
                    value,
                    &mut io.sound,
                    &mut io.dmac,
                    &mut io.scheduler,
                )
            }

            SOUND_BASE..=SOUND_END => {
                let previous_sample_period = io.sound.sample_period();
                io.sound.handle_write(io_addr, value);
                let next_sample_period = io.sound.sample_period();
                if previous_sample_period != next_sample_period {
                    // A SOUNDBIAS change restarts the next sample interval from
                    // this MMIO timestamp. Preserve the part of the old interval
                    // that elapsed before the write so PSG clocks do not drift.
                    if let Some(remaining) = io.scheduler.cycles_until_event(EventType::Apu(ApuEvent::Sample)) {
                        // A zero remainder means the old sample deadline is
                        // already due but has not yet been dispatched. Commit
                        // the complete old interval before that sample runs;
                        // otherwise the new period would be applied retroactively.
                        io.sound.advance_channels_by(
                            previous_sample_period.saturating_sub(remaining),
                        );
                    }
                    io.scheduler.reschedule_future(
                        EventType::Apu(ApuEvent::Sample),
                        next_sample_period,
                    );
                }
            }

            DMA_BASE..=REG_DMA3CNT_H => {
                let ofs = io_addr - DMA_BASE;
                let channel_id = (ofs / 12) as usize;
                io.dmac
                    .write_16(channel_id, ofs % 12, value, &mut io.scheduler)
            }

            REG_WAITCNT => {
                io.waitcnt.0 = mask_waitcnt_write(value);
                (*io.sysbus_ptr).on_waitcnt_written(io.waitcnt);
            }
            REG_EXTWAITCNT_LO => {
                io.extended_waitcnt =
                    (io.extended_waitcnt & 0xffff_0000) | mask_extended_waitcnt_low(value) as u32;
                (*io.sysbus_ptr).on_extended_waitcnt_written(io.extended_waitcnt);
            }
            REG_EXTWAITCNT_HI => {
                io.extended_waitcnt = (io.extended_waitcnt & 0x0000_ffff)
                    | ((mask_extended_waitcnt_high(value) as u32) << 16);
                (*io.sysbus_ptr).on_extended_waitcnt_written(io.extended_waitcnt);
            }

            REG_SIODATA32_L..=REG_SIOMULTI3 | REG_SIOCNT | REG_SIODATA8 | REG_RCNT | REG_JOYCNT | REG_JOY_RECV | REG_JOY_RECV_H | REG_JOY_TRANS | REG_JOY_TRANS_H | REG_JOYSTAT => {
                io.serial.write_register(io_addr, value, &mut io.scheduler)
            }

            REG_POSTFLG => io.post_boot_flag = value & 1 != 0,
            REG_KEYCNT => io.keycnt = value & 0xc3ff,
            REG_HALTCNT => {
                if value & 0x80 != 0 {
                    io.haltcnt = HaltState::Stop(io.keyinput & 0x03ff);
                } else {
                    io.haltcnt = HaltState::Halt;
                }
            }

            x if DebugPort::is_debug_access(x) => io.debug.write(io_addr, value),

            _ => {
                trace!(
                    "Unimplemented write to {:x} {}",
                    io_addr,
                    io_reg_string(io_addr)
                );
            }
        }
    }

    fn write_8(&mut self, addr: Addr, value: u8) {
        match addr + IO_BASE {
            REG_SIODATA8 => self.serial.write_register(REG_SIODATA8, value as u16, &mut self.scheduler),
            x if x == REG_SIODATA8 + 1 => {},
            /* HALTCNT is the high byte at 04000301, not a 16-bit register. */
            REG_HALTCNT => {
                self.haltcnt = if value & 0x80 != 0 {
                    HaltState::Stop(self.keyinput & 0x03ff)
                } else {
                    HaltState::Halt
                };
            }
            /* FIFO_A */
            0x0400_00A0..=0x0400_00A3 => self.sound.write_fifo(0, value as i8),
            /* FIFO_B */
            0x0400_00A4..=0x0400_00A7 => self.sound.write_fifo(1, value as i8),
            _ => {
                let t = self.read_16(addr & !1);
                let t = if addr & 1 != 0 {
                    (t & 0xff) | (value as u16) << 8
                } else {
                    (t & 0xff00) | (value as u16)
                };
                self.write_16(addr & !1, t);
            }
        }
    }
}

impl DebugRead for IoDevices {
    fn debug_read_8(&mut self, addr: Addr) -> u8 {
        self.read_8(addr)
    }
}

bitfield! {
    #[derive(Serialize, Deserialize, Default, Copy, Clone, PartialEq, Eq)]
    pub struct WaitControl(u16);
    impl Debug;
    u16;
    pub sram_wait_control, _:      1, 0;
    pub ws0_first_access, _:       3, 2;
    pub ws0_second_access, _:      4, 4;
    pub ws1_first_access, _:       6, 5;
    pub ws1_second_access, _:      7, 7;
    pub ws2_first_access, _:       9, 8;
    pub ws2_second_access, _:      10, 10;
    #[allow(non_snake_case)]
    PHI_terminal_output, _:    12, 11;
    prefetch, _:               14;
}

#[rustfmt::skip]
pub mod consts {
    use super::*;

    pub const IO_BASE: Addr = 0x0400_0000;

    pub const REG_DISPCNT: Addr = 0x0400_0000;      //  2    R/W    LCD Control
    pub const REG_GREENSWAP: Addr = 0x0400_0002;    //  2    R/W    Undocumented - Green Swap
    pub const REG_DISPSTAT: Addr = 0x0400_0004;     //  2    R/W    General LCD Status (STAT,LYC)
    pub const REG_VCOUNT: Addr = 0x0400_0006;       //  2    R      Vertical Counter (LY)
    pub const REG_BG0CNT: Addr = 0x0400_0008;       //  2    R/W    BG0 Control
    pub const REG_BG1CNT: Addr = 0x0400_000A;       //  2    R/W    BG1 Control
    pub const REG_BG2CNT: Addr = 0x0400_000C;       //  2    R/W    BG2 Control
    pub const REG_BG3CNT: Addr = 0x0400_000E;       //  2    R/W    BG3 Control
    pub const REG_BG0HOFS: Addr = 0x0400_0010;      //  2    W      BG0 X-Offset
    pub const REG_BG0VOFS: Addr = 0x0400_0012;      //  2    W      BG0 Y-Offset
    pub const REG_BG1HOFS: Addr = 0x0400_0014;      //  2    W      BG1 X-Offset
    pub const REG_BG1VOFS: Addr = 0x0400_0016;      //  2    W      BG1 Y-Offset
    pub const REG_BG2HOFS: Addr = 0x0400_0018;      //  2    W      BG2 X-Offset
    pub const REG_BG2VOFS: Addr = 0x0400_001A;      //  2    W      BG2 Y-Offset
    pub const REG_BG3HOFS: Addr = 0x0400_001C;      //  2    W      BG3 X-Offset
    pub const REG_BG3VOFS: Addr = 0x0400_001E;      //  2    W      BG3 Y-Offset
    pub const REG_BG2PA: Addr = 0x0400_0020;        //  2    W      BG2 Rotation/Scaling Parameter A (dx)
    pub const REG_BG2PB: Addr = 0x0400_0022;        //  2    W      BG2 Rotation/Scaling Parameter B (dmx)
    pub const REG_BG2PC: Addr = 0x0400_0024;        //  2    W      BG2 Rotation/Scaling Parameter C (dy)
    pub const REG_BG2PD: Addr = 0x0400_0026;        //  2    W      BG2 Rotation/Scaling Parameter D (dmy)
    pub const REG_BG2X_L: Addr = 0x0400_0028;       //  4    W      BG2 Reference Point X-Coordinate, lower 16 bit
    pub const REG_BG2X_H: Addr = 0x0400_002A;       //  4    W      BG2 Reference Point X-Coordinate, upper 16 bit
    pub const REG_BG2Y_L: Addr = 0x0400_002C;       //  4    W      BG2 Reference Point Y-Coordinate, lower 16 bit
    pub const REG_BG2Y_H: Addr = 0x0400_002E;       //  4    W      BG2 Reference Point Y-Coordinate, upper 16 bit
    pub const REG_BG3PA: Addr = 0x0400_0030;        //  2    W      BG3 Rotation/Scaling Parameter A (dx)
    pub const REG_BG3PB: Addr = 0x0400_0032;        //  2    W      BG3 Rotation/Scaling Parameter B (dmx)
    pub const REG_BG3PC: Addr = 0x0400_0034;        //  2    W      BG3 Rotation/Scaling Parameter C (dy)
    pub const REG_BG3PD: Addr = 0x0400_0036;        //  2    W      BG3 Rotation/Scaling Parameter D (dmy)
    pub const REG_BG3X_L: Addr = 0x0400_0038;       //  4    W      BG3 Reference Point X-Coordinate, lower 16 bit
    pub const REG_BG3X_H: Addr = 0x0400_003A;       //  4    W      BG3 Reference Point X-Coordinate, upper 16 bit
    pub const REG_BG3Y_L: Addr = 0x0400_003C;       //  4    W      BG3 Reference Point Y-Coordinate, lower 16 bit
    pub const REG_BG3Y_H: Addr = 0x0400_003E;       //  4    W      BG3 Reference Point Y-Coordinate, upper 16 bit
    pub const REG_WIN0H: Addr = 0x0400_0040;        //  2    W      Window 0 Horizontal Dimensions
    pub const REG_WIN1H: Addr = 0x0400_0042;        //  2    W      Window 1 Horizontal Dimensions
    pub const REG_WIN0V: Addr = 0x0400_0044;        //  2    W      Window 0 Vertical Dimensions
    pub const REG_WIN1V: Addr = 0x0400_0046;        //  2    W      Window 1 Vertical Dimensions
    pub const REG_WININ: Addr = 0x0400_0048;        //  2    R/W    Inside of Window 0 and 1
    pub const REG_WINOUT: Addr = 0x0400_004A;       //  2    R/W    Inside of OBJ Window & Outside of Windows
    pub const REG_MOSAIC: Addr = 0x0400_004C;       //  2    W      Mosaic Size
    pub const REG_BLDCNT: Addr = 0x0400_0050;       //  2    R/W    Color Special Effects Selection
    pub const REG_BLDALPHA: Addr = 0x0400_0052;     //  2    R/W    Alpha Blending Coefficients
    pub const REG_BLDY: Addr = 0x0400_0054;         //  2    W      Brightness (Fade-In/Out) Coefficient
    pub const SOUND_BASE: Addr = REG_SOUND1CNT_L;
    pub const REG_SOUND1CNT_L: Addr = 0x0400_0060;  //  2  R/W      Channel 1 Sweep register       (NR10)
    pub const REG_SOUND1CNT_H: Addr = 0x0400_0062;  //  2  R/W      Channel 1 Duty/Length/Envelope (NR11, NR12)
    pub const REG_SOUND1CNT_X: Addr = 0x0400_0064;  //  2  R/W      Channel 1 Frequency/Control    (NR13, NR14)
    pub const REG_SOUND2CNT_L: Addr = 0x0400_0068;  //  2  R/W      Channel 2 Duty/Length/Envelope (NR21, NR22)
    pub const REG_SOUND2CNT_H: Addr = 0x0400_006C;  //  2  R/W      Channel 2 Frequency/Control    (NR23, NR24)
    pub const REG_SOUND3CNT_L: Addr = 0x0400_0070;  //  2  R/W      Channel 3 Stop/Wave RAM select (NR30)
    pub const REG_SOUND3CNT_H: Addr = 0x0400_0072;  //  2  R/W      Channel 3 Length/Volume        (NR31, NR32)
    pub const REG_SOUND3CNT_X: Addr = 0x0400_0074;  //  2  R/W      Channel 3 Frequency/Control    (NR33, NR34)
    pub const REG_SOUND4CNT_L: Addr = 0x0400_0078;  //  2  R/W      Channel 4 Length/Envelope      (NR41, NR42)
    pub const REG_SOUND4CNT_H: Addr = 0x0400_007C;  //  2  R/W      Channel 4 Frequency/Control    (NR43, NR44)
    pub const REG_SOUNDCNT_L: Addr = 0x0400_0080;   //  2  R/W      Control Stereo/Volume/Enable   (NR50, NR51)
    pub const REG_SOUNDCNT_H: Addr = 0x0400_0082;   //  2  R/W      Control Mixing/DMA Control
    pub const REG_SOUNDCNT_X: Addr = 0x0400_0084;   //  2  R/W      Control Sound on/off           (NR52)
    pub const REG_SOUNDBIAS: Addr = 0x0400_0088;    //  2  R/W      Sound PWM Control
    pub const REG_WAVE_RAM: Addr = 0x0400_0090;     //              Channel 3 Wave Pattern RAM (2 banks!!)
    pub const REG_FIFO_A: Addr = 0x0400_00A0;       //  4    W      Channel A FIFO, Data 0-3
    pub const REG_FIFO_B: Addr = 0x0400_00A4;       //  4    W      Channel B FIFO, Data 0-3
    pub const SOUND_END: Addr = REG_FIFO_B+4;
    pub const DMA_BASE: Addr = REG_DMA0SAD;
    pub const REG_DMA0SAD: Addr = 0x0400_00B0;      //  4    W      DMA 0 Source Address
    pub const REG_DMA0DAD: Addr = 0x0400_00B4;      //  4    W      DMA 0 Destination Address
    pub const REG_DMA0CNT_L: Addr = 0x0400_00B8;    //  2    W      DMA 0 Word Count
    pub const REG_DMA0CNT_H: Addr = 0x0400_00BA;    //  2    R/W    DMA 0 Control
    pub const REG_DMA1SAD: Addr = 0x0400_00BC;      //  4    W      DMA 1 Source Address
    pub const REG_DMA1DAD: Addr = 0x0400_00C0;      //  4    W      DMA 1 Destination Address
    pub const REG_DMA1CNT_L: Addr = 0x0400_00C4;    //  2    W      DMA 1 Word Count
    pub const REG_DMA1CNT_H: Addr = 0x0400_00C6;    //  2    R/W    DMA 1 Control
    pub const REG_DMA2SAD: Addr = 0x0400_00C8;      //  4    W      DMA 2 Source Address
    pub const REG_DMA2DAD: Addr = 0x0400_00CC;      //  4    W      DMA 2 Destination Address
    pub const REG_DMA2CNT_L: Addr = 0x0400_00D0;    //  2    W      DMA 2 Word Count
    pub const REG_DMA2CNT_H: Addr = 0x0400_00D2;    //  2    R/W    DMA 2 Control
    pub const REG_DMA3SAD: Addr = 0x0400_00D4;      //  4    W      DMA 3 Source Address
    pub const REG_DMA3DAD: Addr = 0x0400_00D8;      //  4    W      DMA 3 Destination Address
    pub const REG_DMA3CNT_L: Addr = 0x0400_00DC;    //  2    W      DMA 3 Word Count
    pub const REG_DMA3CNT_H: Addr = 0x0400_00DE;    //  2    R/W    DMA 3 Control
    pub const REG_TM0CNT_L: Addr = 0x0400_0100;     //  2    R/W    Timer 0 Counter/Reload
    pub const REG_TM0CNT_H: Addr = 0x0400_0102;     //  2    R/W    Timer 0 Control
    pub const REG_TM1CNT_L: Addr = 0x0400_0104;     //  2    R/W    Timer 1 Counter/Reload
    pub const REG_TM1CNT_H: Addr = 0x0400_0106;     //  2    R/W    Timer 1 Control
    pub const REG_TM2CNT_L: Addr = 0x0400_0108;     //  2    R/W    Timer 2 Counter/Reload
    pub const REG_TM2CNT_H: Addr = 0x0400_010A;     //  2    R/W    Timer 2 Control
    pub const REG_TM3CNT_L: Addr = 0x0400_010C;     //  2    R/W    Timer 3 Counter/Reload
    pub const REG_TM3CNT_H: Addr = 0x0400_010E;     //  2    R/W    Timer 3 Control
    pub const REG_SIODATA32_L: Addr = 0x0400_0120;  //  2    R/W    SIO Data (Normal-32bit lower)
    pub const REG_SIODATA32_H: Addr = 0x0400_0122;  //  2    R/W    SIO Data (Normal-32bit upper)
    pub const REG_SIOMULTI0: Addr = 0x0400_0120;    //  2    R/W    SIO Data 0 (Multiplayer)
    pub const REG_SIOMULTI1: Addr = 0x0400_0122;    //  2    R/W    SIO Data 1 (Multiplayer)
    pub const REG_SIOMULTI2: Addr = 0x0400_0124;    //  2    R/W    SIO Data 2 (Multiplayer)
    pub const REG_SIOMULTI3: Addr = 0x0400_0126;    //  2    R/W    SIO Data 3 (Multiplayer)
    pub const REG_SIOCNT: Addr = 0x0400_0128;       //  2    R/W    SIO Control Register
    pub const REG_SIODATA8: Addr = 0x0400_012A;     //  2    R/W    SIO Data (Normal-8bit and UART Mode)
    pub const REG_KEYINPUT: Addr = 0x0400_0130;     //  2    R      Key Status
    pub const REG_KEYCNT: Addr = 0x0400_0132;       //  2    R/W    Key Interrupt Control
    pub const REG_RCNT: Addr = 0x0400_0134;         //  2    R/W    SIO Mode Select/General Purpose Data
    pub const REG_IR: Addr = 0x0400_0136;           //  -    -      Ancient - Infrared Register (Prototypes only)
    pub const REG_JOYCNT: Addr = 0x0400_0140;       //  2    R/W    SIO JOY Bus Control
    pub const REG_JOY_RECV: Addr = 0x0400_0150;     //  4    R/W    SIO JOY Bus Receive Data
    pub const REG_JOY_RECV_H: Addr = 0x0400_0152;
    pub const REG_JOY_TRANS: Addr = 0x0400_0154;    //  4    R/W    SIO JOY Bus Transmit Data
    pub const REG_JOY_TRANS_H: Addr = 0x0400_0156;
    pub const REG_JOYSTAT: Addr = 0x0400_0158;      //  2    R/?    SIO JOY Bus Receive Status
    pub const REG_IE: Addr = 0x0400_0200;           //  2    R/W    Interrupt Enable Register
    pub const REG_IF: Addr = 0x0400_0202;           //  2    R/W    Interrupt Request Flags / IRQ Acknowledge
    pub const REG_WAITCNT: Addr = 0x0400_0204;      //  2    R/W    Game Pak Waitstate Control
    pub const REG_IME: Addr = 0x0400_0208;          //  2    R/W    Interrupt Master Enable Register
    pub const REG_POSTFLG: Addr = 0x0400_0300;      //  1    R/W    Undocumented - Post Boot Flag
    pub const REG_HALTCNT: Addr = 0x0400_0301;      //  1    W      Undocumented - Power Down Control
    pub const REG_EXTWAITCNT_LO: Addr = 0x0400_0800;
    pub const REG_EXTWAITCNT_HI: Addr = 0x0400_0802;

    pub const REG_DEBUG_STRING: Addr = 0x04FF_F600;
    pub const REG_DEBUG_FLAGS: Addr = 0x04FF_F700;
    pub const REG_DEBUG_ENABLE: Addr = 0x04FF_F780;
}

pub fn io_reg_string(addr: u32) -> &'static str {
    match addr {
        REG_DISPCNT => "REG_DISPCNT",
        REG_DISPSTAT => "REG_DISPSTAT",
        REG_VCOUNT => "REG_VCOUNT",
        REG_BG0CNT => "REG_BG0CNT",
        REG_BG1CNT => "REG_BG1CNT",
        REG_BG2CNT => "REG_BG2CNT",
        REG_BG3CNT => "REG_BG3CNT",
        REG_BG0HOFS => "REG_BG0HOFS",
        REG_BG0VOFS => "REG_BG0VOFS",
        REG_BG1HOFS => "REG_BG1HOFS",
        REG_BG1VOFS => "REG_BG1VOFS",
        REG_BG2HOFS => "REG_BG2HOFS",
        REG_BG2VOFS => "REG_BG2VOFS",
        REG_BG3HOFS => "REG_BG3HOFS",
        REG_BG3VOFS => "REG_BG3VOFS",
        REG_BG2PA => "REG_BG2PA",
        REG_BG2PB => "REG_BG2PB",
        REG_BG2PC => "REG_BG2PC",
        REG_BG2PD => "REG_BG2PD",
        REG_BG2X_L => "REG_BG2X_L",
        REG_BG2X_H => "REG_BG2X_H",
        REG_BG2Y_L => "REG_BG2Y_L",
        REG_BG2Y_H => "REG_BG2Y_H",
        REG_BG3PA => "REG_BG3PA",
        REG_BG3PB => "REG_BG3PB",
        REG_BG3PC => "REG_BG3PC",
        REG_BG3PD => "REG_BG3PD",
        REG_BG3X_L => "REG_BG3X_L",
        REG_BG3X_H => "REG_BG3X_H",
        REG_BG3Y_L => "REG_BG3Y_L",
        REG_BG3Y_H => "REG_BG3Y_H",
        REG_WIN0H => "REG_WIN0H",
        REG_WIN1H => "REG_WIN1H",
        REG_WIN0V => "REG_WIN0V",
        REG_WIN1V => "REG_WIN1V",
        REG_WININ => "REG_WININ",
        REG_WINOUT => "REG_WINOUT",
        REG_MOSAIC => "REG_MOSAIC",
        REG_BLDCNT => "REG_BLDCNT",
        REG_BLDALPHA => "REG_BLDALPHA",
        REG_BLDY => "REG_BLDY",
        REG_SOUND1CNT_L => "REG_SOUND1CNT_L",
        REG_SOUND1CNT_H => "REG_SOUND1CNT_H",
        REG_SOUND1CNT_X => "REG_SOUND1CNT_X",
        REG_SOUND2CNT_L => "REG_SOUND2CNT_L",
        REG_SOUND2CNT_H => "REG_SOUND2CNT_H",
        REG_SOUND3CNT_L => "REG_SOUND3CNT_L",
        REG_SOUND3CNT_H => "REG_SOUND3CNT_H",
        REG_SOUND3CNT_X => "REG_SOUND3CNT_X",
        REG_SOUND4CNT_L => "REG_SOUND4CNT_L",
        REG_SOUND4CNT_H => "REG_SOUND4CNT_H",
        REG_SOUNDCNT_L => "REG_SOUNDCNT_L",
        REG_SOUNDCNT_H => "REG_SOUNDCNT_H",
        REG_SOUNDCNT_X => "REG_SOUNDCNT_X",
        REG_SOUNDBIAS => "REG_SOUNDBIAS",
        REG_WAVE_RAM => "REG_WAVE_RAM",
        REG_FIFO_A => "REG_FIFO_A",
        REG_FIFO_B => "REG_FIFO_B",
        REG_DMA0SAD => "REG_DMA0SAD",
        REG_DMA0DAD => "REG_DMA0DAD",
        REG_DMA0CNT_L => "REG_DMA0CNT_L",
        REG_DMA0CNT_H => "REG_DMA0CNT_H",
        REG_DMA1SAD => "REG_DMA1SAD",
        REG_DMA1DAD => "REG_DMA1DAD",
        REG_DMA1CNT_L => "REG_DMA1CNT_L",
        REG_DMA1CNT_H => "REG_DMA1CNT_H",
        REG_DMA2SAD => "REG_DMA2SAD",
        REG_DMA2DAD => "REG_DMA2DAD",
        REG_DMA2CNT_L => "REG_DMA2CNT_L",
        REG_DMA2CNT_H => "REG_DMA2CNT_H",
        REG_DMA3SAD => "REG_DMA3SAD",
        REG_DMA3DAD => "REG_DMA3DAD",
        REG_DMA3CNT_L => "REG_DMA3CNT_L",
        REG_DMA3CNT_H => "REG_DMA3CNT_H",
        REG_TM0CNT_L => "REG_TM0CNT_L",
        REG_TM0CNT_H => "REG_TM0CNT_H",
        REG_TM1CNT_L => "REG_TM1CNT_L",
        REG_TM1CNT_H => "REG_TM1CNT_H",
        REG_TM2CNT_L => "REG_TM2CNT_L",
        REG_TM2CNT_H => "REG_TM2CNT_H",
        REG_TM3CNT_L => "REG_TM3CNT_L",
        REG_TM3CNT_H => "REG_TM3CNT_H",
        REG_SIODATA32_L => "REG_SIODATA32_L",
        REG_SIODATA32_H => "REG_SIODATA32_H",
        REG_SIOCNT => "REG_SIOCNT",
        REG_SIODATA8 => "REG_SIODATA8",
        REG_KEYINPUT => "REG_KEYINPUT",
        REG_KEYCNT => "REG_KEYCNT",
        REG_RCNT => "REG_RCNT",
        REG_IR => "REG_IR",
        REG_JOYCNT => "REG_JOYCNT",
        REG_JOY_RECV => "REG_JOY_RECV",
        REG_JOY_TRANS => "REG_JOY_TRANS",
        REG_JOYSTAT => "REG_JOYSTAT",
        REG_IE => "REG_IE",
        REG_IF => "REG_IF",
        REG_WAITCNT => "REG_WAITCNT",
        REG_IME => "REG_IME",
        REG_POSTFLG => "REG_POSTFLG",
        REG_HALTCNT => "REG_HALTCNT",
        REG_EXTWAITCNT_LO => "REG_EXTWAITCNT_LO",
        REG_EXTWAITCNT_HI => "REG_EXTWAITCNT_HI",
        REG_DEBUG_STRING => "REG_DEBUG_STRING",
        REG_DEBUG_FLAGS => "REG_DEBUG_FLAGS",
        REG_DEBUG_ENABLE => "REG_DEBUG_ENABLE",
        _ => "UNKNOWN",
    }
}

fn sign_extend_i32(value: i32, size: u32) -> i32 {
    let shift = 32 - size;
    (value << shift) >> shift
}

#[cfg(test)]
mod haltcnt_tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    pub(super) fn test_io_devices() -> IoDevices {
        let interrupt_flags = Rc::new(Cell::new(Default::default()));
        let mut scheduler = Scheduler::new();
        let gpu = Box::new(Gpu::new(&mut scheduler, interrupt_flags.clone()));
        let sound = Box::new(SoundController::new(&mut scheduler, 32_768.0));
        IoDevices::new(
            InterruptController::new(interrupt_flags.clone()),
            gpu,
            DmaController::new(interrupt_flags.clone()),
            Timers::new(interrupt_flags),
            sound,
            scheduler.make_shared(),
        )
    }

    #[test]
    fn direct_sound_fifos_accept_byte_halfword_and_word_mmio_writes() {
        let mut io = test_io_devices();
        io.write_16(0x0084, 1 << 7); // Enable master sound.

        io.write_8(0x00a0, 0x11);
        io.write_16(0x00a2, 0x3322);
        io.write_32(0x00a4, 0x7766_5544);

        assert_eq!(io.sound.fifo_sample_count(0), 3);
        assert_eq!(io.sound.fifo_sample_count(1), 4);

        // Powering down clears both FIFOs and subsequent writes are ignored.
        io.write_16(0x0084, 0);
        assert_eq!(io.sound.fifo_sample_count(0), 0);
        assert_eq!(io.sound.fifo_sample_count(1), 0);

        io.write_8(0x00a0, 0x99);
        io.write_16(0x00a4, 0xbbaa);
        io.write_32(0x00a0, 0xddcc_bbaa);
        assert_eq!(io.sound.fifo_sample_count(0), 0);
        assert_eq!(io.sound.fifo_sample_count(1), 0);
    }

    #[test]
    fn normal_serial_registers_select_8_and_32_bit_data_windows() {
        let mut io = test_io_devices();
        io.write_16(0x0120, 0x5678);
        io.write_16(0x0122, 0x1234);
        assert_eq!(io.read_16(0x0120), 0);
        io.write_16(0x0128, 0x1000);
        io.write_16(0x0120, 0x5678);
        io.write_16(0x0122, 0x1234);
        assert_eq!(io.read_16(0x0120), 0x5678);
        assert_eq!(io.read_16(0x0122), 0x1234);
        io.write_16(0x0128, 0);
        io.write_16(0x012a, 0xabcd);
        assert_eq!(io.read_16(0x012a), 0x00cd);
    }

    #[test]
    fn normal_serial_completion_does_not_clear_multiplayer_transfer() {
        let mut io = test_io_devices();
        io.write_16(0x0128, 0x2000);
        io.serial.set_multiplayer_link_status(false, true, None);
        io.write_16(0x0128, 0x2080);

        assert!(io.serial.multiplayer_transfer_active());
        assert!(!io.serial.complete_transfer());
        assert!(io.serial.multiplayer_transfer_active());
        assert_ne!(io.read_16(0x0128) & 0x0080, 0);
    }

    #[test]
    fn multiplayer_serial_data_register_window_is_fully_mapped() {
        let mut io = test_io_devices();
        io.write_16(0x0128, 0x2000);

        // All four 16-bit multiplayer receive slots share the 0x120..=0x126
        // aperture. Until a transfer supplies remote words, each slot is FFFF.
        for addr in [0x0120, 0x0122, 0x0124, 0x0126] {
            assert_eq!(io.read_16(addr), 0xffff, "unmapped multiplayer slot {addr:#06x}");
        }
    }

    #[test]
    fn multiplayer_receive_slots_are_independent_read_write_registers() {
        let mut io = test_io_devices();
        io.write_16(0x0128, 0x2000);

        for (addr, value) in [
            (0x0120, 0x1111),
            (0x0122, 0x2222),
            (0x0124, 0x3333),
            (0x0126, 0x4444),
        ] {
            io.write_16(addr, value);
        }

        assert_eq!(io.read_16(0x0120), 0x1111);
        assert_eq!(io.read_16(0x0122), 0x2222);
        assert_eq!(io.read_16(0x0124), 0x3333);
        assert_eq!(io.read_16(0x0126), 0x4444);
    }

    #[test]
    fn disconnected_multiplayer_slave_cannot_start_a_transfer() {
        let mut io = test_io_devices();
        io.write_16(0x0128, 0x2081);

        assert_eq!(io.read_16(0x0128) & 0x0080, 0);
        assert!(!io.serial.transfer_active);
        assert_ne!(io.scheduler.peek_next(), Some(EventType::SerialTransferComplete));
    }

    #[test]
    fn multiplayer_send_register_is_distinct_from_normal_8_bit_data() {
        let mut io = test_io_devices();

        io.write_16(0x012a, 0x00a5);
        assert_eq!(io.read_16(0x012a), 0x00a5);

        io.write_16(0x0128, 0x2000);
        io.write_16(0x012a, 0xbeef);
        assert_eq!(io.read_16(0x012a), 0xbeef);

        // Switching back to normal 8-bit mode restores the byte-wide view.
        io.write_16(0x0128, 0);
        assert_eq!(io.read_16(0x012a), 0x00a5);
    }

    #[test]
    fn multiplayer_si_and_sd_terminal_bits_are_read_only_when_disconnected() {
        let mut io = test_io_devices();

        // With no cable, SI is high (child) while SD is low (not all GBAs ready).
        // Attempt to set SD, ID, error and Start/Busy bits; all remain read-only.
        io.write_16(0x0128, 0x20fb);
        assert_eq!(io.read_16(0x0128) & 0x00fc, 0x0004);

        // Clearing the read-only status fields must not change their values.
        io.write_16(0x0128, 0x2003);
        let status = io.read_16(0x0128);
        assert_eq!(status & 0x007c, 0x0004);
        assert_eq!(status & 0x0030, 0);
    }

    #[test]
    fn uart_configuration_reports_baud_width_and_parity() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0080 | 0x0200 | 0x0008 | 0x0003;

        assert_eq!(io.serial.uart_baud_rate(), Some(115_200));
        assert_eq!(io.serial.uart_data_bits(), Some(8));
        assert_eq!(io.serial.uart_parity(), Some(Some(true)));

        io.serial.control = 0x3000 | 0x0001;
        assert_eq!(io.serial.uart_baud_rate(), Some(38_400));
        assert_eq!(io.serial.uart_data_bits(), Some(7));
        assert_eq!(io.serial.uart_parity(), Some(None));
    }

    #[test]
    fn uart_fifo_transmit_requires_completion_before_next_byte() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0100 | 0x0400;
        io.serial.uart_tx_fifo[..2].copy_from_slice(&[0x12, 0x34]);
        io.serial.uart_tx_len = 2;

        assert_eq!(io.serial.uart_take_transmit_byte(), Some(0x12));
        assert_eq!(io.serial.uart_take_transmit_byte(), None);
        assert!(!io.serial.uart_transmit_completed() && io.serial.uart_tx_in_flight == false);
        assert_eq!(io.serial.uart_take_transmit_byte(), Some(0x34));
        assert!(!io.serial.uart_transmit_completed());
        assert_eq!(io.serial.uart_tx_len, 0);
        assert!(!io.serial.uart_tx_in_flight);
    }


    #[test]
    fn uart_cts_blocks_transmission_until_external_peer_is_ready() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0100 | 0x0400 | 0x0004;
        io.serial.uart_tx_fifo[0] = 0xa5;
        io.serial.uart_tx_len = 1;

        // CTS gating must not consume the queued byte or mark it in flight.
        assert_eq!(io.serial.uart_take_transmit_byte(), None);
        assert_eq!(io.serial.uart_tx_len, 1);
        assert!(!io.serial.uart_tx_in_flight);

        io.serial.set_uart_cts_ready(true);
        assert_eq!(io.serial.uart_take_transmit_byte(), Some(0xa5));
        assert_eq!(io.serial.uart_tx_len, 0);
        assert!(io.serial.uart_tx_in_flight);
    }


    #[test]
    fn uart_cts_changes_only_gate_the_next_frame_not_the_in_flight_frame() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0100 | 0x0400 | 0x0004;
        io.serial.uart_tx_fifo[..2].copy_from_slice(&[0x12, 0x34]);
        io.serial.uart_tx_len = 2;
        io.serial.set_uart_cts_ready(true);

        assert_eq!(io.serial.uart_take_transmit_byte(), Some(0x12));
        io.serial.set_uart_cts_ready(false);

        // CTS cannot truncate a frame whose start bit has already been sent.
        assert!(!io.serial.uart_transmit_completed());
        assert_eq!(io.serial.uart_tx_len, 1);
        assert_eq!(io.serial.uart_take_transmit_byte(), None);
        assert_eq!(io.serial.uart_tx_len, 1);

        io.serial.set_uart_cts_ready(true);
        assert_eq!(io.serial.uart_take_transmit_byte(), Some(0x34));
    }

    #[test]
    fn uart_cts_disabled_allows_transmission_without_peer_ready_signal() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0400;
        io.serial.uart_tx_data = 0xa5;
        io.serial.uart_tx_full = true;
        io.serial.set_uart_cts_ready(false);

        assert_eq!(io.serial.uart_take_transmit_byte(), Some(0xa5));
        assert!(io.serial.uart_tx_in_flight);
    }

    #[test]
    fn uart_receive_fifo_reports_overflow_and_preserves_queued_bytes() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0100 | 0x0800;
        for value in 0..4 {
            io.serial.uart_receive_byte(value, false);
        }

        assert_eq!(io.serial.uart_rx_len, 4);
        assert!(!io.serial.uart_receive_byte(0xaa, false));
        assert!(io.serial.uart_error);
        assert_eq!(io.serial.read_register(REG_SIODATA8), 0);
        assert_eq!(io.serial.uart_rx_len, 3);
        assert_eq!(io.serial.read_register(REG_SIODATA8), 1);
    }

    #[test]
    fn uart_receive_frame_error_sets_error_without_enqueuing_data_and_requests_irq() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0800 | 0x4000;

        assert!(io.serial.uart_receive_byte(0x55, true));
        assert!(io.serial.uart_error);
        assert!(!io.serial.uart_rx_ready);
        assert_eq!(io.serial.read_register(REG_SIODATA8), 0);

        let status = io.serial.read_register(REG_SIOCNT);
        assert_ne!(status & 0x0040, 0);
        assert!(!io.serial.uart_error);
    }

    #[test]
    fn uart_seven_bit_receive_masks_the_high_data_bit() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0800;

        assert!(!io.serial.uart_receive_byte(0xff, false));
        assert!(io.serial.uart_rx_ready);
        assert_eq!(io.serial.read_register(REG_SIODATA8), 0x7f);
        assert!(!io.serial.uart_rx_ready);
    }

    #[test]
    fn normal_serial_internal_clock_uses_hardware_transfer_cycles() {
        let mut io = test_io_devices();
        io.write_16(0x0128, 0x4081);
        assert_eq!(io.scheduler.get_cycles_to_next_event(), 512);
        io.scheduler.cancel_pending(EventType::SerialTransferComplete);
        io.write_16(0x0128, 0x5083);
        assert_eq!(io.scheduler.get_cycles_to_next_event(), 256);
    }

    #[test]
    fn gpio_si_falling_edge_requests_serial_irq_only_when_enabled() {
        let mut io = test_io_devices();
        io.write_16(0x0134, 0x8100);
        assert_eq!(io.read_16(0x0134), 0x810f);

        io.set_serial_gpio_inputs(0x0b);
        assert_eq!(io.read_16(0x0134), 0x810b);
        assert_ne!(io.intc.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16), 0);

        io.intc.clear(1 << Interrupt::SerialCommunication as u16);
        io.set_serial_gpio_inputs(0x0f);
        assert_eq!(io.intc.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16), 0);
        io.set_serial_gpio_inputs(0x0b);
        assert_ne!(io.intc.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16), 0);
    }

    #[test]
    fn gpio_si_output_ignores_external_input_edges_for_irq() {
        let mut io = test_io_devices();

        // SI (RCNT bit 6) is configured as an output and starts high.
        io.write_16(0x0134, 0x8144);
        assert_eq!(io.serial_gpio_output_state(), Some((0x04, 0x04)));

        io.set_serial_gpio_inputs(0x0b);
        assert_eq!(
            io.intc.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0,
        );
        assert_eq!(io.read_16(0x0134) & 0x0004, 0x0004);

        // A low output latch is still driven by the GBA; external input changes
        // must not synthesize an SI falling-edge interrupt.
        io.write_16(0x0134, 0x8140);
        io.set_serial_gpio_inputs(0x0f);
        assert_eq!(
            io.intc.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0,
        );
        assert_eq!(io.serial_gpio_output_state(), Some((0x04, 0x00)));
    }

    #[test]
    fn gpio_output_state_exposes_only_enabled_gba_driven_pins() {
        let mut io = test_io_devices();
        assert_eq!(io.serial_gpio_output_state(), None);

        // SC and SI are outputs; only SI is driven high.
        io.write_16(0x0134, 0x8054);
        assert_eq!(io.serial_gpio_output_state(), Some((0x05, 0x04)));

        // Direction changes are reflected immediately and GPIO mode is required.
        io.write_16(0x0134, 0x80a1);
        assert_eq!(io.serial_gpio_output_state(), Some((0x0a, 0x00)));
        io.write_16(0x0134, 0xc0a1);
        assert_eq!(io.serial_gpio_output_state(), None);
    }

    #[test]
    fn gpio_rcnt_reads_output_latches_and_pulled_up_input_pins() {
        let mut io = test_io_devices();

        io.write_16(0x0134, 0x80a0);
        assert_eq!(io.read_16(0x0134), 0x80a5);

        io.write_16(0x0134, 0x81aa);
        assert_eq!(io.read_16(0x0134), 0x81af);

        // RCNT top bits distinguish GPIO mode (10) from JOYBUS mode (11).
        io.write_16(0x0134, 0xc1fa);
        assert_eq!(io.read_16(0x0134) & 0xc000, 0xc000);
        io.write_16(0x0134, 0x81fa);
        assert_eq!(io.read_16(0x0134) & 0xc000, 0x8000);
    }

    #[test]
    fn gpio_and_joybus_rcnt_modes_do_not_start_normal_serial_transfers() {
        let mut io = test_io_devices();
        for rcnt in [0x8000, 0xc000] {
            io.write_16(0x0134, rcnt);
            io.write_16(0x0128, 0x4081);
            assert!(!io.serial.transfer_active);
            assert_eq!(io.read_16(0x0128) & 0x0080, 0);
            assert_ne!(io.scheduler.peek_next(), Some(EventType::SerialTransferComplete));
        }
    }

    #[test]
    fn normal_serial_external_clock_remains_busy_without_clock_edges() {
        let mut io = test_io_devices();
        io.write_16(0x0128, 0x4080);
        assert_eq!(io.read_16(0x0128) & 0x0080, 0x0080);
        assert_ne!(io.scheduler.peek_next(), Some(EventType::SerialTransferComplete));
    }

    #[test]
    fn joybus_registers_are_only_active_in_joybus_mode() {
        let mut io = test_io_devices();
        io.write_16(0x0140, 0x0040);
        assert_eq!(io.read_16(0x0140), 0);
        // The host adapter must not be able to inject a JOYBUS command while
        // the serial port is in its reset/default mode.
        assert!(io.joybus_execute_host_command(0xff, [0; 4]).is_none());
        assert_eq!(io.serial.joybus.control, 0);

        io.write_16(0x0134, 0xc000);
        io.write_16(0x0140, 0xffff);
        assert_eq!(io.read_16(0x0140), 0x0020);
        io.joybus_execute_host_command(0xff, [0; 4]).unwrap();
        io.joybus_execute_host_command(0x15, [0; 4]).unwrap();
        io.joybus_execute_host_command(0x14, [0; 4]).unwrap();
        assert_eq!(io.read_16(0x0140), 0x0027);
        io.write_16(0x0140, 0x0003);
        assert_eq!(io.read_16(0x0140), 0x0004);
        io.write_16(0x0140, 0x0004);
        assert_eq!(io.read_16(0x0140), 0x0000);
    }

    #[test]
    fn joybus_data_registers_and_status_flags_follow_access_width_rules() {
        let mut io = test_io_devices();
        io.write_16(0x0134, 0xc000);
        io.write_16(0x0150, 0x5678);
        io.write_16(0x0152, 0x1234);
        assert_eq!(io.serial.joybus.receive, 0x1234_5678);
        io.write_16(0x0158, 0x0030);
        assert_eq!(io.read_16(0x0158), 0x0030);

        assert!(io.joybus_write_transmit_word(0x89ab_cdef));
        assert_eq!(io.read_16(0x0154), 0xcdef);
        assert_eq!(io.read_16(0x0156), 0x89ab);
        assert_eq!(io.read_16(0x0158), 0x0032);
        io.write_16(0x0158, 0x0038);
        assert_eq!(io.joybus_read_receive_word(), Some(0x1234_5678));
        assert_eq!(io.read_16(0x0158), 0x0032);
    }

    #[test]
    fn joybus_host_adapter_rejects_commands_and_register_access_outside_joybus_mode() {
        let mut io = test_io_devices();

        // RCNT GPIO mode must not expose the JOYBUS host command adapter.
        io.write_16(0x0134, 0x8000);
        assert!(io.joybus_execute_host_command(0xff, [0; 4]).is_none());
        assert!(!io.joybus_write_transmit_word(0x1234_5678));
        assert_eq!(io.joybus_read_receive_word(), None);

        // Switching to JOYBUS mode enables the adapter.
        io.write_16(0x0134, 0xc000);
        assert!(io.joybus_execute_host_command(0x00, [0; 4]).is_some());
        assert!(io.joybus_write_transmit_word(0x1234_5678));

        // Leaving JOYBUS mode immediately hides the adapter again.
        io.write_16(0x0134, 0x0000);
        assert!(io.joybus_execute_host_command(0x00, [0; 4]).is_none());
        assert!(!io.joybus_write_transmit_word(0));
        assert_eq!(io.joybus_read_receive_word(), None);
    }

    #[test]
    fn joybus_receive_status_flag_requires_a_word_transmit_write() {
        let mut io = test_io_devices();
        io.write_16(0x0134, 0xc000);

        // Halfword writes update the data register but do not complete a word write.
        io.write_16(0x0154, 0x5678);
        io.write_16(0x0156, 0x1234);
        assert_eq!(io.read_16(0x0158) & (1 << 1), 0);
        assert_eq!(io.read_32(0x0154), 0x1234_5678);

        // A 32-bit JOY_TRANS write raises JOYSTAT Receive Status Flag.
        io.write_32(0x0154, 0x89ab_cdef);
        assert_eq!(io.read_16(0x0158) & (1 << 1), 1 << 1);
        assert_eq!(io.read_32(0x0154), 0x89ab_cdef);

        // The flag is acknowledged by the remote JOYBUS Data Read command.
        io.joybus_execute_host_command(0x14, [0; 4]).unwrap();
        assert_eq!(io.read_16(0x0158) & (1 << 1), 0);
    }

    #[test]
    fn joybus_receive_status_clears_only_on_a_32_bit_receive_register_read() {
        let mut io = test_io_devices();
        io.write_16(0x0134, 0xc000);

        let (_, _, _) = io.joybus_execute_host_command(0x15, [0x78, 0x56, 0x34, 0x12]).unwrap();
        assert_eq!(io.read_16(0x0158) & (1 << 3), 1 << 3);

        // A halfword read is not the documented word-read acknowledgement.
        assert_eq!(io.read_16(0x0150), 0x5678);
        assert_eq!(io.read_16(0x0158) & (1 << 3), 1 << 3);

        // A 32-bit read of JOY_RECV consumes the status flag.
        assert_eq!(io.read_32(0x0150), 0x1234_5678);
        assert_eq!(io.read_16(0x0158) & (1 << 3), 0);
    }

    #[test]
    fn joybus_type_status_request_returns_device_type_and_status_without_completion_irq() {
        let mut io = test_io_devices();
        io.write_16(0x0134, 0xc000);
        io.write_16(0x0140, 0x0020);
        io.write_16(0x0158, 0x0030);

        let (response, len, request_irq) =
            io.joybus_execute_host_command(0x00, [0; 4]).unwrap();

        assert_eq!(len, 3);
        assert_eq!(&response[..len], &[0x00, 0x04, 0x30]);
        assert!(!request_irq);
        assert_eq!(io.read_16(0x0140), 0x0020);
        assert_eq!(io.read_16(0x0158), 0x0030);
    }

    #[test]
    fn joybus_host_commands_gate_all_documented_irqs_with_control_bit_five() {
        let mut io = test_io_devices();
        io.write_16(0x0134, 0xc000);

        // Bit 6 is not the documented IRQ enable and must not request an IRQ.
        io.write_16(0x0140, 0x0040);
        let (_, _, bit_six_irq) = io.joybus_execute_host_command(0xff, [0; 4]).unwrap();
        assert!(!bit_six_irq);
        assert_eq!(io.read_16(0x0140), 0x0001);

        // Bit 5 gates Device Reset, Data Write and Data Read IRQ requests.
        io.write_16(0x0140, 0x0020);
        let (reset_response, reset_len, reset_irq) = io.joybus_execute_host_command(0xff, [0; 4]).unwrap();
        assert_eq!(reset_len, 3);
        assert_eq!(&reset_response[..3], &[0x00, 0x04, 0x00]);
        assert!(reset_irq);
        assert_eq!(io.read_16(0x0140), 0x0021);

        let (write_response, write_len, write_irq) = io.joybus_execute_host_command(0x15, [0x78, 0x56, 0x34, 0x12]).unwrap();
        assert_eq!(write_len, 1);
        assert_eq!(write_response[0], 0x08);
        assert!(write_irq);
        assert_eq!(io.serial.joybus.receive, 0x1234_5678);
        assert_eq!(io.read_16(0x0140), 0x0023);
        assert_eq!(io.read_16(0x0158), 0x0008);

        // The manual's transfer table sends JOY_TRANS_L low byte, JOY_TRANS_L
        // high byte, JOY_TRANS_H low byte, then JOY_TRANS_H high byte.
        // Bit order within each byte is MSB-first; byte order is not a u32 BE dump.
        assert!(io.joybus_write_transmit_word(0x1234_5678));
        let (read_response, read_len, read_irq) = io.joybus_execute_host_command(0x14, [0; 4]).unwrap();
        assert_eq!(read_len, 5);
        assert!(read_irq);
        assert_eq!(&read_response[..4], &[0x78, 0x56, 0x34, 0x12]);
        assert_eq!(read_response[4], 0x000a);
        assert_eq!(io.read_16(0x0140), 0x0027);
        assert_eq!(io.read_16(0x0158), 0x0008);
        assert_eq!(io.joybus_read_receive_word(), Some(0x1234_5678));
        assert_eq!(io.read_16(0x0158), 0x0000);

        io.write_16(0x0140, 0x0000);
        let (_, _, irq_disabled) = io.joybus_execute_host_command(0x15, [1, 2, 3, 4]).unwrap();
        assert!(!irq_disabled);
        assert!(io.joybus_execute_host_command(0x99, [0; 4]).is_none());
    }

    #[test]
    fn green_swap_register_reads_and_writes_only_bit_zero() {
        let mut io = test_io_devices();
        assert_eq!(io.read_16(0x0002), 0);
        io.write_16(0x0002, 0xffff);
        assert!(io.gpu.green_swap);
        assert_eq!(io.read_16(0x0002), 1);
        io.write_16(0x0002, 0xfffe);
        assert!(!io.gpu.green_swap);
        assert_eq!(io.read_16(0x0002), 0);
    }

    #[test]
    fn sound_bias_changes_preserve_elapsed_time_across_repeated_rate_changes() {
        let mut io = test_io_devices();
        io.write_16(0x0084, 0x0080);
        io.scheduler.update(200);

        // 32,768 Hz -> 131,072 Hz: the 200 cycles elapsed in the old
        // 512-cycle interval must be committed before restarting the event.
        io.write_16(0x0088, 0xc200);
        assert_eq!(io.sound.emulated_cycles_for_test(), 200);
        assert_eq!(io.sound.sample_period(), 64);
        assert_eq!(io.scheduler.get_cycles_to_next_event(), 64);

        // A second change 20 cycles later advances only those 20 new cycles,
        // not the full elapsed time since the previous audio sample.
        io.scheduler.update(20);
        io.write_16(0x0088, 0x8200);
        assert_eq!(io.sound.emulated_cycles_for_test(), 220);
        assert_eq!(io.sound.sample_period(), 128);
        assert_eq!(io.scheduler.get_cycles_to_next_event(), 128);
    }

    #[test]
    fn sound_bias_write_at_due_sample_deadline_commits_the_old_interval() {
        let mut io = test_io_devices();
        io.write_16(0x0084, 1 << 7); // Enable master sound.

        // Let the first 512-cycle sample interval become due without dispatching
        // it, matching an MMIO write that occurs before the scheduler drains.
        io.scheduler.update(512);
        assert_eq!(
            io.scheduler.cycles_until_event(EventType::Apu(ApuEvent::Sample)),
            Some(0),
        );

        io.write_16(0x0088, 0xc200); // Switch from 512 to 64 cycles/sample.

        assert_eq!(
            io.sound.emulated_cycles_for_test(),
            512,
            "the due sample must observe all cycles from its previous interval",
        );
        assert_eq!(
            io.scheduler.cycles_until_event(EventType::Apu(ApuEvent::Sample)),
            Some(0),
            "a due sample must remain queued instead of being replaced",
        );
    }

    #[test]
    fn sound_bias_write_reschedules_the_next_audio_sample() {
        let mut io = test_io_devices();
        assert_eq!(io.scheduler.get_cycles_to_next_event(), 512);

        io.write_16(0x0088, 0xc200);

        assert_eq!(io.sound.sample_period(), 64);
        assert_eq!(io.scheduler.get_cycles_to_next_event(), 64);
    }

    #[test]
    fn extended_waitcnt_halfword_masks_match_documented_bit_layout() {
        // Low bits 0-3 and 5 are implemented/read-write; bit 4 and 6-15
        // are reserved. In the high halfword, bits 8-15 map to register
        // bits 24-31; bits 0-7 (register bits 16-23) are unused.
        assert_eq!(mask_extended_waitcnt_low(u16::MAX), 0x002f);
        assert_eq!(mask_extended_waitcnt_high(u16::MAX), 0xff00);
        assert_eq!(mask_extended_waitcnt_high(0x0f00), 0x0f00);
        assert_eq!(mask_extended_waitcnt_high(0x00ff), 0);
    }

    #[test]
    fn waitcnt_write_mask_discards_reserved_and_read_only_bits() {
        assert_eq!(mask_waitcnt_write(u16::MAX), 0x5fff);
        assert_eq!(mask_waitcnt_write(0x8000), 0);
        assert_eq!(mask_waitcnt_write(0x2000), 0);
        assert_eq!(mask_waitcnt_write(0x4000), 0x4000);
    }

    #[test]
    fn post_boot_flag_uses_only_bit_zero() {
        let mut io = test_io_devices();

        io.write_16(0x0300, 0x0002);
        assert!(!io.post_boot_flag);
        assert_eq!(io.read_16(0x0300), 0);

        io.write_16(0x0300, 0xffff);
        assert!(io.post_boot_flag);
        assert_eq!(io.read_16(0x0300), 1);

        io.write_8(0x0300, 0x02);
        assert!(!io.post_boot_flag);
        io.write_8(0x0300, 0xff);
        assert!(io.post_boot_flag);
    }

    #[test]
    fn keycnt_readback_masks_reserved_bits() {
        let mut io = test_io_devices();
        io.write_16(0x0132, 0xffff);
        assert_eq!(io.keycnt, 0xc3ff);
        assert_eq!(io.read_16(0x0132), 0xc3ff);
    }

    #[test]
    fn interrupt_registers_mask_reserved_bits_and_honor_ime_bit_zero() {
        let mut io = test_io_devices();
        io.write_16(0x0200, u16::MAX);
        assert_eq!(io.read_16(0x0200), INTERRUPT_REGISTER_MASK);

        crate::interrupt::signal_irq(
            &io.intc.interrupt_flags,
            crate::interrupt::Interrupt::Timer0_Overflow,
        );
        assert_eq!(io.read_16(0x0202), 1 << 3);
        assert!(!io.intc.irq_pending());

        // IME only implements bit 0; reserved bits must not enable IRQs.
        io.write_16(0x0208, 0x0002);
        assert_eq!(io.read_16(0x0208), 0);
        assert!(!io.intc.irq_pending());

        io.write_16(0x0208, 0x8001);
        assert_eq!(io.read_16(0x0208), 1);
        assert!(io.intc.irq_pending());

        // IF is write-one-to-clear, with only the 14 defined IRQ bits decoded.
        io.write_16(0x0202, u16::MAX);
        assert_eq!(io.read_16(0x0202), 0);
        assert!(!io.intc.irq_pending());
    }

    #[test]
    fn byte_write_to_haltcnt_enters_stop_mode() {
        let mut io = test_io_devices();
        io.write_8(0x0301, 0x80);
        assert_eq!(
            io.haltcnt,
            HaltState::Stop(keypad::KEYINPUT_ALL_RELEASED)
        );
    }

    #[test]
    fn byte_write_to_haltcnt_without_stop_bit_enters_halt_mode() {
        let mut io = test_io_devices();
        io.write_8(0x0301, 0x00);
        assert_eq!(io.haltcnt, HaltState::Halt);
    }
}



#[cfg(test)]
mod uart_frame_tests {
    use super::{GBA_CPU_CLOCK_HZ, UartBitClock, UartFrame, UartFrameError};

    #[test]
    fn uart_frames_round_trip_all_width_and_parity_modes() {
        for data_bits in [7, 8] {
            for parity in [None, Some(false), Some(true)] {
                for value in 0u8..=u8::MAX {
                    let frame = UartFrame::encode(value, data_bits, parity).unwrap();
                    let expected = if data_bits == 7 { value & 0x7f } else { value };
                    assert_eq!(frame.bit_count(), 1 + data_bits as usize + usize::from(parity.is_some()) + 1);
                    assert_eq!(UartFrame::decode(frame.bits(), data_bits, parity), Ok(expected));
                }
            }
        }
    }

    #[test]
    fn uart_bit_clock_distributes_fractional_cycles_without_long_term_drift() {
        let mut clock = UartBitClock::new(16_777_216, 115_200).unwrap();
        let mut elapsed = 0u64;
        for bit_count in 1..=10_000u64 {
            elapsed += clock.next_bit_cycles() as u64;
            assert_eq!(elapsed, bit_count * 16_777_216 / 115_200);
        }
    }

    #[test]
    fn uart_frame_clock_preserves_fractional_phase_across_consecutive_frames() {
        for baud in [9_600, 38_400, 57_600, 115_200] {
            let mut frame_clock = UartBitClock::new(GBA_CPU_CLOCK_HZ, baud).unwrap();
            let mut bit_clock = UartBitClock::new(GBA_CPU_CLOCK_HZ, baud).unwrap();

            for _ in 0..10_000 {
                let frame_cycles = frame_clock.next_frame_cycles(10);
                let bit_cycles: u64 = (0..10)
                    .map(|_| bit_clock.next_bit_cycles() as u64)
                    .sum();

                assert_eq!(frame_cycles, bit_cycles, "baud={baud}");
                assert_eq!(frame_clock.remainder(), bit_clock.remainder());
            }
        }
    }

    #[test]
    fn uart_bit_clock_restores_fractional_phase_exactly() {
        let mut original = UartBitClock::new(16_777_216, 115_200).unwrap();
        for _ in 0..137 {
            original.next_bit_cycles();
        }

        let mut restored = UartBitClock::new_with_remainder(
            16_777_216,
            115_200,
            original.remainder(),
        )
        .expect("saved fractional phase should restore");
        for _ in 0..10_000 {
            assert_eq!(original.next_bit_cycles(), restored.next_bit_cycles());
        }
        assert!(UartBitClock::new_with_remainder(16_777_216, 115_200, 115_200).is_none());
    }

    #[test]
    fn uart_bit_clock_rejects_invalid_frequencies() {
        assert!(UartBitClock::new(0, 9_600).is_none());
        assert!(UartBitClock::new(16_777_216, 0).is_none());
        assert!(UartBitClock::new(9_600, 16_777_216).is_none());
    }

    #[test]
    fn uart_frame_decoder_reports_start_parity_stop_and_length_errors() {
        let frame = UartFrame::encode(0xa5, 8, Some(false)).unwrap();
        let mut bits = frame.bits().to_vec();

        bits[0] = true;
        assert_eq!(UartFrame::decode(&bits, 8, Some(false)), Err(UartFrameError::StartBitHigh));
        bits[0] = false;

        bits[9] = !bits[9];
        assert_eq!(UartFrame::decode(&bits, 8, Some(false)), Err(UartFrameError::ParityMismatch));
        bits[9] = !bits[9];

        bits[10] = false;
        assert_eq!(UartFrame::decode(&bits, 8, Some(false)), Err(UartFrameError::StopBitLow));
        assert_eq!(UartFrame::decode(&bits[..10], 8, Some(false)), Err(UartFrameError::InvalidLength));
        assert_eq!(UartFrame::decode(&bits, 6, None), Err(UartFrameError::InvalidDataWidth));
    }
}


#[cfg(test)]
mod uart_fifo_state_tests {
    use super::*;
    use super::haltcnt_tests::test_io_devices;

    #[test]
    fn malformed_uart_fifo_lengths_are_clamped_before_access() {
        let mut serial = SerialController::default();
        // UART mode, TX/RX enabled, FIFO enabled and serial IRQ enabled.
        serial.control = 0x7d00;
        serial.uart_tx_len = u8::MAX;
        serial.uart_rx_len = u8::MAX;

        // A receive overrun against the recovered full FIFO reports the
        // normal error IRQ instead of indexing beyond the four-byte array.
        assert!(serial.uart_receive_byte(0x55, false));
        assert_eq!(serial.uart_rx_len, 4);

        let status = serial.read_register(REG_SIOCNT);
        assert_ne!(status & 0x0010, 0, "TX FIFO full status must be restored");
        assert_eq!(status & 0x0020, 0, "RX FIFO must not report empty");
        assert_ne!(status & 0x0040, 0, "RX overrun must set the error flag");

        // TX FIFO length is normalized before the fixed-size FIFO is read.
        assert_eq!(serial.uart_take_transmit_byte(), Some(0));
        assert_eq!(serial.uart_tx_len, 3);
    }

    #[test]
    fn uart_fifo_frame_error_preserves_already_received_bytes() {
        let mut io = test_io_devices();
        io.serial.control = 0x3000 | 0x0100 | 0x0800 | 0x4000;

        for (index, value) in [0x12, 0x34, 0x56, 0x78].into_iter().enumerate() {
            assert_eq!(io.serial.uart_receive_byte(value, false), index == 3);
        }
        assert!(io.serial.uart_receive_byte(0xa5, true));
        assert_eq!(io.serial.uart_rx_len, 4);
        assert!(io.serial.uart_error);

        let status = io.serial.read_register(REG_SIOCNT);
        assert_ne!(status & 0x0040, 0, "framing/parity error must remain visible until SIOCNT is read");
        assert!(!io.serial.uart_error);

        for expected in [0x12, 0x34, 0x56, 0x78] {
            assert_eq!(io.serial.read_register(REG_SIODATA8), expected);
        }
        assert_eq!(io.serial.uart_rx_len, 0);
    }

    #[test]
    fn gpio_si_direction_changes_do_not_create_synthetic_falling_edges() {
        let mut io = test_io_devices();
        let irq_mask = 1 << Interrupt::SerialCommunication as u16;

        // Start with SI as an input held high, then produce a real falling edge.
        io.write_16(0x0134, 0x8100);
        io.set_serial_gpio_inputs(0x0f);
        io.set_serial_gpio_inputs(0x0b);
        assert_ne!(io.intc.interrupt_flags.get().value() & irq_mask, 0);

        io.intc.clear(irq_mask);
        io.set_serial_gpio_inputs(0x0f);

        // Drive SI high as an output. External low levels must not be seen as
        // pin transitions while the GBA owns the line.
        io.write_16(0x0134, 0x8144);
        io.set_serial_gpio_inputs(0x0b);
        assert_eq!(io.intc.interrupt_flags.get().value() & irq_mask, 0);

        // Releasing SI while the external line is already low is not itself
        // a falling edge. Only a subsequent high-to-low transition may IRQ.
        io.write_16(0x0134, 0x8100);
        assert_eq!(io.intc.interrupt_flags.get().value() & irq_mask, 0);
        io.set_serial_gpio_inputs(0x0f);
        assert_eq!(io.intc.interrupt_flags.get().value() & irq_mask, 0);
        io.set_serial_gpio_inputs(0x0b);
        assert_ne!(io.intc.interrupt_flags.get().value() & irq_mask, 0);
    }


    #[test]
    fn gpio_pin_mux_matches_every_direction_latch_and_external_input_combination() {
        let mut io = test_io_devices();

        for directions in 0u16..16 {
            for outputs in 0u16..16 {
                for external_inputs in 0u16..16 {
                    let rcnt = 0x8000 | (directions << 4) | outputs;
                    io.write_16(0x0134, rcnt);
                    io.set_serial_gpio_inputs(external_inputs as u8);

                    let expected_outputs = (outputs & directions) as u8;
                    let expected_inputs = (external_inputs & !directions & 0x0f) as u8;
                    let expected_pins = expected_outputs | expected_inputs;

                    assert_eq!(
                        io.serial_gpio_output_state(),
                        Some((directions as u8, expected_outputs)),
                        "direction={directions:04b}, outputs={outputs:04b}, inputs={external_inputs:04b}"
                    );
                    assert_eq!(
                        io.read_16(0x0134) & 0x000f,
                        expected_pins as u16,
                        "direction={directions:04b}, outputs={outputs:04b}, inputs={external_inputs:04b}"
                    );
                }
            }
        }
    }

    #[test]
    fn gpio_pin_reads_mux_external_inputs_and_gba_outputs_by_direction() {
        let mut io = test_io_devices();

        // GPIO mode: SC (bit 0) and SI (bit 2) are outputs; SD and SO
        // remain externally-driven inputs. The direction mask is RCNT[7:4].
        io.write_16(0x0134, 0x8055);
        io.set_serial_gpio_inputs(0b1010);

        assert_eq!(io.serial_gpio_output_state(), Some((0b0101, 0b0101)));
        assert_eq!(
            io.read_16(0x0134) & 0x000f,
            0b1111,
            "output pins must read their driven levels while input pins read external levels"
        );

        // Change only the output latch. External input levels must remain
        // visible on the two pins configured as inputs.
        io.write_16(0x0134, 0x8010);
        assert_eq!(io.serial_gpio_output_state(), Some((0b0001, 0)));
        assert_eq!(io.read_16(0x0134) & 0x000f, 0b1010);

        // A disconnected input uses the pull-up default on input pins;
        // SC remains actively driven low because its direction is unchanged.
        io.set_serial_gpio_inputs(0x0f);
        assert_eq!(io.read_16(0x0134) & 0x000f, 0b1110);
    }

}


#[cfg(test)]
mod uart_frame_clock_tests {
    use super::{SerialController, UartBitClock, GBA_CPU_CLOCK_HZ};

    #[test]
    fn scheduled_uart_frame_cycles_preserve_fractional_phase_across_frames() {
        for baud_code in 0..4u16 {
            let baud = [9_600, 38_400, 57_600, 115_200][baud_code as usize];
            let mut serial = SerialController::default();
            serial.control = 0x3000 | baud_code;
            let mut reference = UartBitClock::new(GBA_CPU_CLOCK_HZ, baud).unwrap();

            for frame_index in 0..10_000 {
                let bit_count = if frame_index % 3 == 0 { 10 } else { 11 };
                let expected = reference.next_frame_cycles(bit_count);
                assert_eq!(
                    serial.uart_next_frame_cycles(bit_count),
                    Some(expected),
                    "baud={baud}, frame={frame_index}, bits={bit_count}"
                );
            }
        }
    }

    #[test]
    fn scheduled_uart_frame_clock_resets_fraction_when_baud_changes() {
        let mut serial = SerialController::default();
        serial.control = 0x3000;
        let first = serial.uart_next_frame_cycles(10).unwrap();
        let mut reference = UartBitClock::new(GBA_CPU_CLOCK_HZ, 9_600).unwrap();
        assert_eq!(first, reference.next_frame_cycles(10));

        serial.control = 0x3001;
        let changed = serial.uart_next_frame_cycles(10).unwrap();
        let fresh = UartBitClock::new(GBA_CPU_CLOCK_HZ, 38_400)
            .unwrap()
            .next_frame_cycles(10);
        assert_eq!(changed, fresh);
    }
    #[test]
    fn uart_cts_input_is_external_and_resets_after_save_state_migration() {
        let mut serial = SerialController::default();
        serial.control = 0x3000 | 0x0004 | 0x0400;
        serial.set_uart_cts_ready(true);
        assert_eq!(serial.uart_take_transmit_byte(), None);

        // CTS is a host-driven electrical input, not persistent emulated
        // hardware state. Older save-state wire layouts intentionally omit it.
        let restored = SerialController::from_v11_state(serial.to_v11_state());
        assert!(!restored.uart_cts_ready);
        assert_eq!(restored.uart_tx_len, 0);
        assert_eq!(restored.uart_baud_rate(), Some(9_600));
    }

    #[test]
    fn uart_frame_deadlines_equal_the_sum_of_fractional_bit_deadlines() {
        // The host adapter may schedule either one whole frame or each
        // electrical bit edge. Both paths must consume exactly the same
        // rational-clock phase, including when frame lengths vary.
        for baud in [9_600, 38_400, 57_600, 115_200] {
            let mut frame_clock = UartBitClock::new(GBA_CPU_CLOCK_HZ, baud).unwrap();
            let mut bit_clock = UartBitClock::new(GBA_CPU_CLOCK_HZ, baud).unwrap();

            for frame_index in 0..10_000 {
                let bit_count = if frame_index % 5 == 0 { 10 } else { 11 };
                let frame_cycles = frame_clock.next_frame_cycles(bit_count);
                let bit_cycles: u64 = (0..bit_count)
                    .map(|_| bit_clock.next_bit_cycles() as u64)
                    .sum();

                assert_eq!(
                    frame_cycles,
                    bit_cycles,
                    "baud={baud}, frame={frame_index}, bits={bit_count}"
                );
                assert_eq!(
                    frame_clock.remainder(),
                    bit_clock.remainder(),
                    "fractional phase diverged at baud={baud}, frame={frame_index}"
                );
            }
        }
    }




}


#[cfg(test)]
mod uart_callback_generation_tests {
    use super::*;

    #[test]
    fn uart_callback_generation_remains_unique_across_save_state_restore() {
        let mut controller = SerialController::default();
        controller.control = 0x3400; // UART mode with TX enabled.
        controller.uart_tx_full = true;

        assert_eq!(controller.uart_take_transmit_byte(), Some(0));
        let stale_generation = controller.uart_transmit_generation().unwrap();

        let encoded = bincode::serde::encode_to_vec(&controller, bincode::config::legacy())
            .expect("serialize active UART frame");
        let (mut restored, _): (SerialController, usize) =
            bincode::serde::decode_from_slice(&encoded, bincode::config::legacy())
                .expect("restore active UART frame");

        assert_eq!(restored.uart_tx_generation, 0, "runtime token is not serialized");
        assert!(!restored.uart_transmit_completed());
        restored.uart_tx_full = true;

        assert_eq!(restored.uart_take_transmit_byte(), Some(0));
        let new_generation = restored.uart_transmit_generation().unwrap();
        assert_ne!(
            stale_generation, new_generation,
            "a pre-restore host callback must not complete a post-restore frame"
        );
    }
}
