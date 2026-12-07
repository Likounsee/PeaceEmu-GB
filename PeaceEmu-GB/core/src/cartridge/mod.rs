use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use arm7tdmi::memory::{Addr, BusIO, DebugRead};

pub mod header;
use header::CartridgeHeader;

mod backup;
pub use backup::BackupType;
use backup::eeprom::EepromController;
use backup::flash::Flash;
use backup::{BackupFile, BackupMemoryInterface};

mod gpio;
mod rtc;
use gpio::Gpio;

mod builder;
pub mod loader;
pub use builder::GamepakBuilder;

pub const GPIO_PORT_DATA: u32 = 0xC4;
pub const GPIO_PORT_DIRECTION: u32 = 0xC6;
pub const GPIO_PORT_CONTROL: u32 = 0xC8;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum BackupMedia {
    Sram(BackupFile),
    Flash(Flash),
    Eeprom(EepromController),
    Undetected,
}

pub type SymbolTable = HashMap<String, u32>;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Cartridge {
    pub header: CartridgeHeader,
    #[serde(skip)]
    bytes: Box<[u8]>,
    #[serde(skip)]
    size: usize,
    gpio: Option<Gpio>,
    symbols: Option<SymbolTable>, // TODO move it somewhere else
    pub(crate) backup: BackupMedia,
}

impl BackupMedia {
    pub(crate) fn matches_type(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Sram(_), Self::Sram(_))
                | (Self::Flash(_), Self::Flash(_))
                | (Self::Eeprom(_), Self::Eeprom(_))
                | (Self::Undetected, Self::Undetected)
        )
    }

    pub(crate) fn rebind_persistence_from(
        &mut self,
        active: &Self,
        preserve_decoded_memory: bool,
    ) {
        match (self, active) {
            (Self::Sram(decoded), Self::Sram(current)) => {
                decoded.rebind_persistence_from(current, preserve_decoded_memory);
            }
            (Self::Flash(decoded), Self::Flash(current)) => {
                decoded.rebind_persistence_from(current, preserve_decoded_memory);
            }
            (Self::Eeprom(decoded), Self::Eeprom(current)) => {
                decoded.rebind_persistence_from(current, preserve_decoded_memory);
            }
            (Self::Undetected, Self::Undetected) => {}
            _ => {
                // A save-state with a different backup type must never supply
                // a replacement filesystem path for the active cartridge.
            }
        }
    }
}

impl Cartridge {
    pub fn get_symbols(&self) -> &Option<SymbolTable> {
        &self.symbols
    }
    pub fn get_gpio(&self) -> &Option<Gpio> {
        &self.gpio
    }

    pub fn set_rom_bytes(&mut self, bytes: Box<[u8]>) {
        self.size = bytes.len();
        self.bytes = bytes;
    }

    /// Rebind decoded backup persistence to the current ROM's already-open save.
    pub(crate) fn rebind_backup_persistence_from(
        &mut self,
        active: &Cartridge,
        preserve_decoded_memory: bool,
    ) {
        self.backup
            .rebind_persistence_from(&active.backup, preserve_decoded_memory);
    }

    /// Debug symbols belong to the loaded ROM/debug session, not machine state.
    /// Restore them from the active cartridge instead of serializing them.
    pub(crate) fn restore_debug_symbols_from(&mut self, active: &Cartridge) {
        self.symbols = active.symbols.clone();
    }

    pub(crate) fn detach_backup_persistence(&mut self) {
        match &mut self.backup {
            BackupMedia::Sram(memory) => memory.detach_persistence(),
            BackupMedia::Flash(flash) => flash.detach_persistence(),
            BackupMedia::Eeprom(eeprom) => eeprom.detach_persistence(),
            BackupMedia::Undetected => {}
        }
    }

    /// Normalize decoded backup state to supported in-memory geometry without
    /// retaining or opening any serialized host filesystem path.
    pub(crate) fn sanitize_backup_state(&mut self) {
        match &mut self.backup {
            BackupMedia::Sram(memory) => memory.reset_in_memory(0x8000),
            BackupMedia::Flash(flash) => flash.sanitize_for_restore(),
            BackupMedia::Eeprom(eeprom) => eeprom.sanitize_for_restore(),
            BackupMedia::Undetected => {}
        }
    }

