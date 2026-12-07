use super::{BackupFile, BackupMemoryInterface};

use bytesize;
use num::FromPrimitive;
use num_derive::{FromPrimitive, ToPrimitive};
use serde::{Deserialize, Serialize};

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy)]
pub enum EepromType {
    Eeprom512,
    Eeprom8k,
}

#[derive(Debug, Serialize, Deserialize, Copy, Clone)]
enum EepromAddressBits {
    Eeprom6bit,
    Eeprom14bit,
}

impl EepromType {
    fn size(&self) -> usize {
        match self {
            EepromType::Eeprom512 => 0x0200,
            EepromType::Eeprom8k => 0x2000,
        }
    }
    fn bits(&self) -> EepromAddressBits {
        match self {
            EepromType::Eeprom512 => EepromAddressBits::Eeprom6bit,
            EepromType::Eeprom8k => EepromAddressBits::Eeprom14bit,
        }
    }
}

impl From<EepromAddressBits> for usize {
    fn from(bits: EepromAddressBits) -> usize {
        match bits {
            EepromAddressBits::Eeprom6bit => 6,
            EepromAddressBits::Eeprom14bit => 14,
        }
    }
}

#[derive(
    Serialize, Deserialize, Debug, ToPrimitive, FromPrimitive, PartialEq, Copy, Clone, Default,
)]
enum SpiInstruction {
    #[default]
    Read = 0b011,
    Write = 0b010,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Copy, Clone, Default)]
enum SpiState {
    #[default]
    RxInstruction,
    RxAddress(SpiInstruction),
    StopBit(SpiInstruction),
    TxDummy,
    TxData,
    RxData,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EepromChip {
    memory: BackupFile,
    addr_bits: EepromAddressBits,

    state: SpiState,
    rx_count: usize,
    rx_buffer: u64,

    tx_count: usize,
    tx_buffer: u64,

    address: usize,

    chip_ready: bool, // used to signal that the eeprom program was finished
                      // In real hardware, it takes some time for the values to be programmed into the eeprom,
                      // But we do it right away.
}

impl EepromChip {
    fn new(eeprom_type: EepromType, mut memory: BackupFile) -> EepromChip {
        memory.resize(eeprom_type.size());
        EepromChip {
            memory,
            addr_bits: eeprom_type.bits(),

            state: SpiState::RxInstruction,

            rx_count: 0,
            rx_buffer: 0,

            tx_count: 0,
            tx_buffer: 0,

            address: 0,

            chip_ready: false,
        }
    }

    fn set_type(&mut self, eeprom_type: EepromType) {
        self.addr_bits = eeprom_type.bits();
        self.memory.resize(eeprom_type.size());
    }

    fn reset_rx_buffer(&mut self) {
        self.rx_buffer = 0;
        self.rx_count = 0;
    }

    fn reset_tx_buffer(&mut self) {
        self.tx_buffer = 0;
        self.tx_count = 0;
    }

    fn fill_tx_buffer(&mut self) {
        let mut tx_buffer = 0u64;
        for i in 0..8 {
            tx_buffer <<= 8;
            let byte = self
                .address
                .checked_add(i)
                .map_or(0xff, |offset| self.memory.read(offset));
            tx_buffer |= byte as u64;
        }
        self.tx_buffer = tx_buffer;
        self.tx_count = 0;
    }

