use core::fmt;
use serde::{Deserialize, Serialize};

/// Cartridge metadata and immutable ROM image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CartridgeHeader {
    pub title: String,
    pub cgb_flag: u8,
    pub cartridge_type: CartridgeType,
    pub rom_size: RomSize,
    pub ram_size: RamSize,
    pub header_checksum_valid: bool,
    pub global_checksum: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CartridgeType { RomOnly, Mbc1, Mbc2, Mbc3, Mbc5, Unsupported(u8) }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MapperKind { RomOnly, Mbc1, Mbc2, Mbc3, Mbc5 }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RomSize { Banks(u16), Bytes(usize) }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RamSize { None, Bytes(usize) }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CartridgeError {
    RomTooSmall { actual: usize, minimum: usize },
    InvalidRomSizeCode(u8),
    InvalidRamSizeCode(u8),
    UnsupportedCartridgeType(u8),
    RomSizeMismatch { declared: usize, actual: usize },
    RamSizeMismatch { expected: usize, actual: usize },
    InvalidPersistentData,
    CgbHardwareRequired,
    InvalidBootRomSize { expected: usize, actual: usize },
    CgbCompatibilityUnsupported,
    InvalidGbaLegacyRamSize { ewram_actual: usize, iwram_actual: usize },
    GbaLegacyRamRequiresCompatibilityMode,
    InvalidGbaLegacyHandoffMetadata,
}

impl fmt::Display for CartridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RomTooSmall { actual, minimum } => write!(f, "ROM is too small: {actual} bytes (minimum {minimum})"),
            Self::InvalidRomSizeCode(code) => write!(f, "invalid ROM size code 0x{code:02X}"),
            Self::InvalidRamSizeCode(code) => write!(f, "invalid RAM size code 0x{code:02X}"),
            Self::UnsupportedCartridgeType(code) => write!(f, "unsupported cartridge type 0x{code:02X}"),
            Self::RomSizeMismatch { declared, actual } => write!(f, "ROM size mismatch: header declares {declared} bytes, file contains {actual}"),
            Self::RamSizeMismatch { expected, actual } => write!(f, "RAM image size mismatch: expected {expected} bytes, got {actual}"),
            Self::InvalidPersistentData => write!(f, "invalid or incompatible cartridge save data"),
            Self::CgbHardwareRequired => write!(f, "this cartridge requires Game Boy Color hardware"),
            Self::InvalidBootRomSize { expected, actual } => write!(f, "invalid boot ROM size: expected {expected} bytes, got {actual}"),
            Self::CgbCompatibilityUnsupported => write!(f, "CGB monochrome compatibility cannot run a CGB-only cartridge"),
            Self::InvalidGbaLegacyRamSize { ewram_actual, iwram_actual } => write!(f, "invalid GBA legacy RAM sizes: EWRAM is {ewram_actual:#x} bytes (expected 0x40000), IWRAM is {iwram_actual:#x} bytes (expected 0x8000)"),
            Self::GbaLegacyRamRequiresCompatibilityMode => write!(f, "GBA legacy RAM can only be attached to GBA compatibility hardware mode"),
            Self::InvalidGbaLegacyHandoffMetadata => write!(f, "invalid GBA legacy handoff request metadata"),
        }
    }
}
impl std::error::Error for CartridgeError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Mapper {
    RomOnly,
    Mbc1 { ram_enabled: bool, rom_low: u8, bank_high: u8, banking_mode: bool },
    Mbc2 { ram_enabled: bool, rom_bank: u8, ram: Box<[u8]> },
    Mbc3 { ram_enabled: bool, rom_bank: u8, selector: u8, rtc: [u8; 5], latched_rtc: [u8; 5], latch_state: u8, rtc_subsecond_cycles: u32, has_rtc: bool },
    Mbc5 { ram_enabled: bool, rom_bank: u16, ram_bank: u8, has_rumble: bool, rumble_on: bool },
}

/// Parsed cartridge with mapper state and cartridge RAM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cartridge {
    pub header: CartridgeHeader,
    rom: Box<[u8]>,
    ram: Vec<u8>,
    mapper: Mapper,
}

