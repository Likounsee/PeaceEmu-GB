use bit::BitIndex;
use bit_reverse::LookupReverse;
use chrono::prelude::*;
use chrono::LocalResult;
use num_derive::{FromPrimitive, ToPrimitive};
use serde::{Deserialize, Serialize};

use num::FromPrimitive;

use std::cmp;

use super::gpio::{GpioDevice, GpioDirection, GpioState};

fn encode_hour(local: &DateTime<Local>, mode_24h: bool) -> u8 {
    let (is_pm, hour12) = local.hour12();
    let hour = if mode_24h {
        local.hour()
    } else {
        hour12 % 12
    };
    num2bcd(hour as u8) | if !mode_24h && is_pm { 1 << 7 } else { 0 }
}

fn encode_weekday(weekday: Weekday) -> u8 {
    (weekday.number_from_monday() - 1) as u8
}

fn decode_bcd(value: u8, min: u8, max: u8, fallback: u8) -> u8 {
    let tens = (value >> 4) & 0x0f;
    let ones = value & 0x0f;
    if tens > 9 || ones > 9 {
        return fallback;
    }
    let decoded = tens * 10 + ones;
    if (min..=max).contains(&decoded) { decoded } else { fallback }
}

fn resolve_local_datetime(
    date: NaiveDate,
    hour: u8,
    minute: u8,
    second: u8,
) -> Option<DateTime<Local>> {
    let naive = date.and_hms_opt(hour as u32, minute as u32, second as u32)?;
    match Local.from_local_datetime(&naive) {
        LocalResult::Single(value) => Some(value),
        LocalResult::Ambiguous(earliest, _) => Some(earliest),
        LocalResult::None => {
            // A clock write can land in the spring DST gap. Move to the first
            // representable local time rather than rejecting the whole command.
            for minutes in 1..=180 {
                let adjusted = naive + chrono::Duration::minutes(minutes);
                match Local.from_local_datetime(&adjusted) {
                    LocalResult::Single(value) => return Some(value),
                    LocalResult::Ambiguous(earliest, _) => return Some(earliest),
                    LocalResult::None => {}
                }
            }
            None
        }
    }
}