    fn clock_data_in(&mut self, address: u32, si: u8) {
        use SpiInstruction::*;
        use SpiState::*;

        // Read the si signal into the rx_buffer
        trace!("({:?}) addr={:#x} RX bit {}", self.state, address, si);
        self.rx_buffer = (self.rx_buffer << 1) | (if si & 1 != 0 { 1 } else { 0 });
        self.rx_count = self.rx_count.saturating_add(1);

        let mut next_state: Option<SpiState> = None;

        match self.state {
            RxInstruction => {
                // If instruction was recvd, proceed to recv the address
                if self.rx_count >= 2 {
                    let Some(insn) = SpiInstruction::from_u64(self.rx_buffer) else {
                        // Invalid serial commands must not crash the emulator. Reset
                        // the protocol to its command boundary so the game can retry.
                        log::warn!("EEPROM ignored invalid SPI command {:#04b}", self.rx_buffer);
                        self.state = RxInstruction;
                        self.reset_rx_buffer();
                        return;
                    };
                    next_state = Some(RxAddress(insn));
                    self.reset_rx_buffer();
                }
            }
            RxAddress(insn) => {
                if self.rx_count >= bitfield::Into::<usize>::into(self.addr_bits) {
                    self.address = (self.rx_buffer as usize) * 8;
                    trace!(
                        "{:?} mode , recvd address = {:#x} (rx_buffer={:#x})",
                        insn, self.address, self.rx_buffer
                    );
                    match insn {
                        Read => {
                            next_state = Some(StopBit(Read));
                        }
                        Write => {
                            next_state = Some(RxData);
                            self.chip_ready = false;
                            self.reset_rx_buffer();
                        }
                    }
                }
            }
            StopBit(Read) => {
                if self.rx_buffer & 1 != 0 {
                    log::warn!("EEPROM rejected READ command with an invalid stop bit");
                    self.state = RxInstruction;
                    self.reset_rx_buffer();
                    self.reset_tx_buffer();
                    return;
                }
                next_state = Some(TxDummy);
                self.reset_rx_buffer();
                self.reset_tx_buffer();
            }
            RxData => {
                if self.rx_count >= 64 {
                    // Hold the complete page in the transmit buffer until the
                    // stop bit arrives. A malformed command must not modify the
                    // persistent save before the transaction is accepted.
                    self.tx_buffer = self.rx_buffer;
                    self.reset_rx_buffer();
                    next_state = Some(StopBit(Write));
                }
            }
            StopBit(Write) => {
                if self.rx_buffer & 1 == 0 {
                    debug!(
                        "writing {:#x} to memory address {:#x}",
                        self.tx_buffer, self.address
                    );
                    let bytes = self.tx_buffer.to_be_bytes();
                    let end = self.address.checked_add(bytes.len());
                    if let Some(destination) = end
                        .and_then(|end| self.memory.bytes_mut().get_mut(self.address..end))
                    {
                        destination.copy_from_slice(&bytes);
                        self.memory.flush();
                        self.chip_ready = true;
                    } else {
                        log::warn!(
                            "ignored EEPROM write outside save memory: address {:#x}",
                            self.address
                        );
                    }
                } else {
                    log::warn!("EEPROM rejected WRITE command with an invalid stop bit");
                }
                self.state = RxInstruction;
                self.reset_rx_buffer();
                self.reset_tx_buffer();
            }
            _ => {}
        }
        if let Some(next_state) = next_state {
            self.state = next_state;
        }
    }

    fn clock_data_out(&mut self, address: u32) -> u8 {
        use SpiState::*;

        let mut next_state = None;
        let result = match self.state {
            TxDummy => {
                self.tx_count = self.tx_count.saturating_add(1);
                if self.tx_count >= 4 {
                    next_state = Some(TxData);
                    self.fill_tx_buffer();
                    trace!("transmitting data bits, tx_buffer = {:#x}", self.tx_buffer);
                }
                0
            }
            TxData => {
                let result = ((self.tx_buffer >> 63) & 1) as u8;
                self.tx_buffer = self.tx_buffer.wrapping_shl(1);
                self.tx_count = self.tx_count.saturating_add(1);
                if self.tx_count >= 64 {
                    self.reset_tx_buffer();
                    self.reset_rx_buffer();
                    next_state = Some(RxInstruction);
                }
                result
            }
            _ => {
                if self.chip_ready {
                    1
                } else {
                    0
                }
            }
        };

        trace!("({:?}) addr={:#x} TX bit {}", self.state, address, result);
        if let Some(next_state) = next_state {
            self.state = next_state;
        }

        result
    }

