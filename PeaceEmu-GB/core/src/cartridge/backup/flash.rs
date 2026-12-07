use super::{BackupFile, BackupMemoryInterface};

use num::FromPrimitive;
use num_derive::{FromPrimitive, ToPrimitive};
use serde::{Deserialize, Serialize};

use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
enum FlashWriteSequence {
    Initial,
    Magic,
    Command,
    Argument,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
enum FlashMode {
    Initial,
    ChipId,
    Erase,
    Write,
    Select,
}

#[derive(Debug, ToPrimitive, FromPrimitive)]
enum FlashCommand {
    EnterIdMode = 0x90,
    TerminateIdMode = 0xf0,
    Erase = 0x80,
    EraseEntireChip = 0x10,
    EraseSector = 0x30,
    WriteByte = 0xa0,
    SelectBank = 0xb0,
}

#[derive(Debug)]
pub enum FlashSize {
    Flash64k,
    Flash128k,
}

impl From<FlashSize> for usize {
    fn from(val: FlashSize) -> Self {
        match val {
            FlashSize::Flash64k => 64 * 1024,
            FlashSize::Flash128k => 128 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Flash {
    chip_id: u16,
    size: usize,
    wrseq: FlashWriteSequence,
    mode: FlashMode,
    bank: usize,
    memory: BackupFile,
}

const MACRONIX_64K_CHIP_ID: u16 = 0x1CC2;
const MACRONIX_128K_CHIP_ID: u16 = 0x09c2;

const SECTOR_SIZE: usize = 0x1000;
const BANK_SIZE: usize = 0x10000;
const COMMAND_ADDR: u32 = 0x0E00_5555;
const MAGIC_ADDR: u32 = 0x0E00_2AAA;
const BANK_SELECT_ADDR: u32 = 0x0E00_0000;

impl Flash {
    pub fn new(flash_path: Option<PathBuf>, flash_size: FlashSize) -> Flash {
        let chip_id = match flash_size {
            FlashSize::Flash64k => MACRONIX_64K_CHIP_ID,
            FlashSize::Flash128k => MACRONIX_128K_CHIP_ID,
        };

        let size: usize = flash_size.into();
        let memory = BackupFile::new(size, flash_path);

        Flash {
            chip_id,
            wrseq: FlashWriteSequence::Initial,
            mode: FlashMode::Initial,
            size,
            bank: 0,
            memory,
        }
    }

    fn reset_sequence(&mut self) {
        self.wrseq = FlashWriteSequence::Initial;
    }

    fn reset_command_state(&mut self) {
        self.reset_sequence();
        if self.mode == FlashMode::Erase
            || self.mode == FlashMode::Write
            || self.mode == FlashMode::Select
        {
            self.mode = FlashMode::Initial;
        }
    }

    fn command(&mut self, addr: u32, value: u8) {
        let Some(command) = FlashCommand::from_u8(value) else {
            log::warn!("[FLASH] ignored unknown command {value:#04x}");
            self.reset_command_state();
            return;
        };

        match (addr, command) {
            (COMMAND_ADDR, FlashCommand::EnterIdMode) => {
                self.mode = FlashMode::ChipId;
                self.reset_sequence();
            }
            (COMMAND_ADDR, FlashCommand::TerminateIdMode) => {
                self.mode = FlashMode::Initial;
                self.reset_sequence();
            }
            (COMMAND_ADDR, FlashCommand::Erase) => {
                self.mode = FlashMode::Erase;
                self.reset_sequence();
            }
            (COMMAND_ADDR, FlashCommand::EraseEntireChip) => {
                if self.mode == FlashMode::Erase {
                    self.memory.bytes_mut().fill(0xff);
                    self.memory.flush();
                } else {
                    log::warn!("[FLASH] ignored chip erase outside erase mode");
                }
                self.reset_command_state();
            }
            (address, FlashCommand::EraseSector) if (0x0E00_0000..=0x0E00_FFFF).contains(&address) => {
                if self.mode == FlashMode::Erase {
                    let sector_offset = self.flash_offset((address & 0xf000) as usize);
                    let sector_end = sector_offset
                        .saturating_add(SECTOR_SIZE)
                        .min(self.memory.bytes().len());
                    if let Some(sector) = self.memory.bytes_mut().get_mut(sector_offset..sector_end) {
                        sector.fill(0xff);
                        self.memory.flush();
                    } else {
                        log::warn!(
                            "[FLASH] ignored sector erase outside backing save memory at {sector_offset:#x}"
                        );
                    }
                } else {
                    log::warn!("[FLASH] ignored sector erase outside erase mode");
                }
                self.reset_command_state();
            }
            (COMMAND_ADDR, FlashCommand::WriteByte) => {
                self.mode = FlashMode::Write;
                self.wrseq = FlashWriteSequence::Argument;
            }
            (COMMAND_ADDR, FlashCommand::SelectBank) if self.memory.bytes().len() > BANK_SIZE => {
                self.mode = FlashMode::Select;
                self.wrseq = FlashWriteSequence::Argument;
            }
            (addr, command) => {
                log::warn!("[FLASH] ignored invalid command {command:?} at {addr:#x}");
                self.reset_command_state();
            }
        }
    }

    /// Returns the physical offset inside flash according to the selected bank.
    #[inline]
    fn flash_offset(&self, offset: usize) -> usize {
        // The serialized logical size can disagree with the actual backing
        // buffer in a damaged or incompatible save state. The buffer is the
        // authoritative physical capacity for bank selection.
        let bank_count = (self.memory.bytes().len() / BANK_SIZE).max(1);
        let bank = self.bank % bank_count;
        bank * BANK_SIZE + (offset & 0xffff)
    }

    pub(crate) fn detach_persistence(&mut self) {
        self.memory.detach_persistence();
    }

    pub(crate) fn sanitize_for_restore(&mut self) {
        self.size = match self.size {
            BANK_SIZE => BANK_SIZE,
            size if size == 2 * BANK_SIZE => 2 * BANK_SIZE,
            _ => BANK_SIZE,
        };
        self.chip_id = if self.size == 2 * BANK_SIZE {
            MACRONIX_128K_CHIP_ID
        } else {
            MACRONIX_64K_CHIP_ID
        };
        self.bank = if self.size == 2 * BANK_SIZE {
            self.bank.min(1)
        } else {
            0
        };
        self.memory.reset_in_memory(self.size);
    }

    pub(crate) fn rebind_persistence_from(
        &mut self,
        active: &Self,
        preserve_decoded_memory: bool,
    ) {
        if !preserve_decoded_memory {
            self.size = active.size;
            self.chip_id = active.chip_id;
            self.bank = if active.size > BANK_SIZE {
                self.bank.min(1)
            } else {
                0
            };
        }
        self.memory
            .rebind_persistence_from(&active.memory, preserve_decoded_memory);
    }

    pub(crate) fn save_snapshot(&self) -> Vec<u8> {
        self.memory.bytes().to_vec()
    }

    pub(crate) fn restore_snapshot(&mut self, snapshot: &[u8]) -> bool {
        self.memory.restore_snapshot(snapshot)
    }

    pub fn read(&self, addr: u32) -> u8 {
        let offset = (addr & 0xffff) as usize;

        if self.mode == FlashMode::ChipId {
            match offset {
                0 => (self.chip_id & 0xff) as u8,
                1 => (self.chip_id >> 8) as u8,
                _ => {
                    log::warn!("[FLASH] invalid chip-ID read at offset {offset:#x}");
                    0xff
                }
            }
        } else {
            self.memory.read(self.flash_offset(offset))
        }
    }

    pub fn write(&mut self, addr: u32, value: u8) {
        trace!("[FLASH] write {:#x}={:#x}", addr, value);
        match self.wrseq {
            FlashWriteSequence::Initial => {
                if addr == COMMAND_ADDR && value == 0xAA {
                    self.wrseq = FlashWriteSequence::Magic;
                }
            }
            FlashWriteSequence::Magic => {
                if addr == MAGIC_ADDR && value == 0x55 {
                    self.wrseq = FlashWriteSequence::Command;
                } else {
                    self.reset_sequence();
                }
            }
            FlashWriteSequence::Command => self.command(addr, value),
            FlashWriteSequence::Argument => {
                match self.mode {
                    FlashMode::Write => {
                        let offset = self.flash_offset((addr & 0xffff) as usize);
                        // NOR flash programming can only clear bits. Bits are
                        // restored to 1 exclusively by an erase operation.
                        let programmed = self.memory.read(offset) & value;
                        self.memory.write(offset, programmed);
                    }
                    FlashMode::Select => {
                        if addr == BANK_SELECT_ADDR {
                            let bank_count = (self.memory.bytes().len() / BANK_SIZE).max(1);
                            self.bank = (value as usize) % bank_count;
                        } else {
                            log::warn!("[FLASH] ignored invalid bank-select address {addr:#x}");
                        }
                    }
                    _ => {
                        log::warn!("[FLASH] discarded argument in invalid command state");
                    }
                }
                self.mode = FlashMode::Initial;
                self.reset_sequence();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unlock_and_command(flash: &mut Flash, value: u8) {
        flash.write(COMMAND_ADDR, 0xAA);
        flash.write(MAGIC_ADDR, 0x55);
        flash.write(COMMAND_ADDR, value);
    }

    #[test]
    fn flash_byte_programming_round_trips() {
        let mut flash = Flash::new(None, FlashSize::Flash64k);
        unlock_and_command(&mut flash, 0xA0);
        flash.write(0x0E00_0123, 0x5A);
        assert_eq!(flash.read(0x0E00_0123), 0x5A);
    }

    #[test]
    fn programming_flash_cannot_change_zero_bits_back_to_one() {
        let mut flash = Flash::new(None, FlashSize::Flash64k);

        unlock_and_command(&mut flash, 0xA0);
        flash.write(0x0E00_0042, 0x0F);
        unlock_and_command(&mut flash, 0xA0);
        flash.write(0x0E00_0042, 0xF0);

        assert_eq!(flash.read(0x0E00_0042), 0x00);
    }

    #[test]
    fn sector_erase_only_erases_the_selected_sector() {
        let mut flash = Flash::new(None, FlashSize::Flash64k);

        unlock_and_command(&mut flash, 0xA0);
        flash.write(0x0E00_5ABC, 0x00);
        unlock_and_command(&mut flash, 0xA0);
        flash.write(0x0E00_3ABC, 0x12);

        // Erase command unlock sequence, followed by the sector address.
        flash.write(COMMAND_ADDR, 0xAA);
        flash.write(MAGIC_ADDR, 0x55);
        flash.write(COMMAND_ADDR, 0x80);
        flash.write(COMMAND_ADDR, 0xAA);
        flash.write(MAGIC_ADDR, 0x55);
        flash.write(0x0E00_5ABC, 0x30);

        assert_eq!(flash.read(0x0E00_5ABC), 0xff);
        assert_eq!(flash.read(0x0E00_3ABC), 0x12);
    }

    #[test]
    fn chip_erase_clears_programmed_bytes_and_persists_the_result() {
        let path = std::env::temp_dir().join(format!(
            "peaceemu-flash-chip-erase-{}.sav",
            std::process::id()
        ));
        let mut flash = Flash::new(Some(path.clone()), FlashSize::Flash64k);
        unlock_and_command(&mut flash, 0xA0);
        flash.write(0x0E00_0010, 0x12);
        unlock_and_command(&mut flash, 0xA0);
        flash.write(0x0E00_FFF0, 0x34);

        unlock_and_command(&mut flash, 0x80);
        unlock_and_command(&mut flash, 0x10);

        assert_eq!(flash.read(0x0E00_0010), 0xff);
        assert_eq!(flash.read(0x0E00_FFF0), 0xff);
        let persisted = std::fs::read(&path).unwrap();
        assert_eq!(persisted[0x10], 0xff);
        assert_eq!(persisted[0xfff0], 0xff);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn invalid_commands_and_chip_id_offsets_do_not_panic() {
        let mut flash = Flash::new(None, FlashSize::Flash64k);
        unlock_and_command(&mut flash, 0x7F);
        assert_eq!(flash.read(0x0E00_0002), 0xff);
    }

    #[test]
    fn sector_erase_handles_backing_memory_smaller_than_serialized_flash_size() {
        // A damaged/incompatible save state can contain inconsistent logical
        // geometry and backing storage. Sector erase must remain bounds-safe.
        let mut flash = Flash {
            chip_id: MACRONIX_128K_CHIP_ID,
            size: 128 * 1024,
            wrseq: FlashWriteSequence::Initial,
            mode: FlashMode::Initial,
            bank: 1,
            memory: BackupFile::new(64 * 1024, None),
        };
        flash.memory.bytes_mut().fill(0x00);

        unlock_and_command(&mut flash, 0x80);
        flash.write(COMMAND_ADDR, 0xAA);
        flash.write(MAGIC_ADDR, 0x55);
        flash.write(0x0E00_1000, 0x30);

        assert!(flash.memory.bytes()[0x1000..0x2000]
            .iter()
            .all(|byte| *byte == 0xff));
        assert!(flash.memory.bytes()[..0x1000]
            .iter()
            .all(|byte| *byte == 0x00));
        assert!(flash.memory.bytes()[0x2000..]
            .iter()
            .all(|byte| *byte == 0x00));
    }

    #[test]
    fn save_snapshots_preserve_both_flash_geometries_and_reject_mismatches() {
        let mut flash64 = Flash::new(None, FlashSize::Flash64k);
        flash64.memory.bytes_mut()[0x1234] = 0x42;
        let snapshot64 = flash64.save_snapshot();
        flash64.memory.bytes_mut()[0x1234] = 0x00;
        assert!(flash64.restore_snapshot(&snapshot64));
        assert_eq!(flash64.read(0x0e00_1234), 0x42);
        assert!(!flash64.restore_snapshot(&snapshot64[..snapshot64.len() - 1]));

        let mut flash128 = Flash::new(None, FlashSize::Flash128k);
        flash128.memory.bytes_mut()[0x1_2345] = 0x68;
        let snapshot128 = flash128.save_snapshot();
        flash128.memory.bytes_mut()[0x1_2345] = 0x00;
        assert!(flash128.restore_snapshot(&snapshot128));
        assert_eq!(flash128.memory.bytes()[0x1_2345], 0x68);
        assert!(!flash128.restore_snapshot(&snapshot64));
    }

    #[test]
    fn restoring_flash_save_state_snapshot_updates_persistent_storage() {
        let path = std::env::temp_dir().join(format!(
            "peaceemu-flash-snapshot-{}.sav",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut flash = Flash::new(Some(path.clone()), FlashSize::Flash128k);

        flash.memory.bytes_mut()[0x1_2345] = 0x68;
        flash.memory.flush();
        let snapshot = flash.save_snapshot();

        flash.memory.bytes_mut()[0x1_2345] = 0x00;
        flash.memory.flush();
        assert_eq!(std::fs::read(&path).unwrap()[0x1_2345], 0x00);

        assert!(flash.restore_snapshot(&snapshot));
        assert_eq!(flash.memory.bytes()[0x1_2345], 0x68);
        assert_eq!(std::fs::read(&path).unwrap()[0x1_2345], 0x68);

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn corrupted_flash_geometry_and_bank_are_normalized_for_restore() {
        let mut flash = Flash::new(None, FlashSize::Flash64k);
        flash.size = usize::MAX;
        flash.chip_id = 0;
        flash.bank = usize::MAX;

        flash.sanitize_for_restore();

        assert_eq!(flash.size, BANK_SIZE);
        assert_eq!(flash.chip_id, MACRONIX_64K_CHIP_ID);
        assert_eq!(flash.bank, 0);
        assert_eq!(flash.memory.bytes().len(), BANK_SIZE);

        let mut flash128 = Flash::new(None, FlashSize::Flash128k);
        flash128.bank = usize::MAX;
        flash128.sanitize_for_restore();
        assert_eq!(flash128.size, 2 * BANK_SIZE);
        assert_eq!(flash128.chip_id, MACRONIX_128K_CHIP_ID);
        assert_eq!(flash128.bank, 1);
    }

    #[test]
    fn bank_selection_is_limited_to_physical_flash_banks() {
        let mut flash = Flash::new(None, FlashSize::Flash128k);
        unlock_and_command(&mut flash, 0xB0);
        flash.write(BANK_SELECT_ADDR, 0xFF);
        unlock_and_command(&mut flash, 0xA0);
        flash.write(0x0E00_0042, 0xA5);
        assert_eq!(flash.read(0x0E00_0042), 0xA5);
    }
}