    /// Capture the active cartridge save memory independently from its backing path.
    /// Save states need this snapshot because BackupFile's legacy serialized shape
    /// intentionally contains only the save geometry and path.
    pub(crate) fn backup_save_snapshot(&self) -> Option<Vec<u8>> {
        match &self.backup {
            BackupMedia::Sram(memory) => Some(memory.bytes().to_vec()),
            BackupMedia::Flash(flash) => Some(flash.save_snapshot()),
            BackupMedia::Eeprom(eeprom) => Some(eeprom.save_snapshot()),
            BackupMedia::Undetected => None,
        }
    }

    /// Restore the save-memory bytes captured alongside a save state.
    /// Each backend validates its existing geometry before accepting the snapshot.
    pub(crate) fn restore_backup_save_snapshot(&mut self, snapshot: Option<Vec<u8>>) -> bool {
        let Some(snapshot) = snapshot else {
            return true;
        };

        let restored = match &mut self.backup {
            BackupMedia::Sram(memory) => memory.restore_snapshot(&snapshot),
            BackupMedia::Flash(flash) => flash.restore_snapshot(&snapshot),
            BackupMedia::Eeprom(eeprom) => eeprom.restore_snapshot(&snapshot),
            BackupMedia::Undetected => {
                log::warn!("rejected cartridge save-state snapshot without detected backup media");
                false
            }
        };

        if !restored {
            log::warn!("rejected incompatible cartridge save-state snapshot");
        }
        restored
    }

    pub fn get_rom_bytes(&self) -> &[u8] {
        &self.bytes
    }

    // 'Clones' the cartridge without the ROM buffer
    pub fn thin_copy(&self) -> Cartridge {
        let mut cartridge = Cartridge {
            header: self.header.clone(),
            bytes: Default::default(),
            size: 0,
            gpio: self.gpio.clone(),
            // ELF/debug symbols are host-side metadata and can be very large.
            // They are not emulated machine state and are rebound from the
            // active cartridge when restoring into an existing machine.
            symbols: None,
            backup: self.backup.clone(),
        };
        cartridge.detach_backup_persistence();
        cartridge
    }

    pub fn update_from(&mut self, other: Cartridge) {
        self.header = other.header;
        self.gpio = other.gpio;
        self.symbols = other.symbols;
        self.backup = other.backup;
    }

    #[inline]
    /// From GBATEK:
    /// Reading from GamePak ROM when no Cartridge is inserted -
    ///     Because Gamepak uses the same signal-lines for both 16bit data and for lower 16bit halfword address,
    ///     the entire gamepak ROM area is effectively filled by incrementing 16bit values (Address/2 AND FFFFh).
    fn read_unused(&self, addr: Addr) -> u8 {
        let x = (addr / 2) & 0xffff;
        if addr & 1 != 0 {
            (x >> 8) as u8
        } else {
            x as u8
        }
    }
}

use super::sysbus::consts::*;

pub const EEPROM_BASE_ADDR: u32 = 0x0DFF_FF00;

fn is_gpio_access(addr: u32) -> bool {
    matches!(
        addr & 0x1ff_ffff,
        GPIO_PORT_DATA | GPIO_PORT_DIRECTION | GPIO_PORT_CONTROL
    )
}

impl BusIO for Cartridge {
    fn read_8(&mut self, addr: Addr) -> u8 {
        let offset = (addr & 0x01ff_ffff) as usize;
        match addr & 0xff000000 {
            SRAM_LO | SRAM_HI => match &self.backup {
                BackupMedia::Sram(memory) => memory.read((addr & 0x7FFF) as usize),
                BackupMedia::Flash(flash) => flash.read(addr),
                _ => 0,
            },
            _ => {
                if offset >= self.size {
                    self.read_unused(addr)
                } else {
                    unsafe { *self.bytes.get_unchecked(offset) }
                }
            }
        }
    }

    fn read_16(&mut self, addr: u32) -> u16 {
        if is_gpio_access(addr)
            && let Some(gpio) = &self.gpio
        {
            if !gpio.is_readable() {
                // In write-only mode the cartridge keeps driving the ROM data
                // bus at these addresses; expose the ROM bytes, not GPIO state.
                return self.default_read_16(addr);
            }
            return gpio.read(addr & 0x1ff_ffff);
        }

        if addr & 0xff000000 == GAMEPAK_WS2_HI
            && (self.bytes.len() <= 16 * 1024 * 1024 || addr >= EEPROM_BASE_ADDR)
            && let BackupMedia::Eeprom(spi) = &self.backup
        {
            return spi.read_half(addr);
        }
        self.default_read_16(addr)
    }