impl Cartridge {
    pub fn from_bytes(rom: Vec<u8>) -> Result<Self, CartridgeError> {
        const HEADER_END: usize = 0x150;
        if rom.len() < HEADER_END {
            return Err(CartridgeError::RomTooSmall { actual: rom.len(), minimum: HEADER_END });
        }

        let cgb_flag = rom[0x143];
        let title_end = if cgb_flag & 0x80 != 0 { 0x143 } else { 0x144 };
        let title = rom[0x134..title_end].iter().copied().take_while(|b| *b != 0)
            .map(|b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' })
            .collect::<String>().trim().to_owned();

        let cartridge_type_code = rom[0x147];
        let cartridge_type = parse_cartridge_type(cartridge_type_code)?;
        let rom_size = parse_rom_size(rom[0x148])?;
        let ram_size = parse_ram_size(rom[0x149])?;
        let declared_rom_bytes = match rom_size { RomSize::Banks(n) => usize::from(n) * 0x4000, RomSize::Bytes(n) => n };
        if rom.len() < declared_rom_bytes {
            return Err(CartridgeError::RomSizeMismatch { declared: declared_rom_bytes, actual: rom.len() });
        }

        let expected = rom[0x14d];
        let calculated = rom[0x134..=0x14c].iter().fold(0u8, |sum, byte| sum.wrapping_sub(*byte).wrapping_sub(1));
        let global_checksum = u16::from_be_bytes([rom[0x14e], rom[0x14f]]);
        let ram_bytes = match ram_size { RamSize::None => 0, RamSize::Bytes(size) => size };
        let ram = vec![0xFF; ram_bytes];
        let mapper = match cartridge_type {
            CartridgeType::RomOnly => Mapper::RomOnly,
            CartridgeType::Mbc1 => Mapper::Mbc1 { ram_enabled: false, rom_low: 1, bank_high: 0, banking_mode: false },
            CartridgeType::Mbc2 => Mapper::Mbc2 { ram_enabled: false, rom_bank: 1, ram: Box::new([0x0F; 512]) },
            CartridgeType::Mbc3 => Mapper::Mbc3 { ram_enabled: false, rom_bank: 1, selector: 0, rtc: [0; 5], latched_rtc: [0; 5], latch_state: 0xFF, rtc_subsecond_cycles: 0, has_rtc: matches!(cartridge_type_code, 0x0F | 0x10) },
            CartridgeType::Mbc5 => Mapper::Mbc5 { ram_enabled: false, rom_bank: 1, ram_bank: 0, has_rumble: matches!(cartridge_type_code, 0x1C..=0x1E), rumble_on: false },
            CartridgeType::Unsupported(code) => return Err(CartridgeError::UnsupportedCartridgeType(code)),
        };

        Ok(Self {
            header: CartridgeHeader { title, cgb_flag, cartridge_type, rom_size, ram_size, header_checksum_valid: expected == calculated, global_checksum },
            rom: rom.into_boxed_slice(), ram, mapper,
        })
    }

    /// Whether this cartridge has a battery-backed RAM/RTC variant.
    pub fn has_battery(&self) -> bool { self.rom.get(0x147).is_some_and(|code| matches!(*code, 0x03 | 0x06 | 0x09 | 0x0F | 0x10 | 0x13 | 0x1B | 0x1E)) }

    /// Current MBC5 rumble motor state; false for cartridges without rumble.
    pub fn rumble_enabled(&self) -> bool { matches!(&self.mapper, Mapper::Mbc5 { has_rumble: true, rumble_on: true, .. }) }

    pub fn mapper_kind(&self) -> MapperKind {
        match &self.mapper {
            Mapper::RomOnly => MapperKind::RomOnly,
            Mapper::Mbc1 { .. } => MapperKind::Mbc1,
            Mapper::Mbc2 { .. } => MapperKind::Mbc2,
            Mapper::Mbc3 { .. } => MapperKind::Mbc3,
            Mapper::Mbc5 { .. } => MapperKind::Mbc5,
        }
    }

    #[inline]
    pub fn read(&self, address: u16) -> u8 {
        match address {
            0x0000..=0x3FFF => self.rom_byte(self.fixed_rom_bank() * 0x4000 + usize::from(address)),
            0x4000..=0x7FFF => self.rom_byte(self.switchable_rom_bank() * 0x4000 + usize::from(address - 0x4000)),
            0xA000..=0xBFFF => self.read_external(address - 0xA000),
            _ => 0xFF,
        }
    }

    #[inline]
    pub fn write(&mut self, address: u16, value: u8) {
        let ram_len = self.ram.len();
        match &mut self.mapper {
            Mapper::RomOnly => {
                if (0xA000..=0xBFFF).contains(&address) && !self.ram.is_empty() {
                    let index = usize::from(address - 0xA000) % self.ram.len();
                    self.ram[index] = value;
                }
            }
            Mapper::Mbc1 { ram_enabled, rom_low, bank_high, banking_mode } => match address {
                0x0000..=0x1FFF => *ram_enabled = value & 0x0F == 0x0A,
                0x2000..=0x3FFF => *rom_low = (value & 0x1F).max(1),
                0x4000..=0x5FFF => *bank_high = value & 0x03,
                0x6000..=0x7FFF => *banking_mode = value & 1 != 0,
                0xA000..=0xBFFF if *ram_enabled => {
                    let bank = if *banking_mode { usize::from(*bank_high) } else { 0 };
                    let index = bank * 0x2000 + usize::from(address - 0xA000);
                    if ram_len != 0 { self.ram[index % ram_len] = value; }
                }
                _ => {}
            },
            Mapper::Mbc2 { ram_enabled, rom_bank, ram } => match address {
                0x0000..=0x3FFF if address & 0x0100 == 0 => *ram_enabled = value & 0x0F == 0x0A,
                0x0000..=0x3FFF => *rom_bank = (value & 0x0F).max(1),
                0xA000..=0xBFFF if *ram_enabled => ram[usize::from(address - 0xA000) & 0x01FF] = value & 0x0F,
                _ => {}
            },
            Mapper::Mbc3 { ram_enabled, rom_bank, selector, rtc, latched_rtc, latch_state, has_rtc, .. } => match address {
                0x0000..=0x1FFF => *ram_enabled = value & 0x0F == 0x0A,
                0x2000..=0x3FFF => *rom_bank = (value & 0x7F).max(1),
                0x4000..=0x5FFF => *selector = value,
                0x6000..=0x7FFF => {
                    if *latch_state == 0 && value == 1 { *latched_rtc = *rtc; }
                    *latch_state = value;
                }
                0xA000..=0xBFFF if *ram_enabled => {
                    if *has_rtc && (0x08..=0x0C).contains(selector) { rtc[usize::from(*selector - 0x08)] = match *selector { 0x08 => value % 60, 0x09 => value % 60, 0x0A => value % 24, 0x0B => value, 0x0C => value & 0xC1, _ => value }; }
                    else if *selector <= 0x03 {
                        let index = usize::from(*selector) * 0x2000 + usize::from(address - 0xA000);
                        if ram_len != 0 { self.ram[index % ram_len] = value; }
                    }
                }
                _ => {}
            },
            Mapper::Mbc5 { ram_enabled, rom_bank, ram_bank, has_rumble, rumble_on } => match address {
                0x0000..=0x1FFF => *ram_enabled = value & 0x0F == 0x0A,
                0x2000..=0x2FFF => *rom_bank = (*rom_bank & 0x100) | u16::from(value),
                0x3000..=0x3FFF => *rom_bank = (*rom_bank & 0x0FF) | (u16::from(value & 1) << 8),
                0x4000..=0x5FFF => { if *has_rumble { *ram_bank = value & 0x07; *rumble_on = value & 0x08 != 0; } else { *ram_bank = value & 0x0F; } },
                0xA000..=0xBFFF if *ram_enabled => {
                    let index = usize::from(*ram_bank) * 0x2000 + usize::from(address - 0xA000);
                    if ram_len != 0 { self.ram[index % ram_len] = value; }
                }
                _ => {}
            },
        }
    }

    fn fixed_rom_bank(&self) -> usize {
        match &self.mapper {
            Mapper::Mbc1 { bank_high, banking_mode: true, .. } => (usize::from(*bank_high) << 5) % self.rom_bank_count(),
            _ => 0,
        }
    }

    fn switchable_rom_bank(&self) -> usize {
        let bank = match &self.mapper {
            Mapper::RomOnly => 1,
            Mapper::Mbc1 { rom_low, bank_high, .. } => (usize::from(*bank_high) << 5) | usize::from(*rom_low),
            Mapper::Mbc2 { rom_bank, .. } => usize::from(*rom_bank),
            Mapper::Mbc3 { rom_bank, .. } => usize::from(*rom_bank),
            Mapper::Mbc5 { rom_bank, .. } => usize::from(*rom_bank),
        };
        bank % self.rom_bank_count()
    }

    #[inline] fn rom_bank_count(&self)->usize { match self.header.rom_size { RomSize::Banks(count)=>usize::from(count),RomSize::Bytes(bytes)=>bytes.div_ceil(0x4000) } }

    fn rom_byte(&self, index: usize) -> u8 { self.rom.get(index).copied().unwrap_or(0xFF) }
    #[inline]
    fn read_ram(&self, index: usize) -> u8 {
        if self.ram.is_empty() { 0xFF } else { self.ram[index % self.ram.len()] }
    }

    fn read_external(&self, offset: u16) -> u8 {
        match &self.mapper {
            Mapper::RomOnly => self.read_ram(usize::from(offset)),
            Mapper::Mbc2 { ram_enabled, ram, .. } => if *ram_enabled { 0xF0 | ram[usize::from(offset) & 0x01FF] } else { 0xFF },
            Mapper::Mbc3 { ram_enabled, selector, latched_rtc, has_rtc, .. } if *ram_enabled => {
                if *has_rtc && (0x08..=0x0C).contains(selector) { latched_rtc[usize::from(*selector - 0x08)] }
                else if *selector <= 0x03 { self.read_ram(usize::from(*selector) * 0x2000 + usize::from(offset)) }
                else { 0xFF }
            }
            Mapper::Mbc1 { ram_enabled: true, bank_high, banking_mode: true, .. } =>
                self.read_ram(usize::from(*bank_high) * 0x2000 + usize::from(offset)),
            Mapper::Mbc1 { ram_enabled: true, .. } => self.read_ram(usize::from(offset)),
            Mapper::Mbc5 { ram_enabled: true, ram_bank, .. } =>
                self.read_ram(usize::from(*ram_bank) * 0x2000 + usize::from(offset)),
            _ => 0xFF,
        }
    }

    /// Advance the cartridge RTC by emulated master-clock cycles.
    pub fn advance_cycles(&mut self, cycles: u64) {
        let Mapper::Mbc3 { rtc, rtc_subsecond_cycles, has_rtc: true, .. } = &mut self.mapper else { return; };
        const CYCLES_PER_SECOND:u64=4_194_304;
        const SECONDS_PER_DAY:u64=86_400;
        if rtc[4]&0x40!=0{return;}
        let total_cycles=u128::from(*rtc_subsecond_cycles)+u128::from(cycles);
        let elapsed_seconds=(total_cycles/u128::from(CYCLES_PER_SECOND)) as u64;
        *rtc_subsecond_cycles=(total_cycles%u128::from(CYCLES_PER_SECOND)) as u32;

        let current_day=u64::from(rtc[3])|(u64::from(rtc[4]&1)<<8);
        let seconds_today=u64::from(rtc[0])+u64::from(rtc[1])*60+u64::from(rtc[2])*3_600;
        let total_seconds=seconds_today+elapsed_seconds;
        let elapsed_days=total_seconds/SECONDS_PER_DAY;
        let time_of_day=total_seconds%SECONDS_PER_DAY;
        let next_day=current_day+elapsed_days;

        rtc[0]=(time_of_day%60) as u8;
        rtc[1]=((time_of_day/60)%60) as u8;
        rtc[2]=(time_of_day/3_600) as u8;
        rtc[3]=next_day as u8;
        rtc[4]=(rtc[4]&0xC0)|(((next_day>>8) as u8)&1);
        if next_day>511{rtc[4]|=0x80;}
    }

    /// Copy cartridge RAM for host-side battery persistence.
    pub fn save_ram(&self) -> Vec<u8> {
        match &self.mapper { Mapper::Mbc2 { ram, .. } => ram.iter().map(|v| v & 0x0F).collect(), _ => self.ram.clone() }
    }

    /// Serialize battery-backed RAM and, where present, the live MBC3 RTC.
    /// Format: magic, version, RTC flag, RAM length (LE u32), RAM bytes, optional RTC state.
    pub fn save_persistent_data(&self) -> Vec<u8> {
        let ram = self.save_ram();
        let rtc = match &self.mapper {
            Mapper::Mbc3 { rtc, rtc_subsecond_cycles, has_rtc: true, .. } => Some((*rtc, *rtc_subsecond_cycles)),
            _ => None,
        };
        let mut out = Vec::with_capacity(18 + ram.len() + if rtc.is_some() { 9 } else { 0 });
        out.extend_from_slice(b"PGBS");
        out.push(2);
        out.push(u8::from(rtc.is_some()));
        out.extend_from_slice(&(ram.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.rom_fingerprint().to_le_bytes());
        out.extend_from_slice(&ram);
        if let Some((clock, subcycles)) = rtc {
            out.extend_from_slice(&clock);
            out.extend_from_slice(&subcycles.to_le_bytes());
        }
        out
    }

    /// Restore a save image produced by save_persistent_data.
    pub fn load_persistent_data(&mut self, data: &[u8]) -> Result<(), CartridgeError> {
        if data.len() < 10 || &data[..4] != b"PGBS" || !matches!(data[4],1|2) {
            return Err(CartridgeError::InvalidPersistentData);
        }
        let version=data[4];
        let has_rtc = data[5] == 1;
        if data[5] > 1 { return Err(CartridgeError::InvalidPersistentData); }
        let ram_len = u32::from_le_bytes([data[6], data[7], data[8], data[9]]) as usize;
        let data_offset:usize=if version==2 {
            if data.len()<18{return Err(CartridgeError::InvalidPersistentData);}
            let fingerprint=u64::from_le_bytes(data[10..18].try_into().map_err(|_|CartridgeError::InvalidPersistentData)?);
            if fingerprint!=self.rom_fingerprint(){return Err(CartridgeError::InvalidPersistentData);}
            18
        } else {10};
        let expected_rtc = matches!(&self.mapper, Mapper::Mbc3 { has_rtc: true, .. });
        let expected_ram = self.ram_len();
        if ram_len != expected_ram || has_rtc != expected_rtc {
            return Err(CartridgeError::InvalidPersistentData);
        }
        let rtc_offset=data_offset.checked_add(ram_len).ok_or(CartridgeError::InvalidPersistentData)?;
        let expected_len=rtc_offset.checked_add(if has_rtc{9}else{0}).ok_or(CartridgeError::InvalidPersistentData)?;
        if data.len()!=expected_len{return Err(CartridgeError::InvalidPersistentData);}
        if has_rtc {
            let clock: [u8; 5] = data[rtc_offset..rtc_offset + 5].try_into().map_err(|_| CartridgeError::InvalidPersistentData)?;
            let subcycles = u32::from_le_bytes(data[rtc_offset + 5..rtc_offset + 9].try_into().map_err(|_| CartridgeError::InvalidPersistentData)?);
            if clock[0] >= 60 || clock[1] >= 60 || clock[2] >= 24 || clock[4] & 0x3E != 0 || subcycles >= 4_194_304 {
                return Err(CartridgeError::InvalidPersistentData);
            }
            if let Mapper::Mbc3 { rtc, latched_rtc, rtc_subsecond_cycles, .. } = &mut self.mapper {
                *rtc = clock;
                *latched_rtc = clock;
                *rtc_subsecond_cycles = subcycles;
            }
        }
        self.load_ram(&data[data_offset..rtc_offset])?;
        Ok(())
    }

    /// Restore cartridge RAM; reject images with a mismatched size.
    pub fn load_ram(&mut self, data: &[u8]) -> Result<(), CartridgeError> {
        let expected = match &self.mapper { Mapper::Mbc2 { .. } => 512, _ => self.ram.len() };
        if data.len() != expected { return Err(CartridgeError::RamSizeMismatch { expected, actual: data.len() }); }
        match &mut self.mapper {
            Mapper::Mbc2 { ram, .. } => for (dst, src) in ram.iter_mut().zip(data) { *dst = src & 0x0F; },
            _ => self.ram.copy_from_slice(data),
        }
        Ok(())
    }

    /// Validate all deserialized cartridge invariants before accepting a save state.
    pub(crate) fn is_valid(&self)->bool {
        if self.rom.len()<0x150{return false;}
        let Ok(kind)=parse_cartridge_type(self.rom[0x147]) else{return false;};
        let Ok(rom_size)=parse_rom_size(self.rom[0x148]) else{return false;};
        let Ok(ram_size)=parse_ram_size(self.rom[0x149]) else{return false;};
        let declared=match rom_size{RomSize::Banks(n)=>usize::from(n)*0x4000,RomSize::Bytes(n)=>n};
        if self.rom.len()<declared||self.header.cartridge_type!=kind||self.header.rom_size!=rom_size||self.header.ram_size!=ram_size||self.header.cgb_flag!=self.rom[0x143]{return false;}
        let expected_ram=match ram_size{RamSize::None=>0,RamSize::Bytes(n)=>n};
        let mapper_matches=matches!((&self.mapper,kind),
            (Mapper::RomOnly,CartridgeType::RomOnly)|(Mapper::Mbc1{..},CartridgeType::Mbc1)|
            (Mapper::Mbc2{..},CartridgeType::Mbc2)|(Mapper::Mbc3{..},CartridgeType::Mbc3)|
            (Mapper::Mbc5{..},CartridgeType::Mbc5));
        if !mapper_matches{return false;}
        match &self.mapper {
            Mapper::Mbc2{ram,..}=>ram.len()==512&&self.ram.is_empty(),
            Mapper::Mbc3{rtc,latched_rtc,rtc_subsecond_cycles,has_rtc,..}=>
                self.ram.len()==expected_ram&&*has_rtc==matches!(self.rom[0x147],0x0F|0x10)
                &&rtc[0]<60&&rtc[1]<60&&rtc[2]<24&&latched_rtc[0]<60&&latched_rtc[1]<60
                &&latched_rtc[2]<24&&*rtc_subsecond_cycles<4_194_304,
            _=>self.ram.len()==expected_ram,
        }
    }

    /// Stable non-cryptographic identity used to reject save states for another ROM.
    pub fn rom_fingerprint(&self) -> u64 {
        self.rom.iter().fold(0xCBF2_9CE4_8422_2325u64, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01B3))
    }

    pub fn rom_len(&self) -> usize { self.rom.len() }
    pub fn ram_len(&self) -> usize {
        match &self.mapper { Mapper::Mbc2 { .. } => 512, _ => self.ram.len() }
    }
}

fn parse_cartridge_type(code: u8) -> Result<CartridgeType, CartridgeError> {
    Ok(match code {
        0x00 | 0x08 | 0x09 => CartridgeType::RomOnly,
        0x01..=0x03 => CartridgeType::Mbc1,
        0x05..=0x06 => CartridgeType::Mbc2,
        0x0F..=0x13 => CartridgeType::Mbc3,
        0x19..=0x1E => CartridgeType::Mbc5,
        value => return Err(CartridgeError::UnsupportedCartridgeType(value)),
    })
}
fn parse_rom_size(code: u8) -> Result<RomSize, CartridgeError> {
    Ok(match code {
        0x00..=0x08 => RomSize::Banks(2u16 << code),
        0x52 => RomSize::Banks(72),
        0x53 => RomSize::Banks(80),
        0x54 => RomSize::Banks(96),
        value => return Err(CartridgeError::InvalidRomSizeCode(value)),
    })
}
fn parse_ram_size(code: u8) -> Result<RamSize, CartridgeError> {
    Ok(match code {
        0x00 => RamSize::None,
        0x01 => RamSize::Bytes(2 * 1024),
        0x02 => RamSize::Bytes(8 * 1024),
        0x03 => RamSize::Bytes(32 * 1024),
        0x04 => RamSize::Bytes(128 * 1024),
        0x05 => RamSize::Bytes(64 * 1024),
        value => return Err(CartridgeError::InvalidRamSizeCode(value)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rom(cart_type: u8, rom_size: u8, ram_size: u8) -> Vec<u8> {
        let banks = match rom_size { 0x00..=0x08 => 2usize << rom_size, _ => 2 };
        let mut bytes = vec![0; banks * 0x4000];
        bytes[0x134..0x13B].copy_from_slice(b"PEACEGB");
        bytes[0x143] = 0x80;
        bytes[0x147] = cart_type;
        bytes[0x148] = rom_size;
        bytes[0x149] = ram_size;
        for bank in 0..banks { bytes[bank * 0x4000] = bank as u8; }
        let checksum = bytes[0x134..=0x14c].iter().fold(0u8, |sum, byte| sum.wrapping_sub(*byte).wrapping_sub(1));
        bytes[0x14d] = checksum;
        bytes
    }

    #[test]
    fn parses_header_and_cgb_capability() {
        let cart = Cartridge::from_bytes(rom(0x00, 0x00, 0x00)).unwrap();
        assert_eq!(cart.header.title, "PEACEGB");
        assert_eq!(cart.header.cgb_flag, 0x80);
        assert!(cart.header.header_checksum_valid);
        assert_eq!(cart.mapper_kind(), MapperKind::RomOnly);
    }
    #[test]
    fn rejects_truncated_roms() {
        assert!(matches!(Cartridge::from_bytes(vec![0; 64]), Err(CartridgeError::RomTooSmall { .. })));
        assert!(matches!(Cartridge::from_bytes(rom(0x00, 0x02, 0x00)[..0x8000].to_vec()), Err(CartridgeError::RomSizeMismatch { .. })));
    }
    #[test]
    fn rom_only_ram_is_readable_and_small_ram_is_mirrored() {
        let mut cart = Cartridge::from_bytes(rom(0x08, 0x00, 0x01)).unwrap();
        cart.write(0xA000, 0x6C);
        assert_eq!(cart.read(0xA000), 0x6C);
        assert_eq!(cart.read(0xA800), 0x6C);
        cart.write(0xA800, 0x91);
        assert_eq!(cart.read(0xA000), 0x91);
    }

    #[test]
    fn mapper_banking_uses_header_declared_rom_size_not_trailing_file_data() {
        let mut bytes=rom(0x01,0x00,0x00);bytes.extend(vec![0xA5;0x8000]);
        let mut cart=Cartridge::from_bytes(bytes).unwrap();
        cart.write(0x2000,2);
        assert_eq!(cart.read(0x4000),0);
    }

    #[test]
    fn mbc1_switches_rom_banks_and_enables_ram() {
        let mut cart = Cartridge::from_bytes(rom(0x03, 0x02, 0x03)).unwrap();
        assert_eq!(cart.read(0x4000), 1);
        cart.write(0x2000, 2);
        assert_eq!(cart.read(0x4000), 2);
        assert_eq!(cart.read(0xA000), 0xFF);
        cart.write(0x0000, 0x0A);
        cart.write(0xA000, 0x5A);
        assert_eq!(cart.read(0xA000), 0x5A);
    }
    #[test]
    fn mbc2_uses_nibble_ram_and_address_line_selection() {
        let mut cart = Cartridge::from_bytes(rom(0x06, 0x03, 0x00)).unwrap();
        cart.write(0x0000, 0x0A);
        cart.write(0xA123, 0xAB);
        assert_eq!(cart.read(0xA323), 0xFB);
        cart.write(0x2100, 3);
        assert_eq!(cart.read(0x4000), 3);
    }
    #[test]
    fn mbc3_selects_ram_and_rtc_registers() {
        let mut cart = Cartridge::from_bytes(rom(0x10, 0x02, 0x03)).unwrap();
        cart.write(0x0000, 0x0A);
        cart.write(0x4000, 0x01);
        cart.write(0xA000, 0x77);
        assert_eq!(cart.read(0xA000), 0x77);
        cart.write(0x4000, 0x08);
        cart.write(0xA000, 42);
        cart.write(0x6000, 0);
        cart.write(0x6000, 1);
        assert_eq!(cart.read(0xA000), 42);
    }
    #[test]
    fn mbc5_ram_banks_are_independent() {
        let mut cart = Cartridge::from_bytes(rom(0x1B, 0x00, 0x03)).unwrap();
        cart.write(0x0000, 0x0A);
        cart.write(0x4000, 1); cart.write(0xA000, 0x11);
        cart.write(0x4000, 2); cart.write(0xA000, 0x22);
        cart.write(0x4000, 1); assert_eq!(cart.read(0xA000), 0x11);
        cart.write(0x4000, 2); assert_eq!(cart.read(0xA000), 0x22);
    }

    #[test]
    fn battery_metadata_distinguishes_ram_only_from_battery_ram() {
        let ram_only=Cartridge::from_bytes(rom(0x08,0x00,0x02)).unwrap();
        let battery=Cartridge::from_bytes(rom(0x09,0x00,0x02)).unwrap();
        assert!(!ram_only.has_battery());
        assert!(battery.has_battery());
    }

    #[test]
    fn mbc5_rumble_uses_bank_register_bit_three() {
        let mut cart = Cartridge::from_bytes(rom(0x1E, 0x00, 0x03)).unwrap();
        assert!(cart.has_battery());
        assert!(!cart.rumble_enabled());
        cart.write(0x0000, 0x0A);
        cart.write(0x4000, 0x0B);
        assert!(cart.rumble_enabled());
        cart.write(0x4000, 0x02);
        assert!(!cart.rumble_enabled());
        cart.write(0xA000, 0x55);
        assert_eq!(cart.read(0xA000), 0x55);
    }

    #[test]
    fn mbc5_supports_nine_bit_rom_banks() {
        let mut cart = Cartridge::from_bytes(rom(0x1B, 0x08, 0x03)).unwrap();
        cart.write(0x2000, 0x34);
        cart.write(0x3000, 1);
        assert_eq!(cart.read(0x4000), 0x34);
    }
    #[test]
    fn mbc3_rtc_large_cycle_advance_is_constant_time_and_wraps_days() {
        let mut cart=Cartridge::from_bytes(rom(0x0F,0x00,0x00)).unwrap();
        cart.write(0x0000,0x0A);cart.write(0x4000,0x0B);cart.write(0xA000,0xFF);
        cart.write(0x4000,0x0C);cart.write(0xA000,1);
        cart.advance_cycles(4_194_304u64*86_400*1_000);
        cart.write(0x4000,0x0C);cart.write(0x6000,0);cart.write(0x6000,1);
        assert_ne!(cart.read(0xA000)&0x80,0);
        cart.write(0x4000,0x0B);assert_eq!(cart.read(0xA000),0xE7);
        cart.advance_cycles(u64::MAX);
        cart.write(0x4000,0x08);cart.write(0x6000,0);cart.write(0x6000,1);
        assert!(cart.read(0xA000)<60);
    }

    #[test]
    fn mbc3_rtc_advances_from_emulated_cycles_and_latches() {
        let mut cart = Cartridge::from_bytes(rom(0x10, 0x00, 0x03)).unwrap();
        cart.write(0x0000, 0x0A);
        cart.write(0x4000, 0x08);
        cart.advance_cycles(4_194_303);
        cart.write(0x6000, 0); cart.write(0x6000, 1);
        assert_eq!(cart.read(0xA000), 0);
        cart.advance_cycles(1);
        cart.write(0x6000, 0); cart.write(0x6000, 1);
        assert_eq!(cart.read(0xA000), 1);
    }

    #[test]
    fn mbc3_rtc_halt_freezes_clock_and_day_overflow_sets_carry() {
        let mut cart = Cartridge::from_bytes(rom(0x0F, 0x00, 0x00)).unwrap();
        cart.write(0x0000, 0x0A); cart.write(0x4000, 0x0C); cart.write(0xA000, 0x40);
        cart.advance_cycles(4_194_304 * 2);
        cart.write(0x4000, 0x08); cart.write(0x6000, 0); cart.write(0x6000, 1);
        assert_eq!(cart.read(0xA000), 0);
        cart.write(0x4000, 0x0C); cart.write(0xA000, 0);
        cart.write(0x4000, 0x0B); cart.write(0xA000, 0xFF);
        cart.write(0x4000, 0x0C); cart.write(0xA000, 1);
        cart.write(0x4000, 0x08); cart.write(0x6000, 0); cart.write(0x6000, 1);
        cart.advance_cycles(4_194_304 * 86_400);
        cart.write(0x6000, 0); cart.write(0x6000, 1);
        cart.write(0x4000, 0x0C);
        assert_ne!(cart.read(0xA000) & 0x80, 0);
    }

    #[test]
    fn mbc3_without_rtc_does_not_expose_clock_registers() {
        let mut cart = Cartridge::from_bytes(rom(0x13, 0x00, 0x03)).unwrap();
        cart.write(0x0000, 0x0A); cart.write(0x4000, 0x08); cart.write(0xA000, 59);
        cart.advance_cycles(4_194_304 * 2);
        assert_eq!(cart.read(0xA000), 0xFF);
    }

    #[test]
    fn cartridge_ram_round_trips_and_rejects_wrong_sizes() {
        let mut cart = Cartridge::from_bytes(rom(0x03, 0x00, 0x02)).unwrap();
        cart.write(0x0000, 0x0A); cart.write(0xA000, 0x5A);
        let image = cart.save_ram();
        assert_eq!(image.len(), 8 * 1024);
        cart.write(0xA000, 0x11);
        cart.load_ram(&image).unwrap();
        assert_eq!(cart.read(0xA000), 0x5A);
        assert!(matches!(cart.load_ram(&image[..10]), Err(CartridgeError::RamSizeMismatch { .. })));
    }

    #[test]
    fn mbc3_battery_image_round_trips_ram_and_live_rtc() {
        let mut original = Cartridge::from_bytes(rom(0x10, 0x00, 0x03)).unwrap();
        original.write(0x0000, 0x0A);
        original.write(0xA000, 0x5A);
        original.advance_cycles(4_194_304 * 65);
        let image = original.save_persistent_data();
        let mut restored = Cartridge::from_bytes(rom(0x10, 0x00, 0x03)).unwrap();
        restored.load_persistent_data(&image).unwrap();
        restored.write(0x0000, 0x0A);
        assert_eq!(restored.read(0xA000), 0x5A);
        restored.write(0x4000, 0x09);
        restored.write(0x6000, 0); restored.write(0x6000, 1);
        assert_eq!(restored.read(0xA000), 1);
    }

    #[test]
    fn persistent_images_reject_wrong_cartridge_and_corrupt_data() {
        let source = Cartridge::from_bytes(rom(0x10, 0x00, 0x03)).unwrap();
        let image = source.save_persistent_data();
        let mut other = Cartridge::from_bytes(rom(0x03, 0x00, 0x03)).unwrap();
        assert!(matches!(other.load_persistent_data(&image), Err(CartridgeError::InvalidPersistentData)));
        let mut rtc = Cartridge::from_bytes(rom(0x10, 0x00, 0x03)).unwrap();
        assert!(matches!(rtc.load_persistent_data(&image[..image.len()-1]), Err(CartridgeError::InvalidPersistentData)));
    }

    #[test]
    fn legacy_version_one_persistent_images_remain_importable() {
        let source=Cartridge::from_bytes(rom(0x10,0x00,0x03)).unwrap();
        let mut legacy=source.save_persistent_data();
        legacy[4]=1;legacy.drain(10..18);
        let mut restored=Cartridge::from_bytes(rom(0x10,0x00,0x03)).unwrap();
        restored.load_persistent_data(&legacy).unwrap();
    }

    #[test]
    fn persistent_images_reject_a_different_rom_with_the_same_mapper_and_ram_size() {
        let source=Cartridge::from_bytes(rom(0x10,0x00,0x03)).unwrap();
        let image=source.save_persistent_data();
        let mut different_rom=rom(0x10,0x00,0x03);different_rom[0x200]=0x42;
        let mut target=Cartridge::from_bytes(different_rom).unwrap();
        assert!(matches!(target.load_persistent_data(&image),Err(CartridgeError::InvalidPersistentData)));
    }

    #[test]
    fn mbc2_reports_its_internal_ram_capacity() {
        let cart = Cartridge::from_bytes(rom(0x06, 0x00, 0x00)).unwrap();
        assert_eq!(cart.ram_len(), 512);
    }

    #[test]
    fn mbc2_nibble_ram_round_trips() {
        let mut cart = Cartridge::from_bytes(rom(0x06, 0x00, 0x00)).unwrap();
        cart.write(0x0000, 0x0A); cart.write(0xA000, 0xAB);
        let image = cart.save_ram();
        assert_eq!(image.len(), 512); assert_eq!(image[0], 0x0B);
        cart.write(0xA000, 0x01); cart.load_ram(&image).unwrap();
        assert_eq!(cart.read(0xA000), 0xFB);
    }
}