fn num2bcd(mut num: u8) -> u8 {
    num = cmp::min(num, 99);

    let mut bcd = 0;
    let mut digit = 1;

    while num > 0 {
        let x = num % 10;
        bcd += x * digit;
        digit <<= 4;
        num /= 10;
    }
    bcd
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
enum Port {
    /// Serial Clock
    Sck = 0,
    /// Serial IO
    Sio = 1,
    /// Chip Select
    Cs = 2,
}

impl Port {
    #[inline]
    pub fn index(self) -> usize {
        self as usize
    }
}

/// Struct holding the logical state of a serial port
#[repr(transparent)]
#[derive(Serialize, Deserialize, Copy, Clone, Debug)]
struct PortValue(u16);

#[allow(dead_code)]
impl PortValue {
    fn get(&self) -> u16 {
        self.0
    }

    fn set(&mut self, value: u16) {
        self.0 = value & 1;
    }

    fn high(&self) -> bool {
        self.0 != 0
    }

    fn low(&self) -> bool {
        self.0 == 0
    }
}

/// RTC Registers codes in the GBA
#[derive(FromPrimitive, ToPrimitive, Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
enum RegisterKind {
    ForceReset = 0,
    DateTime = 2,
    ForceIrq = 3,
    Status = 4,
    Time = 6,
    Free = 7,
}

impl RegisterKind {
    fn param_count(&self) -> u8 {
        use RegisterKind::*;
        match self {
            ForceReset => 0,
            DateTime => 7,
            ForceIrq => 0,
            Status => 1,
            Time => 3,
            Free => 0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
enum RtcState {
    Idle,
    WaitForChipSelectHigh,
    GetCommandByte,
    RxFromMaster {
        reg: RegisterKind,
        byte_count: u8,
        byte_index: u8,
    },
    TxToMaster {
        byte_count: u8,
        byte_index: u8,
    },
}

/// A Simple LSB-first 8-bit queue
#[derive(Serialize, Deserialize, Clone, DebugStub)]
struct SerialBuffer {
    byte: u8,
    counter: usize,
}

impl SerialBuffer {
    fn new() -> Self {
        SerialBuffer {
            byte: 0,
            counter: 0,
        }
    }

    #[inline]
    fn push_bit(&mut self, bit: bool) {
        if self.counter == 8 {
            return;
        }
        self.byte.set_bit(self.counter, bit);
        self.counter += 1;
    }

    #[inline]
    fn pop_bit(&mut self) -> Option<bool> {
        if self.counter > 0 {
            let result = self.byte.bit(0);
            self.byte = self.byte.wrapping_shr(1);
            self.counter -= 1;
            Some(result)
        } else {
            None
        }
    }

    fn reset(&mut self) {
        self.byte = 0;
        self.counter = 0;
    }

    fn count(&self) -> usize {
        self.counter
    }

    fn is_empty(&self) -> bool {
        self.count() == 0
    }

    fn is_full(&self) -> bool {
        self.count() == 8
    }

    fn value(&self) -> Option<u8> {
        if self.is_empty() {
            None
        } else {
            let mask = if self.is_full() {
                0b11111111
            } else {
                (1 << self.counter) - 1
            };
            Some(self.byte & mask)
        }
    }

    fn load_byte(&mut self, value: u8) {
        self.byte = value;
        self.counter = 8;
    }

    fn take_byte(&mut self) -> Option<u8> {
        let result = self.value();
        self.reset();
        result
    }
}

/// Model of the S3511 8pin RTC
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Rtc {
    state: RtcState,
    sck: PortValue,
    sio: PortValue,
    cs: PortValue,
    status: registers::StatusRegister,
    serial_buffer: SerialBuffer,
    internal_buffer: [u8; 8],
    #[serde(default)]
    time_offset_seconds: i64,
    #[serde(default)]
    weekday_offset: i8,
}

impl Rtc {
    pub fn new() -> Self {
        Rtc {
            state: RtcState::Idle,
            sck: PortValue(0),
            sio: PortValue(0),
            cs: PortValue(0),
            status: registers::StatusRegister(0x82),
            serial_buffer: SerialBuffer::new(),
            internal_buffer: [0; 8],
            time_offset_seconds: 0,
            weekday_offset: 0,
        }
    }

    fn current_time(&self) -> DateTime<Local> {
        Local::now() + chrono::Duration::seconds(self.time_offset_seconds)
    }

    fn set_current_time(&mut self, value: DateTime<Local>) {
        self.time_offset_seconds = value.timestamp() - Local::now().timestamp();
    }

    fn decode_hour(&self, value: u8) -> u8 {
        if self.status.mode_24h() {
            decode_bcd(value & 0x3f, 0, 23, 0)
        } else {
            decode_bcd(value & 0x3f, 0, 11, 0) + if value & 0x80 != 0 { 12 } else { 0 }
        }
    }

    fn write_datetime_register(&mut self) {
        let year = 2000 + decode_bcd(self.internal_buffer[0], 0, 99, 0) as i32;
        let month = decode_bcd(self.internal_buffer[1], 1, 12, 1) as u32;
        let day = decode_bcd(self.internal_buffer[2], 1, 31, 1) as u32;
        let first_of_month = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
        let next_month = if month == 12 {
            NaiveDate::from_ymd_opt(year + 1, 1, 1).unwrap()
        } else {
            NaiveDate::from_ymd_opt(year, month + 1, 1).unwrap()
        };
        let days_in_month = (next_month - first_of_month).num_days() as u32;
        let date = if day > days_in_month {
            next_month
        } else {
            first_of_month + chrono::Duration::days((day - 1) as i64)
        };

        let hour = self.decode_hour(self.internal_buffer[4]);
        let minute = decode_bcd(self.internal_buffer[5], 0, 59, 0);
        let second = decode_bcd(self.internal_buffer[6] & 0x7f, 0, 59, 0);
        if let Some(value) = resolve_local_datetime(date, hour, minute, second) {
            self.set_current_time(value);
            let requested_weekday = decode_bcd(self.internal_buffer[3], 0, 6, 0) as i8;
            self.weekday_offset = requested_weekday - encode_weekday(value.weekday()) as i8;
        }
    }

    fn write_time_register(&mut self) {
        let current = self.current_time();
        let hour = self.decode_hour(self.internal_buffer[0]);
        let minute = decode_bcd(self.internal_buffer[1], 0, 59, 0);
        let second = decode_bcd(self.internal_buffer[2] & 0x7f, 0, 59, 0);
        if let Some(value) = resolve_local_datetime(current.date_naive(), hour, minute, second) {
            self.set_current_time(value);
        }
    }

    fn serial_read(&mut self) {
        self.serial_buffer.push_bit(self.sio.high());
    }

    fn force_reset(&mut self) {
        self.serial_buffer.reset();
        self.state = RtcState::Idle;
        self.status.write(0);
        self.internal_buffer = [0; 8];
        self.internal_buffer[1] = 1;
        self.internal_buffer[2] = 1;

        if let Some(reset_time) = resolve_local_datetime(
            NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
            0,
            0,
            0,
        ) {
            self.set_current_time(reset_time);
            self.weekday_offset = -(encode_weekday(reset_time.weekday()) as i8);
        }
    }

    fn serial_transfer_in_progress(&self) -> bool {
        use RtcState::*;
        !matches!(self.state, Idle | WaitForChipSelectHigh)
    }

    /// Loads a register contents into an internal buffer
    fn load_register(&mut self, r: RegisterKind) {
        match r {
            RegisterKind::Status => self.internal_buffer[0] = self.status.read(),
            RegisterKind::DateTime => {
                let local = self.current_time();
                self.internal_buffer[0] = num2bcd((local.year() % 100) as u8);
                self.internal_buffer[1] = num2bcd(local.month() as u8);
                self.internal_buffer[2] = num2bcd(local.day() as u8);
                self.internal_buffer[3] =
                    (encode_weekday(local.weekday()) as i8 + self.weekday_offset)
                        .rem_euclid(7) as u8;
                self.internal_buffer[4] = encode_hour(&local, self.status.mode_24h());
                self.internal_buffer[5] = num2bcd(local.minute() as u8);
                self.internal_buffer[6] = num2bcd(local.second() as u8);
            }
            RegisterKind::Time => {
                let local = self.current_time();
                self.internal_buffer[0] = encode_hour(&local, self.status.mode_24h());
                self.internal_buffer[1] = num2bcd(local.minute() as u8);
                self.internal_buffer[2] = num2bcd(local.second() as u8);
            }
            _ => warn!("RTC: read {:?} not implemented", r),
        }
    }

    fn store_register(&mut self, r: RegisterKind) {
        use RegisterKind::*;
        match r {
            Status => self.status.write(self.internal_buffer[0]),
            DateTime => self.write_datetime_register(),
            Time => self.write_time_register(),
            ForceReset => self.force_reset(),
            _ => warn!("RTC: write {:?} not implemented", r),
        }
    }
}

impl GpioDevice for Rtc {
    fn write(&mut self, gpio_state: &GpioState, data: u16) {
        // RTC protocol state is serialized. Clamp the bit counter and reject
        // impossible byte cursors before they can index the fixed 8-byte buffer.
        self.serial_buffer.counter = self.serial_buffer.counter.min(8);
        let invalid_state = match self.state {
            RtcState::RxFromMaster { byte_count, byte_index, .. } => {
                byte_count == 0
                    || byte_count as usize > self.internal_buffer.len()
                    || byte_index >= byte_count
            }
            RtcState::TxToMaster { byte_count, byte_index } => {
                byte_count == 0
                    || byte_count as usize > self.internal_buffer.len()
                    || byte_index > byte_count
            }
            _ => false,
        };
        if invalid_state {
            self.serial_buffer.reset();
            self.state = RtcState::Idle;
            return;
        }

        if gpio_state[Port::Sck.index()] != GpioDirection::Out
            || gpio_state[Port::Cs.index()] != GpioDirection::Out
        {
            warn!("RTC ignored GPIO write while SCK or CS is not configured as output");
            self.serial_buffer.reset();
            self.state = RtcState::Idle;
            return;
        }

        let old_sck = self.sck;
        let old_cs = self.cs;

        self.sck.set(data.bit(Port::Sck.index()) as u16);
        self.cs.set(data.bit(Port::Cs.index()) as u16);

        let sck_falling_edge = old_sck.high() && self.sck.low();

        if sck_falling_edge && gpio_state[Port::Sio.index()] == GpioDirection::Out {
            self.sio.set(data.bit(Port::Sio.index()) as u16);
        }

        if self.cs.high() && old_cs.low() {
            trace!("RTC: CS went from low to high!");
        }

        use RtcState::*;

        if self.cs.low() && self.serial_transfer_in_progress() {
            debug!(
                "RTC: CS set low from state {:?}, resetting state",
                self.state
            );
            self.serial_buffer.reset();
            self.state = Idle;
            return;
        }

        match self.state {
            Idle => {
                if self.sck.high() && self.cs.low() {
                    if self.cs.low() {
                        self.state = WaitForChipSelectHigh;
                    } else {
                        self.state = GetCommandByte;
                    }
                }
            }
            WaitForChipSelectHigh => {
                if self.sck.high() && self.cs.high() {
                    self.state = GetCommandByte;
                    self.serial_buffer.reset();
                }
            }
            GetCommandByte => {
                if !sck_falling_edge {
                    return;
                }

                // receive bit
                self.serial_read();
                if !self.serial_buffer.is_full() {
                    return;
                }

                // finished collecting all the bits
                let mut command = self.serial_buffer.value().unwrap();
                self.serial_buffer.reset();

                let lsb_first = command.bit_range(0..4) == 0b0110;
                if !lsb_first && command.bit_range(4..8) != 0b0110 {
                    warn!("RTC ignored command with an invalid header: {command:#04x}");
                    self.state = Idle;
                    return;
                }

                if !lsb_first {
                    command = command.swap_bits();
                }

                let Some(reg) = RegisterKind::from_u8(command.bit_range(4..7)) else {
                    warn!("RTC ignored command with an invalid register: {command:#04x}");
                    self.state = Idle;
                    return;
                };
                let byte_count = reg.param_count();

                let is_read_operation = command.bit(7);

                debug!(
                    "RTC: got command: {} {:?} args len: {}",
                    if is_read_operation { "READ" } else { "WRITE" },
                    reg,
                    byte_count
                );

                if byte_count != 0 {
                    if is_read_operation {
                        self.load_register(reg);
                        self.state = TxToMaster {
                            byte_count,
                            byte_index: 0,
                        };
                        self.serial_buffer.reset();
                    } else {
                        self.state = RxFromMaster {
                            reg,
                            byte_count,
                            byte_index: 0,
                        };
                        self.serial_buffer.reset();
                    }
                } else {
                    // The S-3511A reset command ignores its R/W bit.
                    if reg == RegisterKind::ForceReset || !is_read_operation {
                        self.store_register(reg);
                    } else {
                        warn!("RTC ignored read from command without a response payload: {reg:?}");
                    }
                    self.state = Idle;
                    self.serial_buffer.reset();
                }
            }
            TxToMaster {
                byte_count,
                byte_index,
            } => {
                if !sck_falling_edge {
                    return;
                }

                let mut new_byte_index = byte_index;
                let bit = if let Some(bit) = self.serial_buffer.pop_bit() {
                    bit
                } else if byte_index < byte_count {
                    self.serial_buffer
                        .load_byte(self.internal_buffer[byte_index as usize]);
                    new_byte_index += 1;
                    self.serial_buffer.pop_bit().unwrap()
                } else {
                    self.state = Idle;
                    self.serial_buffer.reset();
                    return;
                };

                trace!("RTC TX BIT {}", bit);
                if gpio_state[Port::Sio.index()] != GpioDirection::In {
                    warn!("RTC aborted serial read because SIO is not configured as input");
                    self.serial_buffer.reset();
                    self.state = Idle;
                    return;
                }
                self.sio.set(bit as u16);

                if self.serial_buffer.is_empty() && new_byte_index == byte_count {
                    self.state = Idle;
                    self.serial_buffer.reset();
                    return;
                }

                self.state = TxToMaster {
                    byte_count,
                    byte_index: new_byte_index,
                };
            }
            RxFromMaster {
                reg,
                byte_count,
                byte_index,
            } => {
                if !sck_falling_edge {
                    return;
                }

                if gpio_state[Port::Sio.index()] != GpioDirection::Out {
                    warn!("RTC aborted serial write because SIO is not configured as output");
                    self.serial_buffer.reset();
                    self.state = Idle;
                    return;
                }

                self.serial_read();
                if !self.serial_buffer.is_full() {
                    return;
                }

                self.internal_buffer[byte_index as usize] = self.serial_buffer.take_byte().unwrap();

                let byte_index = byte_index + 1;

                if byte_index == byte_count {
                    self.store_register(reg);
                    self.state = Idle;
                } else {
                    self.state = RxFromMaster {
                        reg,
                        byte_count,
                        byte_index,
                    }
                }
            }
        }
    }

    fn read(&self, _gpio_state: &GpioState) -> u16 {
        let mut result = 0;
        result.set_bit(Port::Sck.index(), self.sck.high());
        result.set_bit(Port::Sio.index(), self.sio.high());
        result.set_bit(Port::Cs.index(), self.cs.high());
        result
    }
}

mod registers {

    bitfield! {
        #[derive(Serialize, Deserialize, Clone)]
        pub struct StatusRegister(u8);
        impl Debug;
        u8;
        pub intfe, set_intfe : 1; // unimplemented
        pub intme, set_intme : 3; // unimplemented
        pub intae, set_intae : 5; // unimplemented
        pub mode_24h, set_mode_24h : 6;
        pub power_fail, set_power_fail : 7;
    }

    impl StatusRegister {
        const IGNORED_MASK: u8 = 0b1001_0101;
        pub(super) fn read(&self) -> u8 {
            self.0
        }

        pub(super) fn write(&mut self, value: u8) {
            self.0 = !Self::IGNORED_MASK & value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transmit(rtc: &mut Rtc, gpio_state: &GpioState, bit: u8) {
        rtc.write(gpio_state, 0b0100_u16 | (u16::from(bit) << 1));
        rtc.write(gpio_state, 0b0101_u16);
    }

    fn receive_bytes(rtc: &mut Rtc, gpio_state: &GpioState, bytes: &mut [u8]) {
        for byte in bytes.iter_mut() {
            for i in 0..8 {
                rtc.write(gpio_state, 0b0100_u16);
                let data = rtc.read(gpio_state);
                rtc.write(gpio_state, 0b0101_u16);
                byte.set_bit(i, data.bit(Port::Sio.index()));
            }
        }
    }

    fn transmit_bits(rtc: &mut Rtc, gpio_state: &GpioState, bits: &[u8]) {
        for bit in bits.iter() {
            transmit(rtc, gpio_state, *bit);
        }
    }

    fn start_serial_transfer(rtc: &mut Rtc, gpio_state: &GpioState) {
        assert_eq!(rtc.state, RtcState::Idle);

        // set CS low,
        rtc.write(gpio_state, 0b0001);
        assert_eq!(rtc.state, RtcState::WaitForChipSelectHigh);

        // set CS high, SCK rising edge
        rtc.write(gpio_state, 0b0101);
        assert_eq!(rtc.state, RtcState::GetCommandByte);
    }

    #[test]
    fn rtc_hour_register_encodes_twelve_and_twenty_four_hour_modes() {
        let midnight = Local.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).single().unwrap();
        let noon = Local.with_ymd_and_hms(2024, 1, 1, 12, 0, 0).single().unwrap();
        let afternoon = Local.with_ymd_and_hms(2024, 1, 1, 13, 0, 0).single().unwrap();

        assert_eq!(encode_hour(&midnight, false), 0x00);
        assert_eq!(encode_hour(&midnight, true), 0x00);
        assert_eq!(encode_hour(&noon, false), 0x80);
        assert_eq!(encode_hour(&noon, true), 0x12);
        assert_eq!(encode_hour(&afternoon, false), 0x81);
        assert_eq!(encode_hour(&afternoon, true), 0x13);
    }

    #[test]
    fn rtc_weekday_register_uses_zero_based_monday_to_sunday() {
        assert_eq!(encode_weekday(Weekday::Mon), 0);
        assert_eq!(encode_weekday(Weekday::Sun), 6);
    }

    #[test]
    fn rtc_datetime_write_updates_clock_and_weekday() {
        let mut rtc = Rtc::new();
        rtc.status.set_mode_24h(true);
        rtc.internal_buffer = [0x40, 0x07, 0x15, 0x03, 0x13, 0x45, 0x50, 0];
        rtc.store_register(RegisterKind::DateTime);

        rtc.load_register(RegisterKind::DateTime);
        assert_eq!(&rtc.internal_buffer[..6], &[0x40, 0x07, 0x15, 0x03, 0x13, 0x45]);
        assert!((0x50..=0x51).contains(&rtc.internal_buffer[6]));
    }

    #[test]
    fn rtc_datetime_write_applies_documented_end_of_month_correction() {
        let mut rtc = Rtc::new();
        rtc.status.set_mode_24h(true);
        rtc.internal_buffer = [0x24, 0x02, 0x30, 0x05, 0x00, 0x00, 0x00, 0];
        rtc.store_register(RegisterKind::DateTime);

        rtc.load_register(RegisterKind::DateTime);
        assert_eq!(&rtc.internal_buffer[..3], &[0x24, 0x03, 0x01]);
        assert_eq!(rtc.internal_buffer[3], 0x05);
    }

    #[test]
    fn rtc_datetime_write_normalizes_invalid_bcd_fields() {
        let mut rtc = Rtc::new();
        rtc.status.set_mode_24h(true);
        rtc.internal_buffer = [0xfa, 0x00, 0x32, 0x07, 0x00, 0x00, 0x00, 0];
        rtc.store_register(RegisterKind::DateTime);

        rtc.load_register(RegisterKind::DateTime);
        assert_eq!(&rtc.internal_buffer[..7], &[0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn rtc_invalid_bcd_time_components_fall_back_to_zero() {
        assert_eq!(decode_bcd(0x30, 0, 23, 0), 0);
        assert_eq!(decode_bcd(0x99, 0, 59, 0), 0);
        assert_eq!(decode_bcd(0x60, 0, 59, 0), 0);
    }

    #[test]
    fn rtc_time_write_preserves_date_and_honors_twelve_hour_pm() {
        let mut rtc = Rtc::new();
        rtc.status.set_mode_24h(false);
        rtc.internal_buffer[..3].copy_from_slice(&[0x91, 0x23, 0x45]);
        rtc.store_register(RegisterKind::Time);

        rtc.load_register(RegisterKind::Time);
        assert_eq!(rtc.internal_buffer[0], 0x91);
        assert_eq!(rtc.internal_buffer[1], 0x23);
        assert!((0x45..=0x46).contains(&rtc.internal_buffer[2]));
    }

    #[test]
    fn rtc_force_reset_restores_documented_calendar_defaults() {
        let mut rtc = Rtc::new();
        rtc.force_reset();
        rtc.load_register(RegisterKind::DateTime);

        assert_eq!(&rtc.internal_buffer[..6], &[0x00, 0x01, 0x01, 0x00, 0x00, 0x00]);
        assert!((0x00..=0x01).contains(&rtc.internal_buffer[6]));
        assert_eq!(rtc.status.read(), 0);
    }

    #[test]
    fn test_serial_buffer() {
        let mut serial_buffer = SerialBuffer::new();
        assert_eq!(serial_buffer.value(), None);
        serial_buffer.push_bit(true);
        assert_eq!(serial_buffer.value(), Some(1));
        let _ = serial_buffer.pop_bit();
        assert_eq!(serial_buffer.value(), None);

        serial_buffer.push_bit(false);
        serial_buffer.push_bit(true);
        serial_buffer.push_bit(true);
        serial_buffer.push_bit(false);
        assert_eq!(serial_buffer.count(), 4);

        assert_eq!(serial_buffer.value(), Some(6));
        let _ = serial_buffer.pop_bit();
        assert_eq!(serial_buffer.value(), Some(3)); // pops are LSB first
        let _ = serial_buffer.pop_bit();
        assert_eq!(serial_buffer.count(), 2);
        assert_eq!(serial_buffer.value(), Some(1));
    }

    macro_rules! setup_rtc {
        ($rtc:ident, $gpio_state:ident) => {
            let mut $rtc = Rtc::new();
            #[allow(unused_mut)]
            let mut $gpio_state = [
                GpioDirection::Out, /* SCK */
                GpioDirection::Out, /* SIO */
                GpioDirection::Out, /* CS */
                GpioDirection::In,  /* dont-care */
            ];
        };
    }

    #[test]
    fn corrupted_serialized_rtc_cursors_are_rejected_before_buffer_access() {
        setup_rtc!(rtc, gpio_state);

        rtc.serial_buffer.counter = usize::MAX;
        rtc.state = RtcState::GetCommandByte;
        rtc.write(&gpio_state, 0b0100);
        assert_eq!(rtc.serial_buffer.count(), 8);
        assert_eq!(rtc.state, RtcState::GetCommandByte);

        rtc.serial_buffer.counter = usize::MAX;
        rtc.state = RtcState::TxToMaster {
            byte_count: u8::MAX,
            byte_index: u8::MAX,
        };
        rtc.write(&gpio_state, 0b0100);
        assert_eq!(rtc.state, RtcState::Idle);
        assert!(rtc.serial_buffer.is_empty());

        rtc.state = RtcState::RxFromMaster {
            reg: RegisterKind::DateTime,
            byte_count: 7,
            byte_index: 7,
        };
        rtc.write(&gpio_state, 0b0100);
        assert_eq!(rtc.state, RtcState::Idle);
        assert!(rtc.serial_buffer.is_empty());

        rtc.state = RtcState::TxToMaster {
            byte_count: 7,
            byte_index: 8,
        };
        rtc.write(&gpio_state, 0b0100);
        assert_eq!(rtc.state, RtcState::Idle);
        assert!(rtc.serial_buffer.is_empty());
    }

    #[test]
    fn invalid_command_header_resets_rtc_protocol_without_panicking() {
        setup_rtc!(rtc, gpio_state);
        start_serial_transfer(&mut rtc, &gpio_state);
        transmit_bits(&mut rtc, &gpio_state, &[0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(rtc.state, RtcState::Idle);
        assert!(rtc.serial_buffer.is_empty());
    }

    #[test]
    fn invalid_register_command_resets_rtc_protocol_without_panicking() {
        setup_rtc!(rtc, gpio_state);
        start_serial_transfer(&mut rtc, &gpio_state);
        // Valid 0b0110 command header, followed by unsupported register 1.
        transmit_bits(&mut rtc, &gpio_state, &[0, 1, 1, 0, 1, 0, 0, 0]);
        assert_eq!(rtc.state, RtcState::Idle);
        assert!(rtc.serial_buffer.is_empty());
    }

    #[test]
    fn invalid_gpio_directions_abort_rtc_transaction_without_panicking() {
        setup_rtc!(rtc, gpio_state);
        gpio_state[Port::Sck.index()] = GpioDirection::In;
        rtc.write(&gpio_state, 0b0101);
        assert_eq!(rtc.state, RtcState::Idle);
        assert!(rtc.serial_buffer.is_empty());

        gpio_state[Port::Sck.index()] = GpioDirection::Out;
        start_serial_transfer(&mut rtc, &gpio_state);
        transmit_bits(&mut rtc, &gpio_state, &[0, 1, 1, 0, 0, 0, 1, 1]);
        assert!(matches!(rtc.state, RtcState::TxToMaster { .. }));

        // SIO is still configured as output, but the RTC must not panic.
        rtc.write(&gpio_state, 0b0100);
        rtc.write(&gpio_state, 0b0101);
        assert_eq!(rtc.state, RtcState::Idle);
        assert!(rtc.serial_buffer.is_empty());
    }

    #[test]
    fn force_reset_command_ignores_the_read_write_bit() {
        setup_rtc!(rtc, gpio_state);
        rtc.status.write(0x40);
        rtc.internal_buffer = [0x24, 0x12, 0x31, 0x06, 0x17, 0x59, 0x59, 0];

        start_serial_transfer(&mut rtc, &gpio_state);
        // The S-3511A reset command's R/W bit is explicitly don't-care.
        transmit_bits(&mut rtc, &gpio_state, &[0, 1, 1, 0, 0, 0, 0, 1]);

        assert_eq!(rtc.state, RtcState::Idle);
        assert!(rtc.serial_buffer.is_empty());
        assert_eq!(rtc.status.read(), 0);
        rtc.load_register(RegisterKind::DateTime);
        assert_eq!(&rtc.internal_buffer[..6], &[0x00, 0x01, 0x01, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn test_rtc_status() {
        setup_rtc!(rtc, gpio_state);

        rtc.status.set_mode_24h(false);
        start_serial_transfer(&mut rtc, &gpio_state);

        // write Status register command
        transmit_bits(&mut rtc, &gpio_state, &[0, 1, 1, 0, 0, 0, 1, 0]);
        assert_eq!(
            rtc.state,
            RtcState::RxFromMaster {
                reg: RegisterKind::Status,
                byte_count: 1,
                byte_index: 0,
            }
        );

        assert!(!rtc.status.mode_24h());

        let mut serial_buffer = SerialBuffer::new();
        serial_buffer.load_byte(1 << 6);

        while let Some(bit) = serial_buffer.pop_bit() {
            transmit(&mut rtc, &gpio_state, bit as u8);
        }

        assert!(rtc.serial_buffer.is_empty());
        assert!(rtc.status.mode_24h());

        start_serial_transfer(&mut rtc, &gpio_state);

        // read Status register command
        transmit_bits(&mut rtc, &gpio_state, &[0, 1, 1, 0, 0, 0, 1, 1]);
        assert_eq!(
            rtc.state,
            RtcState::TxToMaster {
                byte_count: 1,
                byte_index: 0,
            }
        );

        // adjust SIO pin
        gpio_state[Port::Sio.index()] = GpioDirection::In;

        let mut bytes = [0];
        receive_bytes(&mut rtc, &gpio_state, &mut bytes);

        let read_status = registers::StatusRegister(bytes[0]);
        assert!(read_status.mode_24h());
    }

    #[test]
    fn test_date_time() {
        setup_rtc!(rtc, gpio_state);

        start_serial_transfer(&mut rtc, &gpio_state);
        transmit_bits(&mut rtc, &gpio_state, &[0, 1, 1, 0, 0, 1, 0, 1]);
        assert_eq!(
            rtc.state,
            RtcState::TxToMaster {
                byte_count: 7,
                byte_index: 0
            }
        );

        gpio_state[Port::Sio.index()] = GpioDirection::In;
        let mut bytes = [0; 7];
        receive_bytes(&mut rtc, &gpio_state, &mut bytes);
        assert_eq!(rtc.state, RtcState::Idle);

        println!("{:x?}", bytes);
        let local: DateTime<Local> = Local::now();
        assert_eq!(bytes[0], num2bcd((local.year() % 100) as u8));
        assert_eq!(bytes[1], num2bcd(local.month() as u8));
        assert_eq!(bytes[2], num2bcd(local.day() as u8));
    }
}