    fn write_8(&mut self, addr: u32, value: u8) {
        match addr & 0xff000000 {
            SRAM_LO | SRAM_HI => match &mut self.backup {
                BackupMedia::Flash(flash) => flash.write(addr, value),
                BackupMedia::Sram(memory) => memory.write((addr & 0x7FFF) as usize, value),
                _ => {}
            },
            _ => {} // TODO allow the debugger to write
        };
    }

    fn write_16(&mut self, addr: u32, value: u16) {
        if is_gpio_access(addr)
            && let Some(gpio) = &mut self.gpio
        {
            gpio.write(addr & 0x1ff_ffff, value);
            return;
        }

        if addr & 0xff000000 == GAMEPAK_WS2_HI
            && (self.bytes.len() <= 16 * 1024 * 1024 || addr >= EEPROM_BASE_ADDR)
            && let BackupMedia::Eeprom(spi) = &mut self.backup
        {
            return spi.write_half(addr, value);
        }
        self.default_write_16(addr, value);
    }
}

impl DebugRead for Cartridge {
    fn debug_read_8(&mut self, addr: Addr) -> u8 {
        let offset = (addr & 0x01ff_ffff) as usize;
        if offset >= self.size {
            self.read_unused(addr)
        } else {
            self.bytes[offset]
        }
    }
}


#[cfg(test)]
mod gpio_bus_tests {
    use super::*;

    fn cartridge_with_rtc_gpio() -> Cartridge {
        let mut bytes = vec![0u8; 0x200].into_boxed_slice();
        bytes[GPIO_PORT_DATA as usize..GPIO_PORT_DATA as usize + 2]
            .copy_from_slice(&0x1234u16.to_le_bytes());
        bytes[GPIO_PORT_DIRECTION as usize..GPIO_PORT_DIRECTION as usize + 2]
            .copy_from_slice(&0x5678u16.to_le_bytes());
        bytes[GPIO_PORT_CONTROL as usize..GPIO_PORT_CONTROL as usize + 2]
            .copy_from_slice(&0x9abcu16.to_le_bytes());

        Cartridge {
            header: CartridgeHeader {
                game_title: "GPIO TEST   ".to_string(),
                game_code: "TGPE".to_string(),
                maker_code: "01".to_string(),
                software_version: 0,
                checksum: 0,
            },
            size: bytes.len(),
            bytes,
            gpio: Some(Gpio::new_rtc()),
            symbols: None,
            backup: BackupMedia::Undetected,
        }
    }

    #[test]
    fn write_only_gpio_addresses_read_back_rom_data_until_enabled() {
        let mut cartridge = cartridge_with_rtc_gpio();

        assert_eq!(cartridge.read_16(0x0800_00c4), 0x1234);
        assert_eq!(cartridge.read_16(0x0800_00c6), 0x5678);
        assert_eq!(cartridge.read_16(0x0800_00c8), 0x9abc);

        cartridge.write_16(0x0800_00c8, 1);

        // Once enabled, the GPIO control register itself is read back from
        // the device rather than from the underlying ROM image.
        assert_eq!(cartridge.read_16(0x0800_00c8), 1);
        assert_eq!(cartridge.read_16(0x0800_00c6), 0x000f);
    }

    #[test]
    fn thin_copy_omits_debug_symbols_and_restore_rebinds_them() {
        let mut active = cartridge_with_rtc_gpio();
        active.symbols = Some(HashMap::from([
            ("entry".to_owned(), 0x0800_0000),
            ("loop".to_owned(), 0x0800_0100),
        ]));

        let mut decoded = active.thin_copy();
        assert!(
            decoded.symbols.is_none(),
            "debug symbols must not inflate serialized machine state",
        );

        decoded.restore_debug_symbols_from(&active);
        assert_eq!(decoded.symbols, active.symbols);
    }

    #[test]
    fn gpio_rom_fallback_is_preserved_when_no_gpio_device_exists() {
        let mut cartridge = cartridge_with_rtc_gpio();
        cartridge.gpio = None;

        assert_eq!(cartridge.read_16(0x0800_00c4), 0x1234);
        assert_eq!(cartridge.read_16(0x0800_00c6), 0x5678);
        assert_eq!(cartridge.read_16(0x0800_00c8), 0x9abc);
    }
}