    pub(crate) fn is_transmitting(&self) -> bool {
        use SpiState::*;
        matches!(self.state, TxData | TxDummy)
    }

    pub(crate) fn reset(&mut self) {
        self.state = SpiState::RxInstruction;
        self.reset_rx_buffer();
        self.reset_tx_buffer();
    }
}

// #[derive(Serialize, Deserialize, Debug, PartialEq, Copy, Clone, Default)]
// struct ChipSizeDetectionState {
//     insn: SpiInstruction,
//     rx_buffer: u64,
//     rx_count: usize,
// }

/// The Eeprom controller is usually mapped to the top 256 bytes of the cartridge memory
/// Eeprom controller can programmed with DMA accesses in 16bit mode
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EepromController {
    pub(crate) chip: RefCell<EepromChip>,
    detect: bool,
}

impl EepromController {
    pub fn new(path: Option<PathBuf>) -> EepromController {
        let mut detect = true;
        let mut eeprom_type = EepromType::Eeprom512;
        let mut usable_path = path.clone();

        if let Some(save_path) = &path
            && let Ok(metadata) = fs::metadata(save_path)
        {
            let human_size = bytesize::ByteSize::b(metadata.len());
            match metadata.len() {
                512 => {
                    eeprom_type = EepromType::Eeprom512;
                    detect = false;
                }
                8192 => {
                    eeprom_type = EepromType::Eeprom8k;
                    detect = false;
                }
                _ => {
                    // Do not resize or overwrite an unknown save file. Keep the
                    // original untouched and use an in-memory EEPROM until the
                    // game identifies its hardware through DMA3.
                    log::error!(
                        "unsupported EEPROM save size {} at {}; preserving file and using temporary in-memory storage",
                        human_size,
                        save_path.display()
                    );
                    usable_path = None;
                }
            }
            if !detect {
                info!(
                    "save file is size {}, assuming eeprom type is {:?}",
                    human_size, eeprom_type
                );
            }
        }

        let mut result = EepromController::new_with_type(usable_path, eeprom_type);
        result.detect = detect;
        result
    }

    pub fn new_with_type(path: Option<PathBuf>, eeprom_type: EepromType) -> EepromController {
        let memory = BackupFile::new(eeprom_type.size(), path);
        EepromController {
            chip: RefCell::new(EepromChip::new(eeprom_type, memory)),
            detect: false,
        }
    }

    pub(crate) fn is_awaiting_size_detection(&self) -> bool {
        self.detect
    }

    pub(crate) fn detach_persistence(&mut self) {
        self.chip.borrow_mut().memory.detach_persistence();
    }

    pub(crate) fn sanitize_for_restore(&mut self) {
        let mut chip = self.chip.borrow_mut();
        let size = match chip.addr_bits {
            EepromAddressBits::Eeprom6bit => EepromType::Eeprom512.size(),
            EepromAddressBits::Eeprom14bit => EepromType::Eeprom8k.size(),
        };
        chip.memory.reset_in_memory(size);

        // Keep the serialized SPI state, RX/TX counters and ready flag intact.
        // A save-state may be captured in the middle of DMA3; the DMA cursor and
        // EEPROM serial protocol must resume at the same bit after restoration.
    }

    pub(crate) fn rebind_persistence_from(
        &mut self,
        active: &Self,
        preserve_decoded_memory: bool,
    ) {
        let active_chip = active.chip.borrow();
        let mut decoded_chip = self.chip.borrow_mut();
        // Keep the decoded address width and pending-detection flag. Legacy
        // states borrow active save bytes, but the next DMA must still resume
        // the size-detection state captured by the machine snapshot.
        decoded_chip
            .memory
            .rebind_persistence_from(&active_chip.memory, preserve_decoded_memory);
    }

    pub(crate) fn save_snapshot(&self) -> Vec<u8> {
        self.chip.borrow().memory.bytes().to_vec()
    }

    pub(crate) fn restore_snapshot(&mut self, snapshot: &[u8]) -> bool {
        self.chip.borrow_mut().memory.restore_snapshot(snapshot)
    }

    pub fn write_half(&mut self, address: u32, value: u16) {
        if self.detect {
            // The serial address width is not known until DMA3 identifies it.
            // Ignore premature accesses rather than letting malformed software
            // state terminate the emulator.
            log::trace!("ignored EEPROM write before chip-size detection");
            return;
        }
        self.chip.borrow_mut().clock_data_in(address, value as u8);
    }

    pub fn read_half(&self, address: u32) -> u16 {
        if self.detect {
            // An undetected EEPROM is idle and ready; DMA3 will establish the
            // correct chip geometry when the first valid command is submitted.
            log::trace!("EEPROM read before chip-size detection returned idle-high");
            return 1;
        }
        let mut chip = self.chip.borrow_mut();
        chip.clock_data_out(address) as u16
    }

    pub fn on_dma3_transfer(&mut self, src: u32, dst: u32, count: usize) {
        use EepromType::*;

        if !self.detect {
            // A completed DMA transaction may leave the serial protocol in a
            // partial state when software aborts or replaces a transfer.
            let mut chip = self.chip.borrow_mut();
            if !chip.is_transmitting() {
                chip.reset();
            }
            return;
        }

        match (src, dst) {
            // DMA to EEPROM: the transfer length identifies the EEPROM address width.
            (_, 0x0d000000..=0x0dffffff) => {
                let eeprom_type = match count {
                    // Read request: 2 command bits + address + stop bit.
                    9 => Eeprom512,
                    17 => Eeprom8k,
                    // Write request: command + address + 64 data bits + stop bit.
                    73 => Eeprom512,
                    81 => Eeprom8k,
                    _ => {
                        log::warn!(
                            "ignored EEPROM DMA with unsupported transfer length {count}; waiting for a valid size-detection transaction"
                        );
                        return;
                    }
                };

                info!("detected eeprom type: {:?}", eeprom_type);
                self.chip.borrow_mut().set_type(eeprom_type);
                self.detect = false;
            }
            // A read before size detection is ambiguous: the serial address width
            // cannot be inferred safely from the readback DMA alone.
            (0x0d000000..=0x0dffffff, _) => {
                log::warn!(
                    "EEPROM read DMA received before chip size was detected; ignoring transaction instead of aborting emulation"
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::EEPROM_BASE_ADDR;
    use super::*;

    use bit::BitIndex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEST_FILE: AtomicUsize = AtomicUsize::new(0);

    fn test_save_path(label: &str) -> PathBuf {
        let id = NEXT_TEST_FILE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "peaceemu-eeprom-{label}-{}-{id}.sav",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        path
    }

    impl EepromController {
        fn consume_dummy_cycles(&self) {
            // ignore the dummy bits
            self.read_half(EEPROM_BASE_ADDR);
            self.read_half(EEPROM_BASE_ADDR);
            self.read_half(EEPROM_BASE_ADDR);
            self.read_half(EEPROM_BASE_ADDR);
        }

        fn rx_data(&self) -> [u8; 8] {
            let mut bytes = [0; 8];
            for byte in &mut bytes.iter_mut() {
                *byte = 0u8;
                for _ in 0..8 {
                    let bit = self.read_half(EEPROM_BASE_ADDR) as u8;
                    *byte = (byte.wrapping_shl(1)) | bit;
                }
            }
            bytes
        }
    }

    fn make_spi_read_request(address: usize) -> Vec<u16> {
        let address = (address & 0x3f) as u16;
        let mut bit_stream = vec![0; 2 + 6 + 1];

        // 2 bits "11" (Read Request)
        bit_stream[0] = 1;
        bit_stream[1] = 1;
        // 6 bits eeprom address
        bit_stream[2] = if address.bit(5) { 1 } else { 0 };
        bit_stream[3] = if address.bit(4) { 1 } else { 0 };
        bit_stream[4] = if address.bit(3) { 1 } else { 0 };
        bit_stream[5] = if address.bit(2) { 1 } else { 0 };
        bit_stream[6] = if address.bit(1) { 1 } else { 0 };
        bit_stream[7] = if address.bit(0) { 1 } else { 0 };
        // 1 stop bit
        bit_stream[8] = 0;

        bit_stream
    }

    fn make_spi_write_request(address: usize, value: [u8; 8]) -> Vec<u16> {
        let address = (address & 0x3f) as u16;
        let mut bit_stream = vec![0; 2 + 6 + 64 + 1];

        // 2 bits "10" (Write Request)
        bit_stream[0] = 1;
        bit_stream[1] = 0;

        // 6 bits eeprom address
        bit_stream[2] = if address.bit(5) { 1 } else { 0 };
        bit_stream[3] = if address.bit(4) { 1 } else { 0 };
        bit_stream[4] = if address.bit(3) { 1 } else { 0 };
        bit_stream[5] = if address.bit(2) { 1 } else { 0 };
        bit_stream[6] = if address.bit(1) { 1 } else { 0 };
        bit_stream[7] = if address.bit(0) { 1 } else { 0 };

        // encode the 64bit value
        for i in 0..8 {
            let mut byte = value[i];
            for j in 0..8 {
                let bit = byte >> 7;
                byte <<= 1;
                bit_stream[8 + i * 8 + j] = bit as u16;
            }
        }

        // 1 stop bit
        bit_stream[2 + 6 + 64] = 0;

        bit_stream
    }

    #[test]
    fn corrupted_eeprom_address_does_not_overflow_or_read_out_of_bounds() {
        let memory = BackupFile::new(EepromType::Eeprom512.size(), None);
        let mut chip = EepromChip::new(EepromType::Eeprom512, memory);
        chip.address = usize::MAX;

        chip.fill_tx_buffer();

        assert_eq!(chip.tx_buffer, u64::MAX);
        assert_eq!(chip.tx_count, 0);
    }

    #[test]
    fn corrupted_eeprom_write_address_is_rejected_without_panicking() {
        let memory = BackupFile::new(EepromType::Eeprom512.size(), None);
        let mut chip = EepromChip::new(EepromType::Eeprom512, memory);
        chip.address = usize::MAX;
        chip.state = SpiState::StopBit(SpiInstruction::Write);
        chip.tx_buffer = u64::from_be_bytes(*b"NO-WRITE");

        chip.clock_data_in(EEPROM_BASE_ADDR, 0);

        assert_eq!(chip.memory.bytes(), &[0xff; 512]);
        assert!(matches!(chip.state, SpiState::RxInstruction));
        assert_eq!(chip.rx_count, 0);
    }

    #[test]
    fn corrupted_eeprom_counters_recover_without_overflowing() {
        let memory = BackupFile::new(EepromType::Eeprom512.size(), None);
        let mut chip = EepromChip::new(EepromType::Eeprom512, memory);
        chip.rx_count = usize::MAX;
        chip.state = SpiState::RxAddress(SpiInstruction::Read);

        chip.clock_data_in(EEPROM_BASE_ADDR, 0);

        assert!(matches!(chip.state, SpiState::StopBit(SpiInstruction::Read)));
    }

    #[test]
    fn invalid_spi_commands_reset_protocol_without_panicking() {
        let memory = BackupFile::new(EepromType::Eeprom512.size(), None);
        let mut chip = EepromChip::new(EepromType::Eeprom512, memory);

        // 00 is not a supported EEPROM instruction.
        chip.clock_data_in(EEPROM_BASE_ADDR, 0);
        chip.clock_data_in(EEPROM_BASE_ADDR, 0);
        assert!(matches!(chip.state, SpiState::RxInstruction));
        assert_eq!(chip.rx_count, 0);
        assert_eq!(chip.rx_buffer, 0);

        // A valid READ command can immediately begin after the invalid one.
        chip.clock_data_in(EEPROM_BASE_ADDR, 1);
        chip.clock_data_in(EEPROM_BASE_ADDR, 1);
        assert!(matches!(
            chip.state,
            SpiState::RxAddress(SpiInstruction::Read)
        ));
    }

    #[test]
    fn unsupported_save_file_size_is_preserved_without_panicking() {
        let path = test_save_path("invalid-size");
        let original = [0x12, 0x34, 0x56, 0x78, 0x9a];
        fs::write(&path, original).unwrap();

        let mut eeprom = EepromController::new(Some(path.clone()));
        eeprom.write_half(EEPROM_BASE_ADDR, 0xffff);
        assert!(eeprom.detect);
        assert_eq!(fs::read(&path).unwrap(), original);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn write_command_with_invalid_stop_bit_does_not_modify_save_memory() {
        let memory = BackupFile::new(EepromType::Eeprom512.size(), None);
        let mut chip = EepromChip::new(EepromType::Eeprom512, memory);
        let payload = *b"NO-WRITE";
        let mut request = make_spi_write_request(2, payload);
        *request.last_mut().unwrap() = 1;

        for bit in request {
            chip.clock_data_in(EEPROM_BASE_ADDR, bit as u8);
        }

        assert_eq!(&chip.memory.bytes()[16..24], &[0xff; 8]);
        assert!(!chip.chip_ready);
        assert!(matches!(chip.state, SpiState::RxInstruction));
    }

    #[test]
    fn read_command_with_invalid_stop_bit_resets_the_serial_protocol() {
        let memory = BackupFile::new(EepromType::Eeprom512.size(), None);
        let mut chip = EepromChip::new(EepromType::Eeprom512, memory);
        let mut request = make_spi_read_request(0);
        *request.last_mut().unwrap() = 1;

        for bit in request {
            chip.clock_data_in(EEPROM_BASE_ADDR, bit as u8);
        }

        assert!(matches!(chip.state, SpiState::RxInstruction));
        assert_eq!(chip.rx_count, 0);
        assert_eq!(chip.rx_buffer, 0);
    }

    #[test]
    fn premature_direct_access_before_size_detection_is_safe() {
        let mut eeprom = EepromController::new(None);
        eeprom.write_half(EEPROM_BASE_ADDR, 0xffff);
        assert_eq!(eeprom.read_half(EEPROM_BASE_ADDR), 1);
        assert!(eeprom.detect);
    }

    #[test]
    fn invalid_size_detection_dma_does_not_panic_or_lock_in_a_wrong_type() {
        let mut eeprom = EepromController::new(None);
        eeprom.on_dma3_transfer(0x0200_0000, 0x0d00_0000, 10);
        assert!(eeprom.detect);
        assert_eq!(eeprom.chip.borrow().memory.bytes().len(), EepromType::Eeprom512.size());
    }

    #[test]
    fn read_dma_before_size_detection_is_ignored_safely() {
        let mut eeprom = EepromController::new(None);
        eeprom.on_dma3_transfer(0x0d00_0000, 0x0200_0000, 68);
        assert!(eeprom.detect);
    }

    #[test]
    fn restore_sanitization_preserves_pending_eeprom_size_detection() {
        let mut undetected = EepromController::new(None);
        assert!(undetected.is_awaiting_size_detection());
        undetected.sanitize_for_restore();
        assert!(
            undetected.is_awaiting_size_detection(),
            "a save state captured before the first valid DMA must still detect 512-byte versus 8-KiB geometry",
        );

        let mut detected = EepromController::new_with_type(None, EepromType::Eeprom8k);
        assert!(!detected.is_awaiting_size_detection());
        detected.chip.borrow_mut().chip_ready = false;
        detected.sanitize_for_restore();
        assert!(!detected.is_awaiting_size_detection());
        assert!(
            !detected.chip.borrow().chip_ready,
            "restore sanitization must preserve the EEPROM's serialized busy/ready state",
        );
    }

    #[test]
    fn restore_sanitization_preserves_in_flight_serial_protocol_state() {
        let mut eeprom = EepromController::new_with_type(None, EepromType::Eeprom8k);
        {
            let mut chip = eeprom.chip.borrow_mut();
            chip.state = SpiState::RxData;
            chip.rx_buffer = 0x1234_5678;
            chip.rx_count = 29;
            chip.tx_buffer = 0x8765_4321;
            chip.tx_count = 11;
            chip.chip_ready = false;
        }

        eeprom.sanitize_for_restore();
        let chip = eeprom.chip.borrow();
        assert!(matches!(chip.state, SpiState::RxData));
        assert_eq!(chip.rx_buffer, 0x1234_5678);
        assert_eq!(chip.rx_count, 29);
        assert_eq!(chip.tx_buffer, 0x8765_4321);
        assert_eq!(chip.tx_count, 11);
        assert!(!chip.chip_ready);
    }

    #[test]
    fn rebinding_snapshot_preserves_saved_pending_detection_and_geometry() {
        let mut active = EepromController::new_with_type(None, EepromType::Eeprom8k);
        active.chip.borrow_mut().memory.write(0, 0x42);
        let mut decoded = EepromController::new(None);

        assert!(decoded.detect);
        assert_eq!(
            decoded.chip.borrow().memory.bytes().len(),
            EepromType::Eeprom512.size(),
        );

        decoded.rebind_persistence_from(&active, true);

        assert!(
            decoded.detect,
            "a snapshot captured before size detection must retain its pending-detection state",
        );
        assert_eq!(
            decoded.chip.borrow().memory.bytes().len(),
            EepromType::Eeprom512.size(),
            "snapshot rebinding must not replace the saved 512-byte geometry with the active 8-KiB geometry",
        );

        let mut legacy_decoded = EepromController::new(None);
        legacy_decoded.rebind_persistence_from(&active, false);
        assert!(
            legacy_decoded.detect,
            "legacy rebinding must not discard the saved pending-detection state",
        );
        assert_eq!(
            legacy_decoded.chip.borrow().memory.bytes().len(),
            EepromType::Eeprom512.size(),
            "legacy rebinding keeps saved geometry while seeding bytes from the active save",
        );
        assert_eq!(legacy_decoded.save_snapshot()[0], 0x42);
    }

    #[test]
    fn corrupted_eeprom_memory_geometry_is_normalized_from_address_width() {
        let mut eeprom = EepromController::new_with_type(None, EepromType::Eeprom8k);
        eeprom.chip.borrow_mut().addr_bits = EepromAddressBits::Eeprom6bit;

        eeprom.sanitize_for_restore();

        assert_eq!(eeprom.chip.borrow().memory.bytes().len(), EepromType::Eeprom512.size());

        let mut eeprom8k = EepromController::new_with_type(None, EepromType::Eeprom512);
        eeprom8k.chip.borrow_mut().addr_bits = EepromAddressBits::Eeprom14bit;
        eeprom8k.sanitize_for_restore();
        assert_eq!(eeprom8k.chip.borrow().memory.bytes().len(), EepromType::Eeprom8k.size());
    }

    #[test]
    fn save_snapshots_preserve_8k_eeprom_geometry_and_reject_mismatches() {
        let mut eeprom = EepromController::new_with_type(None, EepromType::Eeprom8k);
        {
            let mut chip = eeprom.chip.borrow_mut();
            chip.memory.bytes_mut()[0x1ff8..0x2000].copy_from_slice(b"EEPROM8K");
        }

        let snapshot = eeprom.save_snapshot();
        assert_eq!(snapshot.len(), EepromType::Eeprom8k.size());
        {
            let mut chip = eeprom.chip.borrow_mut();
            chip.memory.bytes_mut()[0x1ff8..0x2000].fill(0x00);
        }

        assert!(eeprom.restore_snapshot(&snapshot));
        assert_eq!(
            &eeprom.chip.borrow().memory.bytes()[0x1ff8..0x2000],
            b"EEPROM8K"
        );
        assert!(!eeprom.restore_snapshot(&snapshot[..512]));
        assert_eq!(eeprom.chip.borrow().memory.bytes().len(), EepromType::Eeprom8k.size());
    }

    #[test]
    fn page_programming_is_persisted_to_the_external_save_file() {
        let path = test_save_path("page-programming");
        let payload = *b"EEPROM!!";
        let mut eeprom =
            EepromController::new_with_type(Some(path.clone()), EepromType::Eeprom512);

        for bit in make_spi_write_request(3, payload) {
            eeprom.write_half(EEPROM_BASE_ADDR, bit);
        }

        let persisted = fs::read(&path).unwrap();
        assert_eq!(&persisted[24..32], &payload);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn restoring_eeprom_save_state_snapshot_updates_persistent_storage() {
        let path = test_save_path("snapshot");
        let mut eeprom =
            EepromController::new_with_type(Some(path.clone()), EepromType::Eeprom8k);

        {
            let mut chip = eeprom.chip.borrow_mut();
            chip.memory.bytes_mut()[0x1ff8..0x2000].copy_from_slice(b"SNAPSHOT");
            chip.memory.flush();
        }
        let snapshot = eeprom.save_snapshot();

        {
            let mut chip = eeprom.chip.borrow_mut();
            chip.memory.bytes_mut()[0x1ff8..0x2000].fill(0x00);
            chip.memory.flush();
        }
        assert_eq!(&fs::read(&path).unwrap()[0x1ff8..0x2000], &[0x00; 8]);

        assert!(eeprom.restore_snapshot(&snapshot));
        assert_eq!(
            &eeprom.chip.borrow().memory.bytes()[0x1ff8..0x2000],
            b"SNAPSHOT"
        );
        assert_eq!(&fs::read(&path).unwrap()[0x1ff8..0x2000], b"SNAPSHOT");

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn test_spi_read_write() {
        let mut spi = EepromController::new_with_type(None, EepromType::Eeprom512);
        // Seed the in-memory backing store directly; no filesystem is involved.
        {
            let mut chip = spi.chip.borrow_mut();
            let bytes = chip.memory.bytes_mut();
            bytes[16] = b'T';
            bytes[17] = b'E';
            bytes[18] = b'S';
            bytes[19] = b'T';
            bytes[20] = b'!';
        }

        let expected = "Work.".as_bytes();

        // First, lets test a read request
        let stream = make_spi_read_request(2);
        for half in stream.into_iter() {
            spi.write_half(EEPROM_BASE_ADDR, half);
        }
        spi.consume_dummy_cycles();
        let data = spi.rx_data();

        assert_eq!("TEST!".as_bytes(), &data[0..5]);
        {
            let chip = spi.chip.borrow();
            assert_eq!(SpiState::RxInstruction, chip.state);
            assert_eq!(0, chip.rx_count);
            assert_eq!(0, chip.rx_count);
        }

        // Now, modify the eeprom data with a write request
        let mut bytes: [u8; 8] = [0; 8];
        bytes[0] = expected[0];
        bytes[1] = expected[1];
        bytes[2] = expected[2];
        bytes[3] = expected[3];
        bytes[4] = expected[4];
        let stream = make_spi_write_request(2, bytes);
        for half in stream.into_iter() {
            spi.write_half(EEPROM_BASE_ADDR, half);
        }

        {
            let chip = spi.chip.borrow();
            assert_eq!(expected, &chip.memory.bytes()[0x10..0x15]);
            assert_eq!(SpiState::RxInstruction, chip.state);
            assert_eq!(0, chip.rx_count);
            assert_eq!(0, chip.tx_count);
        }

        // Also lets again read the result
        let stream = make_spi_read_request(2);
        for half in stream.into_iter() {
            spi.write_half(EEPROM_BASE_ADDR, half);
        }
        spi.consume_dummy_cycles();
        let data = spi.rx_data();
        assert_eq!(expected, &data[0..5]);
        {
            let chip = spi.chip.borrow();
            assert_eq!(SpiState::RxInstruction, chip.state);
            assert_eq!(0, chip.rx_count);
            assert_eq!(0, chip.tx_count);
        }
    }
}
