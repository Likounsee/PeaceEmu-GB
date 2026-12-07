/// Struct containing everything
use std::cell::Cell;
use std::rc::Rc;

use bincode;
use serde::{Deserialize, Serialize};

use crate::gdb_support::{DebuggerRequestHandler, gdb_thread::start_gdb_server_thread};

use super::cartridge::Cartridge;
use super::dma::DmaController;
use super::gpu::*;
use super::interrupt::*;
use super::iodev::*;
use super::keypad;
use super::sched::{EventType, GpuEvent, Scheduler, SchedulerConnect, SharedScheduler};
use super::sound::SoundController;
use super::sysbus::{CpuOpenBusLatch, SysBus};
use super::timer::Timers;

use super::sound::interface::DynAudioInterface;

use arm7tdmi::{self, Arm7tdmiCore};
use rustboyadvance_utils::Shared;

pub const CONFIG: bincode::config::Configuration<
    bincode::config::LittleEndian,
    bincode::config::Fixint,
> = bincode::config::legacy();

/// Save states contain fixed-size GBA memory and bounded peripheral state.
/// Reject oversized input before bincode can allocate from attacker-controlled lengths.
pub(crate) const MAX_SAVE_STATE_SIZE: usize = 16 * 1024 * 1024;

pub struct GameBoyAdvance {
    pub cpu: Box<Arm7tdmiCore<SysBus>>,
    pub(crate) sysbus: Shared<SysBus>,
    pub(crate) io_devs: Shared<IoDevices>,
    pub(crate) scheduler: SharedScheduler,
    interrupt_flags: SharedInterruptFlags,
    audio_interface: DynAudioInterface,
    pub(crate) debugger: Option<DebuggerRequestHandler>,
    // Frame timing belongs to each emulated machine, never to process-global state.
    frame_overshoot: usize,
    interruptible_frame_overshoot: usize,
    last_keyinput: u16,
}

#[derive(Serialize, Deserialize)]
struct SaveState {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
    iwram_open_bus: u32,
    dma_bus_values: [u32; 4],
    dma_shared_bus_value: u32,
    dma_start_pc: Option<u32>,
    extended_waitcnt: u32,
    green_swap: bool,
    serial: SerialController,
}

// Exact save-state layout immediately before JOYBUS registers were added.
#[derive(Serialize, Deserialize)]
struct SaveStateV10 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
    iwram_open_bus: u32,
    dma_bus_values: [u32; 4],
    dma_shared_bus_value: u32,
    dma_start_pc: Option<u32>,
    extended_waitcnt: u32,
    green_swap: bool,
    serial: SerialControllerV10,
}

// Exact save-state layout immediately before fractional UART frame timing.
#[derive(Serialize, Deserialize)]
struct SaveStateV11 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
    iwram_open_bus: u32,
    dma_bus_values: [u32; 4],
    dma_shared_bus_value: u32,
    dma_start_pc: Option<u32>,
    extended_waitcnt: u32,
    green_swap: bool,
    serial: SerialControllerV11,
}

// Exact save-state layout before player ID/error status became persistent.
#[derive(Serialize, Deserialize)]
struct SerialControllerV9 {
    data32: u32,
    data8: u8,
    multi_send: u16,
    multi_data: [u16; 4],
    control: u16,
    rcnt: u16,
    transfer_active: bool,
}

#[derive(Serialize, Deserialize)]
struct SaveStateV9 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
    iwram_open_bus: u32,
    dma_bus_values: [u32; 4],
    dma_shared_bus_value: u32,
    dma_start_pc: Option<u32>,
    extended_waitcnt: u32,
    green_swap: bool,
    serial: SerialControllerV9,
}

// Exact save-state layout before the multiplayer receive-slot extension.
#[derive(Serialize, Deserialize)]
struct SerialControllerV8 {
    data32: u32,
    data8: u8,
    multi_send: u16,
    control: u16,
    rcnt: u16,
    transfer_active: bool,
}

#[derive(Serialize, Deserialize)]
struct SaveStateV8 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
    iwram_open_bus: u32,
    dma_bus_values: [u32; 4],
    dma_shared_bus_value: u32,
    dma_start_pc: Option<u32>,
    extended_waitcnt: u32,
    green_swap: bool,
    serial: SerialControllerV8,
}

// Exact pre-serial save-state layout for bincode migration.
#[derive(Serialize, Deserialize)]
struct SaveStateV7 {
    scheduler: Scheduler, io_devs: IoDevices, cartridge: Cartridge,
    ewram: Box<[u8]>, iwram: Box<[u8]>, interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState, backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch, iwram_open_bus: u32,
    dma_bus_values: [u32; 4], dma_shared_bus_value: u32, dma_start_pc: Option<u32>,
    extended_waitcnt: u32, green_swap: bool,
}

#[derive(Serialize, Deserialize)]
struct SaveStateV6 {
    scheduler: Scheduler, io_devs: IoDevices, cartridge: Cartridge,
    ewram: Box<[u8]>, iwram: Box<[u8]>, interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState, backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch, iwram_open_bus: u32,
    dma_bus_values: [u32; 4], dma_shared_bus_value: u32, dma_start_pc: Option<u32>,
}

#[derive(Serialize, Deserialize)]
struct SaveStateV5 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
    dma_bus_values: [u32; 4],
    dma_shared_bus_value: u32,
    dma_start_pc: Option<u32>,
}

#[derive(Serialize, Deserialize)]
struct SaveStateV4 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
    dma_bus_values: [u32; 4],
}

#[derive(Serialize, Deserialize)]
struct SaveStateV3 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
    dma_bus_value: u32,
}

#[derive(Serialize, Deserialize)]
struct SaveStateV2 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_open_bus_latch: CpuOpenBusLatch,
}

#[derive(Serialize, Deserialize)]
struct SaveStateV1 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
    cpu_data_bus_latch: Option<u32>,
}

#[derive(Serialize, Deserialize)]
struct SaveStateV0 {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
    backup_save_snapshot: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
struct LegacySaveState {
    scheduler: Scheduler,
    io_devs: IoDevices,
    cartridge: Cartridge,
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
    interrupt_flags: u16,
    cpu_state: arm7tdmi::SavedCpuState,
}

impl From<SaveStateV10> for SaveState {
    fn from(p: SaveStateV10) -> Self {
        Self {
            scheduler: p.scheduler,
            io_devs: p.io_devs,
            cartridge: p.cartridge,
            ewram: p.ewram,
            iwram: p.iwram,
            interrupt_flags: p.interrupt_flags,
            cpu_state: p.cpu_state,
            backup_save_snapshot: p.backup_save_snapshot,
            cpu_open_bus_latch: p.cpu_open_bus_latch,
            iwram_open_bus: p.iwram_open_bus,
            dma_bus_values: p.dma_bus_values,
            dma_shared_bus_value: p.dma_shared_bus_value,
            dma_start_pc: p.dma_start_pc,
            extended_waitcnt: p.extended_waitcnt,
            green_swap: p.green_swap,
            serial: SerialController::from_v10_state(p.serial),
        }
    }
}

impl From<SaveStateV11> for SaveState {
    fn from(p: SaveStateV11) -> Self {
        Self {
            scheduler: p.scheduler,
            io_devs: p.io_devs,
            cartridge: p.cartridge,
            ewram: p.ewram,
            iwram: p.iwram,
            interrupt_flags: p.interrupt_flags,
            cpu_state: p.cpu_state,
            backup_save_snapshot: p.backup_save_snapshot,
            cpu_open_bus_latch: p.cpu_open_bus_latch,
            iwram_open_bus: p.iwram_open_bus,
            dma_bus_values: p.dma_bus_values,
            dma_shared_bus_value: p.dma_shared_bus_value,
            dma_start_pc: p.dma_start_pc,
            extended_waitcnt: p.extended_waitcnt,
            green_swap: p.green_swap,
            serial: SerialController::from_v11_state(p.serial),
        }
    }
}

impl From<SaveStateV9> for SaveState {
    fn from(p: SaveStateV9) -> Self {
        Self {
            scheduler: p.scheduler,
            io_devs: p.io_devs,
            cartridge: p.cartridge,
            ewram: p.ewram,
            iwram: p.iwram,
            interrupt_flags: p.interrupt_flags,
            cpu_state: p.cpu_state,
            backup_save_snapshot: p.backup_save_snapshot,
            cpu_open_bus_latch: p.cpu_open_bus_latch,
            iwram_open_bus: p.iwram_open_bus,
            dma_bus_values: p.dma_bus_values,
            dma_shared_bus_value: p.dma_shared_bus_value,
            dma_start_pc: p.dma_start_pc,
            extended_waitcnt: p.extended_waitcnt,
            green_swap: p.green_swap,
            serial: SerialController::from_v9_state(
                p.serial.data32,
                p.serial.data8,
                p.serial.multi_send,
                p.serial.multi_data,
                p.serial.control,
                p.serial.rcnt,
                p.serial.transfer_active,
            ),
        }
    }
}

impl From<SaveStateV8> for SaveState {
    fn from(p: SaveStateV8) -> Self {
        Self {
            scheduler: p.scheduler,
            io_devs: p.io_devs,
            cartridge: p.cartridge,
            ewram: p.ewram,
            iwram: p.iwram,
            interrupt_flags: p.interrupt_flags,
            cpu_state: p.cpu_state,
            backup_save_snapshot: p.backup_save_snapshot,
            cpu_open_bus_latch: p.cpu_open_bus_latch,
            iwram_open_bus: p.iwram_open_bus,
            dma_bus_values: p.dma_bus_values,
            dma_shared_bus_value: p.dma_shared_bus_value,
            dma_start_pc: p.dma_start_pc,
            extended_waitcnt: p.extended_waitcnt,
            green_swap: p.green_swap,
            serial: SerialController::from_legacy_state(
                p.serial.data32,
                p.serial.data8,
                p.serial.multi_send,
                p.serial.control,
                p.serial.rcnt,
                p.serial.transfer_active,
            ),
        }
    }
}

impl From<SaveStateV7> for SaveState {
    fn from(p: SaveStateV7) -> Self {
        Self { scheduler:p.scheduler, io_devs:p.io_devs, cartridge:p.cartridge, ewram:p.ewram,
            iwram:p.iwram, interrupt_flags:p.interrupt_flags, cpu_state:p.cpu_state,
            backup_save_snapshot:p.backup_save_snapshot, cpu_open_bus_latch:p.cpu_open_bus_latch,
            iwram_open_bus:p.iwram_open_bus, dma_bus_values:p.dma_bus_values,
            dma_shared_bus_value:p.dma_shared_bus_value, dma_start_pc:p.dma_start_pc,
            extended_waitcnt:p.extended_waitcnt, green_swap:p.green_swap,
            serial: SerialController::default() }
    }
}

impl From<SaveStateV6> for SaveState {
    fn from(p: SaveStateV6) -> Self {
        Self { scheduler:p.scheduler, io_devs:p.io_devs, cartridge:p.cartridge, ewram:p.ewram,
            iwram:p.iwram, interrupt_flags:p.interrupt_flags, cpu_state:p.cpu_state,
            backup_save_snapshot:p.backup_save_snapshot, cpu_open_bus_latch:p.cpu_open_bus_latch,
            iwram_open_bus:p.iwram_open_bus, dma_bus_values:p.dma_bus_values,
            dma_shared_bus_value:p.dma_shared_bus_value, dma_start_pc:p.dma_start_pc,
            extended_waitcnt:0x0d00_0020, green_swap:false,
            serial: SerialController::default(), }
    }
}

impl From<SaveStateV5> for SaveState {
    fn from(previous: SaveStateV5) -> Self {
        Self {
            scheduler: previous.scheduler,
            io_devs: previous.io_devs,
            cartridge: previous.cartridge,
            ewram: previous.ewram,
            iwram: previous.iwram,
            interrupt_flags: previous.interrupt_flags,
            cpu_state: previous.cpu_state,
            backup_save_snapshot: previous.backup_save_snapshot,
            cpu_open_bus_latch: previous.cpu_open_bus_latch,
            iwram_open_bus: 0,
            dma_bus_values: previous.dma_bus_values,
            dma_shared_bus_value: previous.dma_shared_bus_value,
            dma_start_pc: previous.dma_start_pc,
            extended_waitcnt: 0x0d00_0020,
            green_swap: false,
            serial: SerialController::default(),
        }
    }
}

impl From<SaveStateV4> for SaveState {
    fn from(previous: SaveStateV4) -> Self {
        Self {
            scheduler: previous.scheduler,
            io_devs: previous.io_devs,
            cartridge: previous.cartridge,
            ewram: previous.ewram,
            iwram: previous.iwram,
            interrupt_flags: previous.interrupt_flags,
            cpu_state: previous.cpu_state,
            backup_save_snapshot: previous.backup_save_snapshot,
            cpu_open_bus_latch: previous.cpu_open_bus_latch,
            iwram_open_bus: 0,
            dma_bus_values: previous.dma_bus_values,
            dma_shared_bus_value: 0,
            dma_start_pc: None,
            extended_waitcnt: 0x0d00_0020,
            green_swap: false,
            serial: SerialController::default(),
        }
    }
}

impl From<SaveStateV3> for SaveState {
    fn from(previous: SaveStateV3) -> Self {
        Self {
            scheduler: previous.scheduler,
            io_devs: previous.io_devs,
            cartridge: previous.cartridge,
            ewram: previous.ewram,
            iwram: previous.iwram,
            interrupt_flags: previous.interrupt_flags,
            cpu_state: previous.cpu_state,
            backup_save_snapshot: previous.backup_save_snapshot,
            cpu_open_bus_latch: previous.cpu_open_bus_latch,
            iwram_open_bus: 0,
            // The previous format had one shared latch. Replicate it so old
            // save states retain their observable behavior on every channel.
            dma_bus_values: [previous.dma_bus_value; 4],
            dma_shared_bus_value: 0,
            dma_start_pc: None,
            extended_waitcnt: 0x0d00_0020,
            green_swap: false,
            serial: SerialController::default(),
        }
    }
}

impl From<SaveStateV2> for SaveState {
    fn from(previous: SaveStateV2) -> Self {
        Self {
            scheduler: previous.scheduler,
            io_devs: previous.io_devs,
            cartridge: previous.cartridge,
            ewram: previous.ewram,
            iwram: previous.iwram,
            interrupt_flags: previous.interrupt_flags,
            cpu_state: previous.cpu_state,
            backup_save_snapshot: previous.backup_save_snapshot,
            cpu_open_bus_latch: previous.cpu_open_bus_latch,
            iwram_open_bus: 0,
            dma_bus_values: [0; 4],
            dma_shared_bus_value: 0,
            dma_start_pc: None,
            extended_waitcnt: 0x0d00_0020,
            green_swap: false,
            serial: SerialController::default(),
        }
    }
}

impl From<SaveStateV1> for SaveState {
    fn from(previous: SaveStateV1) -> Self {
        Self {
            scheduler: previous.scheduler,
            io_devs: previous.io_devs,
            cartridge: previous.cartridge,
            ewram: previous.ewram,
            iwram: previous.iwram,
            interrupt_flags: previous.interrupt_flags,
            cpu_state: previous.cpu_state,
            backup_save_snapshot: previous.backup_save_snapshot,
            cpu_open_bus_latch: CpuOpenBusLatch::from_word(previous.cpu_data_bus_latch),
            iwram_open_bus: 0,
            dma_bus_values: [0; 4],
            dma_shared_bus_value: 0,
            dma_start_pc: None,
            extended_waitcnt: 0x0d00_0020,
            green_swap: false,
            serial: SerialController::default(),
        }
    }
}

impl From<SaveStateV0> for SaveState {
    fn from(previous: SaveStateV0) -> Self {
        Self {
            scheduler: previous.scheduler,
            io_devs: previous.io_devs,
            cartridge: previous.cartridge,
            ewram: previous.ewram,
            iwram: previous.iwram,
            interrupt_flags: previous.interrupt_flags,
            cpu_state: previous.cpu_state,
            backup_save_snapshot: previous.backup_save_snapshot,
            cpu_open_bus_latch: CpuOpenBusLatch::default(),
            iwram_open_bus: 0,
            dma_bus_values: [0; 4],
            dma_shared_bus_value: 0,
            dma_start_pc: None,
            extended_waitcnt: 0x0d00_0020,
            green_swap: false,
            serial: SerialController::default(),
        }
    }
}

impl From<LegacySaveState> for SaveState {
    fn from(legacy: LegacySaveState) -> Self {
        Self {
            scheduler: legacy.scheduler,
            io_devs: legacy.io_devs,
            cartridge: legacy.cartridge,
            ewram: legacy.ewram,
            iwram: legacy.iwram,
            interrupt_flags: legacy.interrupt_flags,
            cpu_state: legacy.cpu_state,
            backup_save_snapshot: None,
            cpu_open_bus_latch: CpuOpenBusLatch::default(),
            iwram_open_bus: 0,
            dma_bus_values: [0; 4],
            dma_shared_bus_value: 0,
            dma_start_pc: None,
            extended_waitcnt: 0x0d00_0020,
            green_swap: false,
            serial: SerialController::default(),
        }
    }
}

fn decode_save_state(
    bytes: &[u8],
) -> Result<Box<SaveState>, bincode::error::DecodeError> {
    if bytes.len() > MAX_SAVE_STATE_SIZE {
        return Err(bincode::error::DecodeError::Other(
            "save state exceeds the maximum supported size",
        ));
    }

    let decode_config = CONFIG.with_limit::<MAX_SAVE_STATE_SIZE>();

    macro_rules! decode_previous {
        ($previous:ty) => {
            match bincode::serde::borrow_decode_from_slice::<Box<$previous>, _>(
                bytes,
                decode_config,
            ) {
                Ok((previous, consumed)) if consumed == bytes.len() => {
                    return Ok(Box::new((*previous).into()));
                }
                Ok(_) => {
                    return Err(bincode::error::DecodeError::Other(
                        "trailing bytes in save state",
                    ));
                }
                Err(_) => {}
            }
        };
    }

    match bincode::serde::borrow_decode_from_slice::<Box<SaveState>, _>(bytes, decode_config) {
        Ok((decoded, consumed)) if consumed == bytes.len() => Ok(decoded),
        Ok(_) => Err(bincode::error::DecodeError::Other(
            "trailing bytes in save state",
        )),
        Err(current_error) => {
            decode_previous!(SaveStateV11);
            decode_previous!(SaveStateV10);
            decode_previous!(SaveStateV9);
            decode_previous!(SaveStateV8);
            decode_previous!(SaveStateV7);
            decode_previous!(SaveStateV6);
            decode_previous!(SaveStateV5);
            decode_previous!(SaveStateV4);
            decode_previous!(SaveStateV3);
            decode_previous!(SaveStateV2);
            decode_previous!(SaveStateV1);
            decode_previous!(SaveStateV0);
            decode_previous!(LegacySaveState);
            Err(current_error)
        }
    }
}
#[derive(Debug, PartialEq)]
enum BusMaster {
    Dma,
    Cpu,
}

/// Checks if the bios provided is the real one
fn check_real_bios(bios: &[u8]) -> bool {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(bios);
    let digest = hasher.finalize();

    let expected_hash = hex!("fd2547724b505f487e6dcb29ec2ecff3af35a841a77ab2e85fd87350abd36570");

    digest.as_slice() == &expected_hash[..]
}

impl GameBoyAdvance {
    pub fn new(
        bios_rom: Box<[u8]>,
        gamepak: Cartridge,
        audio_interface: DynAudioInterface,
    ) -> GameBoyAdvance {
        // Warn the user if the bios is not the real one
        match check_real_bios(&bios_rom) {
            true => info!("Verified bios rom"),
            false => warn!("This is not the real bios rom, some games may not be compatible"),
        };

        let interrupt_flags = Rc::new(Cell::new(IrqBitmask(0)));
        let mut scheduler = Scheduler::new_shared();

        let intc = InterruptController::new(interrupt_flags.clone());
        let gpu = Box::new(Gpu::new(&mut scheduler, interrupt_flags.clone()));
        let dmac = DmaController::new(interrupt_flags.clone());
        let timers = Timers::new(interrupt_flags.clone());
        let sound_controller = Box::new(SoundController::new(
            &mut scheduler,
            audio_interface.get_sample_rate() as f32,
        ));
        let io_devs = Shared::new(IoDevices::new(
            intc,
            gpu,
            dmac,
            timers,
            sound_controller,
            scheduler.clone(),
        ));
        let sysbus = Shared::new(SysBus::new(
            scheduler.clone(),
            io_devs.clone(),
            bios_rom,
            gamepak,
        ));

        let cpu = Box::new(Arm7tdmiCore::new(sysbus.clone()));

        let mut gba = GameBoyAdvance {
            cpu,
            sysbus,
            io_devs,
            audio_interface,
            scheduler,
            interrupt_flags,
            debugger: None,
            frame_overshoot: 0,
            interruptible_frame_overshoot: 0,
            last_keyinput: keypad::KEYINPUT_ALL_RELEASED,
        };

        gba.sysbus.init(gba.cpu.weak_ptr());

        gba
    }

    pub fn from_saved_state(
        savestate: &[u8],
        bios: Box<[u8]>,
        rom: Box<[u8]>,
        audio_interface: DynAudioInterface,
    ) -> Result<GameBoyAdvance, bincode::error::DecodeError> {
        let mut decoded = decode_save_state(savestate)?;
        decoded.cartridge.sanitize_backup_state();
        let rom_header = crate::cartridge::header::parse(&rom).map_err(|error| {
            log::error!("could not parse ROM while restoring save state: {error}");
            bincode::error::DecodeError::Other("save state ROM could not be parsed")
        })?;
        if decoded.cartridge.header.game_code != rom_header.game_code {
            return Err(bincode::error::DecodeError::Other(
                "save state belongs to a different GBA cartridge",
            ));
        }
        decoded.io_devs.extended_waitcnt = decoded.extended_waitcnt;
        decoded.io_devs.gpu.green_swap = decoded.green_swap;
        decoded.io_devs.serial = decoded.serial;
        let cpu_open_bus_latch = decoded.cpu_open_bus_latch;
        let iwram_open_bus = decoded.iwram_open_bus;
        let dma_bus_values = decoded.dma_bus_values;
        let dma_shared_bus_value = decoded.dma_shared_bus_value;
        let dma_start_pc = decoded.dma_start_pc;

        let interrupts = Rc::new(Cell::new(IrqBitmask(decoded.interrupt_flags)));
        let scheduler = decoded.scheduler.make_shared();
        let mut io_devs = Shared::new(decoded.io_devs);
        let mut cartridge = decoded.cartridge;
        // This constructor has no persistent host save path. Deserialization
        // already created bounded in-memory backup storage and discarded the
        // serialized path, so restoring the snapshot cannot touch the filesystem.
        if !cartridge.restore_backup_save_snapshot(decoded.backup_save_snapshot) {
            return Err(bincode::error::DecodeError::Other(
                "save state cartridge backup snapshot is incompatible",
            ));
        }
        cartridge.set_rom_bytes(rom);
        io_devs.connect_irq(interrupts.clone());
        io_devs.connect_scheduler(scheduler.clone());
        let mut sysbus = Shared::new(SysBus::new_with_memories(
            scheduler.clone(),
            io_devs.clone(),
            cartridge,
            bios,
            decoded.ewram,
            decoded.iwram,
        ));
        sysbus.set_cpu_open_bus_latch(cpu_open_bus_latch);
        sysbus.set_iwram_open_bus_value(iwram_open_bus);
        sysbus.set_dma_bus_values(dma_bus_values);
        sysbus.set_dma_open_bus_state(dma_shared_bus_value, dma_start_pc);
        let mut arm7tdmi = Box::new(Arm7tdmiCore::from_saved_state(
            sysbus.clone(),
            decoded.cpu_state,
        ));

        sysbus.init(arm7tdmi.weak_ptr());
        let last_keyinput = io_devs.keyinput & 0x03ff;

        Ok(GameBoyAdvance {
            cpu: arm7tdmi,
            sysbus,
            io_devs,
            interrupt_flags: interrupts,
            audio_interface,
            scheduler,
            debugger: None,
            frame_overshoot: 0,
            interruptible_frame_overshoot: 0,
            last_keyinput,
        })
    }

    pub fn save_state(&self) -> Result<Vec<u8>, bincode::error::EncodeError> {
        let s = SaveState {
            cpu_state: self.cpu.save_state(),
            io_devs: self.io_devs.clone_inner(),
            cartridge: self.sysbus.cartridge.thin_copy(),
            iwram: Box::from(self.sysbus.get_iwram()),
            ewram: Box::from(self.sysbus.get_ewram()),
            interrupt_flags: self.interrupt_flags.get().value(),
            scheduler: self.scheduler.clone_inner(),
            backup_save_snapshot: self.sysbus.cartridge.backup_save_snapshot(),
            cpu_open_bus_latch: self.sysbus.cpu_open_bus_latch(),
            iwram_open_bus: self.sysbus.iwram_open_bus_value(),
            dma_bus_values: self.sysbus.dma_bus_values(),
            dma_shared_bus_value: self.sysbus.dma_shared_bus_value(),
            dma_start_pc: self.sysbus.dma_start_pc(),
            extended_waitcnt: self.io_devs.extended_waitcnt,
            green_swap: self.io_devs.gpu.green_swap,
            serial: self.io_devs.serial.snapshot(),
        };

        let bytes = bincode::serde::encode_to_vec(&s, CONFIG)?;
        if bytes.len() > MAX_SAVE_STATE_SIZE {
            return Err(bincode::error::EncodeError::Other(
                "save state exceeds the maximum supported size",
            ));
        }
        Ok(bytes)
    }

    pub fn restore_state(&mut self, bytes: &[u8]) -> Result<(), bincode::error::DecodeError> {
        let mut decoded = decode_save_state(bytes)?;
        decoded.cartridge.sanitize_backup_state();
        if decoded.cartridge.header.game_code != self.sysbus.cartridge.header.game_code {
            return Err(bincode::error::DecodeError::Other(
                "save state belongs to a different GBA cartridge",
            ));
        }
        if !decoded
            .cartridge
            .backup
            .matches_type(&self.sysbus.cartridge.backup)
        {
            return Err(bincode::error::DecodeError::Other(
                "save state backup media does not match the active cartridge",
            ));
        }
        decoded.io_devs.extended_waitcnt = decoded.extended_waitcnt;
        decoded.io_devs.gpu.green_swap = decoded.green_swap;
        decoded.io_devs.serial = decoded.serial;
        let cpu_open_bus_latch = decoded.cpu_open_bus_latch;
        let iwram_open_bus = decoded.iwram_open_bus;
        let dma_bus_values = decoded.dma_bus_values;
        let dma_shared_bus_value = decoded.dma_shared_bus_value;
        let dma_start_pc = decoded.dma_start_pc;

        let mut cartridge = decoded.cartridge;
        // A modern snapshot owns its saved backup geometry and bytes. Legacy
        // states without a snapshot keep the active cartridge's current save.
        let preserve_decoded_memory = decoded.backup_save_snapshot.is_some();
        // Never trust the serialized path: restore through the active game's
        // already-open save handle and preserve its configured persistence target.
        cartridge.rebind_backup_persistence_from(
            &self.sysbus.cartridge,
            preserve_decoded_memory,
        );
        // Debug symbols are host metadata, not serialized machine state.
        cartridge.restore_debug_symbols_from(&self.sysbus.cartridge);
        if !cartridge.restore_backup_save_snapshot(decoded.backup_save_snapshot) {
            return Err(bincode::error::DecodeError::Other(
                "save state cartridge backup snapshot is incompatible",
            ));
        }
        self.cpu.restore_state(decoded.cpu_state);
        // The serialized format does not yet carry host frame-phase bookkeeping.
        // Reset it rather than leaking timing from the state that was just replaced.
        self.frame_overshoot = 0;
        self.interruptible_frame_overshoot = 0;
        self.scheduler = Scheduler::make_shared(decoded.scheduler);
        self.interrupt_flags = Rc::new(Cell::new(IrqBitmask(decoded.interrupt_flags)));
        self.io_devs = Shared::new(decoded.io_devs);
        self.last_keyinput = self.io_devs.keyinput & 0x03ff;
        // Restore memory state
        self.cpu.set_memory_interface(self.sysbus.clone());
        self.sysbus.set_iwram(decoded.iwram);
        self.sysbus.set_ewram(decoded.ewram);
        self.sysbus.set_cpu_open_bus_latch(cpu_open_bus_latch);
        self.sysbus.set_iwram_open_bus_value(iwram_open_bus);
        self.sysbus.set_dma_bus_values(dma_bus_values);
        self.sysbus.set_dma_open_bus_state(dma_shared_bus_value, dma_start_pc);
        // Redistribute shared pointers
        self.io_devs.connect_irq(self.interrupt_flags.clone());
        self.sysbus.connect_scheduler(self.scheduler.clone());
        self.sysbus.set_io_devices(self.io_devs.clone());
        self.sysbus.cartridge.update_from(cartridge);
        self.sysbus.init(self.cpu.weak_ptr());
        self.sysbus.on_extended_waitcnt_written(self.io_devs.extended_waitcnt);

        Ok(())
    }

    /// Drive the external SIO GPIO input pins (SC, SD, SI, SO).
    /// The bit order is RCNT bits 0 through 3.
    pub fn set_serial_gpio_inputs(&mut self, input_levels: u8) {
        self.io_devs.set_serial_gpio_inputs(input_levels);
    }

    /// Read GPIO output-enable and output-high masks for SC, SD, SI and SO.
    /// Returns None unless RCNT currently selects GPIO mode.
    pub fn serial_gpio_output_state(&self) -> Option<(u8, u8)> {
        self.io_devs.serial_gpio_output_state()
    }

    /// Drive the active-low UART CTS input. `ready` is true while CTS is asserted.
    pub fn set_uart_cts_ready(&mut self, ready: bool) {
        self.io_devs.serial.set_uart_cts_ready(ready);
    }

    /// Current UART baud rate when UART mode is selected.
    pub fn uart_baud_rate(&self) -> Option<u32> { self.io_devs.serial.uart_baud_rate() }

    /// UART frame width (7 or 8 data bits) when UART mode is selected.
    pub fn uart_data_bits(&self) -> Option<u8> { self.io_devs.serial.uart_data_bits() }

    /// UART parity configuration: None outside UART mode, Some(None) for no
    /// parity, Some(Some(false)) for even, and Some(Some(true)) for odd.
    pub fn uart_parity(&self) -> Option<Option<bool>> { self.io_devs.serial.uart_parity() }

    /// Take one pending UART byte for the host-side serial line adapter.
    /// The adapter is responsible for clocking the frame at the configured baud rate.
    pub fn take_uart_transmit_byte(&mut self) -> Option<u8> {
        let byte = self.io_devs.serial.uart_take_transmit_byte();
        if byte.is_some() && self.io_devs.serial.uart_tx_fifo_empty_interrupt() {
            signal_irq(&self.io_devs.intc.interrupt_flags, Interrupt::SerialCommunication);
        }
        byte
    }

    /// Notify the emulated UART that a byte has finished transmitting.
    /// Returns true when the UART interrupt condition is asserted.
    ///
    /// This compatibility method cannot distinguish delayed callbacks from a
    /// previous frame. New adapters should use the generation-aware method.
    pub fn complete_uart_transmit_byte(&mut self) -> bool {
        // Ignore duplicate or stale adapter callbacks while the transmitter is
        // idle. In particular, do not cancel the scheduled fallback event for
        // a future frame when there is nothing to complete.
        if !self.io_devs.serial.uart_transmit_in_flight() {
            return false;
        }
        // A host adapter may finish clocking the line before the core deadline.
        // Remove the scheduled fallback so the same byte cannot complete twice.
        self.scheduler.cancel_pending(EventType::UartTransmitComplete);
        let request_irq = self.io_devs.serial.uart_transmit_completed();
        if request_irq { signal_irq(&self.io_devs.intc.interrupt_flags, Interrupt::SerialCommunication); }
        request_irq
    }

    /// Exact UART bit period as a rational number of GBA CPU cycles.
    /// Consumers should accumulate the numerator/denominator rather than
    /// rounding each bit independently (the supported baud rates do not all
    /// divide the 16,777,216 Hz CPU clock evenly).
    pub fn uart_bit_period_cpu_cycles(&self) -> Option<(u32, u32)> {
        Some((crate::iodev::GBA_CPU_CLOCK_HZ, self.uart_baud_rate()?))
    }

    /// Complete a UART frame only when the callback belongs to the active transmission.
    pub fn complete_uart_transmit_byte_for_generation(&mut self, generation: u64) -> bool {
        if self.io_devs.serial.uart_transmit_generation() != Some(generation) { return false; }
        self.complete_uart_transmit_byte()
    }

    /// Take a UART frame with a runtime token that the adapter must return on completion.
    pub fn take_uart_transmit_frame_with_generation(&mut self) -> Option<(UartFrame, u64)> {
        let frame = self.take_uart_transmit_frame()?;
        let generation = self.io_devs.serial.uart_transmit_generation()?;
        Some((frame, generation))
    }
    /// Take a UART byte as a fully framed, LSB-first electrical bit sequence.
    /// The core schedules the transmitter's completion at the exact rational
    /// frame duration. A host line adapter may still clock the returned bits
    /// itself and call `complete_uart_transmit_byte` when it reaches the stop bit.
    pub fn take_uart_transmit_frame(&mut self) -> Option<UartFrame> {
        let data_bits = self.uart_data_bits()?;
        let parity = self.uart_parity()?;
        let byte = self.take_uart_transmit_byte()?;
        let frame = match UartFrame::encode(byte, data_bits, parity) {
            Some(frame) => frame,
            None => {
                self.complete_uart_transmit_byte();
                return None;
            }
        };

        // Carry the fractional CPU-cycle remainder across frames at the
        // same baud rate, matching the host adapter's UartBitClock.
        let frame_cycles = self.io_devs.serial
            .uart_next_frame_cycles(frame.bit_count() as u32)?;
        self.scheduler.cancel_pending(EventType::UartTransmitComplete);
        self.scheduler.schedule((EventType::UartTransmitComplete, frame_cycles as usize));
        Some(frame)
    }

    /// Decode a sampled UART line frame and deliver its byte to the RX FIFO.
    /// Returns the serial IRQ condition; malformed frames are reported without
    /// injecting a byte into the receive FIFO.
    pub fn receive_uart_frame(&mut self, bits: &[bool]) -> Result<bool, UartFrameError> {
        let data_bits = self.uart_data_bits().ok_or(UartFrameError::InvalidDataWidth)?;
        let parity = self.uart_parity().flatten();
        let byte = match UartFrame::decode(bits, data_bits, parity) {
            Ok(byte) => byte,
            Err(error) => {
                if matches!(
                    error,
                    UartFrameError::StartBitHigh
                        | UartFrameError::ParityMismatch
                        | UartFrameError::StopBitLow
                ) {
                    // A physically malformed frame sets the UART error flag
                    // and follows the normal serial IRQ path, but never
                    // places a byte in the receive register/FIFO.
                    self.receive_uart_byte(0, true);
                }
                return Err(error);
            }
        };
        Ok(self.receive_uart_byte(byte, false))
    }

    /// Complete a normal 8-bit or 32-bit transfer driven by an external clock.
    /// The link adapter calls this after receiving the full transfer.
    pub fn complete_external_serial_transfer(&mut self, received_data: u32) -> bool {
        let Some(request_irq) = self.io_devs.serial.complete_external_transfer(received_data) else {
            return false;
        };
        if request_irq {
            signal_irq(&self.io_devs.intc.interrupt_flags, Interrupt::SerialCommunication);
        }
        true
    }

    /// Deliver one received UART byte after the host adapter has sampled and
    /// decoded its frame. frame_error represents parity or framing failure.
    /// Returns true when this receive/error event requests the serial IRQ.
    pub fn receive_uart_byte(&mut self, value: u8, frame_error: bool) -> bool {
        let request_irq = self.io_devs.serial.uart_receive_byte(value, frame_error);
        if request_irq { signal_irq(&self.io_devs.intc.interrupt_flags, Interrupt::SerialCommunication); }
        request_irq
    }

    /// Drive multiplayer link status from a host-side cable/link adapter.
    /// SI low marks this console as the parent; SD high means every connected
    /// console is ready. Pass no player ID until the first transfer completes.
    pub fn set_multiplayer_link_status(
        &mut self,
        si_terminal: bool,
        sd_terminal: bool,
        player_id: Option<u8>,
    ) {
        self.io_devs
            .serial
            .set_multiplayer_link_status(si_terminal, sd_terminal, player_id);
    }

    /// Read the local multiplayer send word for a host-side link adapter.
    pub fn multiplayer_send_data(&self) -> Option<u16> {
        self.io_devs.serial.multiplayer_send_data()
    }

    /// Whether this console is waiting for its multiplayer transfer to finish.
    pub fn multiplayer_transfer_active(&self) -> bool {
        self.io_devs.serial.multiplayer_transfer_active()
    }

    /// Mark this console's multiplayer slave endpoint busy when the host link
    /// adapter observes a parent starting a transfer.
    pub fn begin_multiplayer_transfer_from_link(&mut self) -> bool {
        self.io_devs.serial.begin_multiplayer_transfer_from_link()
    }

    /// Deliver the synchronized receive words from the host-side link adapter.
    /// Returns false if no multiplayer transfer is currently awaiting completion.
    pub fn complete_multiplayer_transfer(
        &mut self,
        received_data: [u16; 4],
        player_id: u8,
        error: bool,
    ) -> bool {
        let Some(request_irq) = self.io_devs.serial.complete_multiplayer_transfer(
            received_data,
            player_id,
            error,
        ) else {
            return false;
        };

        if request_irq {
            signal_irq(
                &self.io_devs.intc.interrupt_flags,
                Interrupt::SerialCommunication,
            );
        }
        true
    }



    /// Execute a complete command from an external GameCube/JOYBUS host.
    /// The caller is responsible for serial line timing and MSB-first framing.
    /// Returns only the response bytes defined by the selected JOYBUS command.
    pub fn joybus_execute_host_command(&mut self, command: u8, payload: [u8; 4]) -> Option<Vec<u8>> {
        let (response, len, request_irq) = self.io_devs.joybus_execute_host_command(command, payload)?;
        if request_irq {
            signal_irq(&self.io_devs.intc.interrupt_flags, Interrupt::SerialCommunication);
        }
        Some(response[..len].to_vec())
    }

    pub fn get_game_title(&self) -> String {
        self.sysbus.cartridge.header.game_title.clone()
    }

    pub fn get_game_code(&self) -> String {
        self.sysbus.cartridge.header.game_code.clone()
    }

    #[inline]
    pub fn get_key_state(&mut self) -> &u16 {
        &self.sysbus.io.keyinput
    }

    #[inline]
    pub fn get_key_state_mut(&mut self) -> &mut u16 {
        &mut self.sysbus.io.keyinput
    }

    /// Advance the emulation for one frame worth of time
    pub fn frame(&mut self) {
        let cycle_budget = frame_cycle_budget(self.frame_overshoot);
        let cycles_ran = self.run::<false>(cycle_budget);
        self.frame_overshoot = frame_cycle_overshoot(cycles_ran);
    }

    /// like frame() but stop if a breakpoint is reached
    fn frame_interruptible(&mut self) {
        let cycle_budget = frame_cycle_budget(self.interruptible_frame_overshoot);
        let cycles_ran = self.run::<true>(cycle_budget);
        self.interruptible_frame_overshoot = frame_cycle_overshoot(cycles_ran);
    }

    pub fn start_gdbserver(&mut self, port: u16) {
        if self.is_debugger_attached() {
            warn!("debugger already attached!");
        } else {
            match start_gdb_server_thread(self, port) {
                Ok(debugger) => {
                    info!("attached to the debugger, have fun!");
                    self.debugger = Some(debugger)
                }
                Err(e) => {
                    error!("failed to start the debugger: {:?}", e);
                }
            }
        }
    }

    #[inline]
    pub fn is_debugger_attached(&self) -> bool {
        self.debugger.is_some()
    }

    /// Recv & handle messages from the debugger, and return if we are stopped or not
    pub fn debugger_run(&mut self) {
        let debugger = self.debugger.take().expect("debugger should be None here");
        self.debugger = debugger.handle_incoming_requests(self);
        self.frame_interruptible();
    }

    #[cfg(feature = "debugger")]
    pub fn step_debugger(&mut self) -> Option<u32> {
        self.single_step();
        self.check_breakpoint()
    }

    /// Sample the host-updated KEYINPUT register while the debugger is active.
    /// This keeps keypad IRQ edge detection responsive between CPU run slices;
    /// the next run slice will not raise a duplicate IRQ for the same press.
    #[cfg(feature = "debugger")]
    pub fn key_poll(&mut self) {
        self.check_keypad_irq();
    }

    #[inline]
    fn dma_step(&mut self) {
        let Some(transfer) = self.io_devs.dmac.begin_work(&mut self.sysbus) else {
            return;
        };

        // A DMA unit consists of two bus transactions. Dispatch hardware events
        // that became due during the source read before the destination write
        // checks phase-sensitive devices such as VRAM, palette RAM and OAM.
        self.handle_events_before_dma_write();
        self.io_devs.dmac.finish_work(&mut self.sysbus, transfer);
    }

    #[inline]
    fn cpu_interrupt(&mut self) {
        self.cpu.irq();
        self.io_devs.haltcnt = HaltState::Running; // Clear out from low power mode
    }

    #[inline]
    fn cpu_step(&mut self) {
        if self.io_devs.intc.irq_pending() {
            self.cpu_interrupt();
        }
        self.cpu.step();
    }

    #[inline]
    fn get_bus_master(&mut self) -> Option<BusMaster> {
        if matches!(self.io_devs.haltcnt, HaltState::Stop(_)) {
            return None;
        }
        match (self.io_devs.dmac.is_active(), self.io_devs.haltcnt) {
            (true, _) => Some(BusMaster::Dma),
            (false, HaltState::Running) => Some(BusMaster::Cpu),
            (false, HaltState::Halt | HaltState::Stop(_)) => None,
        }
    }

    /// Raise the normal keypad IRQ when a KEYCNT condition transitions from
    /// false to true. The register is active-low just like KEYINPUT.
    fn check_keypad_irq(&mut self) {
        let current_keyinput = self.io_devs.keyinput & 0x03ff;
        let keycnt = self.io_devs.keycnt;
        let interrupt_enabled =
            self.io_devs.intc.interrupt_enable.0 & (1 << Interrupt::Keypad as u16) != 0;

        let previous_keyinput = self.last_keyinput;
        self.last_keyinput = current_keyinput;
        if keypad::irq_triggered(previous_keyinput, current_keyinput, keycnt, interrupt_enabled) {
            signal_irq(&self.io_devs.intc.interrupt_flags, Interrupt::Keypad);
        }
    }

    /// Check whether a new KEYCNT condition cancels STOP mode. The system
    /// scheduler is deliberately left untouched while STOP is active, so LCD,
    /// timers, DMA and audio clocks remain frozen.
    fn check_stop_wakeup(&mut self, previous_keyinput: u16) -> bool {
        let current_keyinput = self.io_devs.keyinput & 0x03ff;
        let keycnt = self.io_devs.keycnt;
        let interrupt_enabled =
            self.io_devs.intc.interrupt_enable.0 & (1 << Interrupt::Keypad as u16) != 0;

        if keypad::irq_triggered(previous_keyinput, current_keyinput, keycnt, interrupt_enabled) {
            signal_irq(&self.io_devs.intc.interrupt_flags, Interrupt::Keypad);
            self.io_devs.haltcnt = HaltState::Running;
            true
        } else {
            self.io_devs.haltcnt = HaltState::Stop(current_keyinput);
            false
        }
    }

    /// Leave STOP mode and restore the run-limit event that was removed while
    /// the system clocks were frozen.
    fn resume_from_stop(&mut self, previous_keyinput: u16, end_time: usize) -> bool {
        self.scheduler.cancel_pending(EventType::RunLimitReached);
        if !self.check_stop_wakeup(previous_keyinput) {
            return false;
        }

        self.scheduler
            .schedule_at(EventType::RunLimitReached, end_time);
        true
    }

    #[inline]
    pub(crate) fn single_step(&mut self) {
        // 3 Options:
        // 1. DMA is active - thus CPU is blocked
        // 2. DMA inactive and halt state is RUN - CPU can run
        // 3. DMA inactive and halt state is HALT - CPU is blocked
        match self.get_bus_master() {
            Some(BusMaster::Dma) => self.dma_step(),
            Some(BusMaster::Cpu) => self.cpu_step(),
            None => match self.io_devs.haltcnt {
                HaltState::Halt => {
                    // Halt mode keeps hardware clocks running; only a pending enabled IRQ
                    // releases the CPU.
                    if self.io_devs.intc.irq_pending() {
                        self.cpu_interrupt();
                    } else {
                        self.scheduler.fast_forward_to_next();
                    }
                }
                HaltState::Stop(_) => {
                    // STOP is handled at frame boundaries and freezes every hardware clock.
                }
                HaltState::Running => unreachable!("running CPU must have a bus master"),
            }
        }
    }

    /// Runs the emulation for a given amount of cycles
    /// @return number of cycle actually ran
    #[inline]
    pub(super) fn run<const CHECK_BREAKPOINTS: bool>(&mut self, cycles_to_run: usize) -> usize {
        self.check_keypad_irq();
        if let HaltState::Stop(previous_keyinput) = self.io_devs.haltcnt
            && !self.check_stop_wakeup(previous_keyinput)
        {
            return cycles_to_run;
        }

        let start_time = self.scheduler.timestamp();
        let end_time = start_time.saturating_add(cycles_to_run);

        // Register an event to mark the end of this run
        self.scheduler
            .schedule_at(EventType::RunLimitReached, end_time);

        'running: loop {
            // The tricky part is to avoid unnecessary calls for Scheduler::handle_events,
            // performance-wise it would be best to run as many cycles as fast as possible while we know there are no pending events.
            // Safety: Since we pushed a RunLimitReached event, we know this check has a hard limit
            while self.scheduler.timestamp()
                < self
                    .scheduler
                    .peek_next_timestamp()
                    .expect("run-limit event must remain scheduled while CPU is running")
            {
                self.single_step();
                if let HaltState::Stop(previous_keyinput) = self.io_devs.haltcnt
                    && !self.resume_from_stop(previous_keyinput, end_time)
                {
                    return cycles_to_run;
                }
                if CHECK_BREAKPOINTS
                    && let Some(bp) = self.cpu.check_breakpoint()
                {
                    debug!("Arm7tdmi breakpoint hit 0x{:08x}", bp);
                    self.scheduler.cancel_pending(EventType::RunLimitReached);
                    let _ = self.handle_events();
                    if let Some(debugger) = &mut self.debugger {
                        debugger.notify_breakpoint(bp);
                    }
                    break 'running;
                }
            }

            if self.handle_events() {
                break 'running;
            }
        }

        self.scheduler.timestamp() - start_time
    }

    /// Handle all pending scheduler events and return if run limit was reached.
    #[inline]
    pub(super) fn handle_events(&mut self) -> bool {
        self.handle_events_internal(false)
    }

    /// Process due hardware events between the source and destination halves
    /// of one DMA unit. The run-limit marker is preserved for the outer loop:
    /// the in-flight destination transaction must complete before run() exits.
    #[inline]
    fn handle_events_before_dma_write(&mut self) {
        let _ = self.handle_events_internal(true);
    }

    #[inline]
    fn handle_events_internal(&mut self, defer_run_limit: bool) -> bool {
        let mut deferred_run_limit = None;
        let io = &mut (*self.io_devs);
        while let Some((event, event_time)) = self.scheduler.pop_pending_event() {
            // Since we only examine the scheduler queue every so often, most events will be handled late by a few cycles.
            // We sacrifice accuricy in favor of performance, otherwise we would have to check the event queue
            // every cpu cycle, where in 99% of cases it will always be empty.
            let dma_was_active = io.dmac.is_active();
            let is_delayed_immediate_dma_activation =
                matches!(&event, EventType::DmaActivateChannel(_));
            let new_event = match event {
                EventType::RunLimitReached => {
                    if defer_run_limit {
                        // Keep draining hardware events that became due during
                        // the source read, even when the run budget was crossed.
                        // The marker is restored after the due-event queue drains.
                        deferred_run_limit = Some(event_time);
                        None
                    } else {
                        // If we have pending events, we handle by the next frame.
                        return true;
                    }
                }
                EventType::DmaActivateChannel(channel_id) => {
                    if channel_id < io.dmac.channels.len() {
                        io.dmac.activate_channel(channel_id);
                    } else {
                        // Scheduler events are serialized with save states. Reject
                        // malformed channel indices instead of indexing past DMA0-DMA3.
                        warn!("discarding invalid restored DMA activation event for channel {channel_id}");
                    }
                    None
                }
                EventType::TimerOverflow(channel_id) => {
                    if channel_id < 4 {
                        let timers = &mut io.timers;
                        let dmac = &mut io.dmac;
                        let apu = &mut io.sound;
                        Some(timers.handle_overflow_event(channel_id, event_time, apu, dmac))
                    } else {
                        // Timer indices are part of serialized scheduler events;
                        // invalid values must not panic or be rescheduled forever.
                        warn!("discarding invalid restored timer overflow event for timer {channel_id}");
                        None
                    }
                }
                EventType::Gpu(gpu_event) => Some(io.gpu.on_event(gpu_event, &mut *self.sysbus)),
                EventType::Apu(event) => io.sound.on_event(event, &mut self.audio_interface),
                EventType::SerialTransferComplete => {
                    let irq = io.serial.complete_transfer();
                    if irq {
                        signal_irq(&io.intc.interrupt_flags, Interrupt::SerialCommunication);
                    }
                    None
                }
                EventType::UartTransmitComplete => {
                    let irq = io.serial.uart_transmit_completed();
                    if irq {
                        signal_irq(&io.intc.interrupt_flags, Interrupt::SerialCommunication);
                    }
                    None
                }
            };
            if !dma_was_active
                && io.dmac.is_active()
                && (!is_delayed_immediate_dma_activation || self.sysbus.dma_start_pc().is_none())
            {
                self.sysbus.set_dma_start_pc(self.cpu.pc);
            }
            if let Some((new_event, when)) = new_event {
                // We schedule events added by event handlers relative to the handled event time
                self.scheduler.schedule_at(new_event, event_time.saturating_add(when))
            }
        }
        if let Some(event_time) = deferred_run_limit {
            self.scheduler.schedule_at(EventType::RunLimitReached, event_time);
        }
        false
    }

    pub fn skip_bios(&mut self) {
        self.cpu.banks.gpr_banked_r13[0] = 0x0300_7f00; // USR/SYS
        self.cpu.banks.gpr_banked_r13[1] = 0x0300_7f00; // FIQ
        self.cpu.banks.gpr_banked_r13[2] = 0x0300_7fa0; // IRQ
        self.cpu.banks.gpr_banked_r13[3] = 0x0300_7fe0; // SVC
        self.cpu.banks.gpr_banked_r13[4] = 0x0300_7f00; // ABT
        self.cpu.banks.gpr_banked_r13[5] = 0x0300_7f00; // UND
        self.cpu.gpr[13] = 0x0300_7f00;
        self.cpu.pc = 0x0800_0000;
        self.cpu.cpsr.set(0x5f);
        self.sysbus.io.gpu.skip_bios();
    }

    #[cfg(feature = "debugger")]
    pub fn add_breakpoint(&mut self, addr: u32) -> Option<usize> {
        let breakpoints = &mut self.cpu.dbg.breakpoints;
        if !breakpoints.contains(&addr) {
            let new_index = breakpoints.len();
            breakpoints.push(addr);
            Some(new_index)
        } else {
            None
        }
    }

    #[cfg(feature = "debugger")]
    pub fn check_breakpoint(&self) -> Option<u32> {
        let next_pc = self.cpu.get_next_pc();
        for bp in &self.cpu.dbg.breakpoints {
            if (*bp & !1) == next_pc {
                return Some(*bp);
            }
        }

        None
    }

    pub fn get_frame_buffer(&self) -> &[u32] {
        self.sysbus.io.gpu.get_frame_buffer()
    }

    /// Reset the emulator
    pub fn soft_reset(&mut self) {
        self.cpu.reset();
    }
}

#[inline]
fn frame_cycle_budget(overshoot: usize) -> usize {
    CYCLES_FULL_REFRESH.saturating_sub(overshoot)
}

#[inline]
fn frame_cycle_overshoot(cycles_ran: usize) -> usize {
    CYCLES_FULL_REFRESH.saturating_sub(cycles_ran)
}

#[cfg(test)]
mod frame_timing_tests {
    use super::{frame_cycle_budget, frame_cycle_overshoot};
    use crate::gpu::CYCLES_FULL_REFRESH;

    #[test]
    fn frame_budget_carries_previous_overshoot() {
        assert_eq!(frame_cycle_budget(0), CYCLES_FULL_REFRESH);
        assert_eq!(frame_cycle_budget(12), CYCLES_FULL_REFRESH - 12);
    }

    #[test]
    fn frame_overshoot_never_underflows() {
        assert_eq!(frame_cycle_overshoot(CYCLES_FULL_REFRESH - 8), 8);
        assert_eq!(frame_cycle_overshoot(CYCLES_FULL_REFRESH), 0);
        assert_eq!(frame_cycle_overshoot(CYCLES_FULL_REFRESH + 1), 0);
    }
}

#[cfg(test)]
mod dma_execution_tests {
    use super::*;
    use crate::cartridge::GamepakBuilder;
    use crate::sound::interface::NullAudio;
    use arm7tdmi::memory::{MemoryAccess, MemoryInterface};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEST_SAVE_ID: AtomicUsize = AtomicUsize::new(0);

    fn test_save_path(label: &str) -> PathBuf {
        let id = NEXT_TEST_SAVE_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "peaceemu-gba-{label}-{}-{id}.sav",
            std::process::id()
        ))
    }

    fn test_gba() -> GameBoyAdvance {
        let mut rom = vec![0; 0x200];
        rom[0xa0..0xac].copy_from_slice(b"DMA TEST    ");
        rom[0xac..0xb0].copy_from_slice(b"DMAT");
        rom[0xb0..0xb2].copy_from_slice(b"01");
        rom[0xb2] = 0x96;
        let cartridge = GamepakBuilder::new()
            .buffer(&rom)
            .without_backup_to_file()
            .build()
            .expect("minimal test ROM should load");

        GameBoyAdvance::new(vec![0; 0x4000].into_boxed_slice(), cartridge, NullAudio::new())
    }

    #[test]
    fn dma_dispatches_hblank_before_vram_write_when_run_limit_is_due() {
        let mut gba = test_gba();
        let source = 0x0200_0000;
        let destination = 0x0600_0000;
        gba.sysbus.store_16(source, 0x5aa5, MemoryAccess::NonSeq);

        // Configure one immediate 16-bit DMA0 unit, then queue it directly.
        gba.sysbus.store_32(0x0400_00b0, source, MemoryAccess::NonSeq);
        gba.sysbus.store_32(0x0400_00b4, destination, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_00b8, 1, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_00ba, 1 << 15, MemoryAccess::NonSeq);
        gba.io_devs.dmac.activate_channel(0);
        gba.scheduler.cancel_pending(EventType::DmaActivateChannel(0));

        assert!(!gba.io_devs.gpu.dispstat.hblank_flag);
        // EWRAM's source read takes three cycles. Make HDraw (which begins
        // HBlank) due after that read has started but before the VRAM write.
        let event_time = gba.scheduler.timestamp().saturating_add(2);
        gba.scheduler.schedule_at(EventType::Gpu(GpuEvent::HDraw), event_time);

        // Both HDraw and the run-limit marker become due while the source
        // read is in flight. The GPU event must still run before the VRAM write,
        // and the destination transaction must commit before run() exits.
        let elapsed = gba.run::<false>(2);

        assert_eq!(elapsed, 4, "the DMA unit must finish after the run budget");
        assert!(gba.io_devs.gpu.dispstat.hblank_flag);
        assert_eq!(
            gba.sysbus.load_16(destination, MemoryAccess::NonSeq),
            0x5aa5,
            "the destination write must observe HBlank after the intervening GPU event",
        );
    }

    #[test]
    fn run_limit_between_dma_bus_phases_waits_for_destination_commit() {
        let mut gba = test_gba();
        let source = 0x0200_0000;
        let destination = 0x0300_0000;
        let expected = 0x7b2d;
        gba.sysbus.store_16(source, expected, MemoryAccess::NonSeq);
        gba.sysbus.store_16(destination, 0, MemoryAccess::NonSeq);

        gba.io_devs.dmac.write_16(0, 0, source as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 2, (source >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 4, destination as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 6, (destination >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 8, 1, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 10, 1 << 15, &mut gba.scheduler);
        gba.scheduler.cancel_pending(EventType::DmaActivateChannel(0));
        gba.io_devs.dmac.activate_channel(0);

        let start = gba.scheduler.timestamp();
        // The run budget expires two cycles into the three-cycle EWRAM read.
        // The destination transaction must still commit before run() returns.
        let elapsed = gba.run::<false>(2);

        assert_eq!(elapsed, 4, "DMA must finish its complete bus unit");
        // Check the scheduler before the inspection read below, which itself
        // consumes an IWRAM bus cycle.
        assert_eq!(gba.scheduler.timestamp(), start + elapsed);
        assert_eq!(
            gba.sysbus.load_16(destination, MemoryAccess::NonSeq),
            expected,
            "the destination write must not be dropped at the run boundary",
        );
        assert!(!gba.io_devs.dmac.is_active());
        assert!(
            !gba.handle_events(),
            "the deferred run-limit marker must be consumed by the outer run loop",
        );
    }

    #[test]
    fn in_flight_dma_unit_finishes_before_new_higher_priority_request() {
        let mut gba = test_gba();
        let source0 = 0x0200_0000;
        let destination0 = 0x0200_0010;
        let source1 = 0x0200_0020;
        let destination1 = 0x0200_0030;
        gba.sysbus.store_16(source0, 0x1357, MemoryAccess::NonSeq);
        gba.sysbus.store_16(source1, 0x2468, MemoryAccess::NonSeq);
        gba.sysbus.store_16(destination0, 0, MemoryAccess::NonSeq);
        gba.sysbus.store_16(destination1, 0, MemoryAccess::NonSeq);

        // Configure one immediate halfword on DMA0 and DMA1. DMA1's activation
        // is delayed until the DMA0 source read has begun.
        for (channel, source, destination) in [
            (0, source0, destination0),
            (1, source1, destination1),
        ] {
            gba.io_devs.dmac.write_16(channel, 0, source as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 2, (source >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 4, destination as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 6, (destination >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 8, 1, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 10, 1 << 15, &mut gba.scheduler);
            gba.scheduler.cancel_pending(EventType::DmaActivateChannel(channel));
        }

        gba.io_devs.dmac.activate_channel(0);
        let activation_time = gba.scheduler.timestamp().saturating_add(2);
        gba.scheduler.schedule_at(EventType::DmaActivateChannel(1), activation_time);

        // DMA0's EWRAM source read takes three cycles, so DMA1 becomes pending
        // between DMA0's source and destination bus transactions.
        gba.single_step();

        assert_eq!(
            gba.sysbus.load_16(destination0, MemoryAccess::NonSeq),
            0x1357,
            "the already-started DMA0 unit must commit its destination first",
        );
        assert_eq!(
            gba.sysbus.load_16(destination1, MemoryAccess::NonSeq),
            0,
            "the newly activated DMA1 request must not preempt the in-flight unit",
        );
        assert!(!gba.io_devs.dmac.is_channel_pending(0));
        assert!(gba.io_devs.dmac.is_channel_pending(1));

        gba.single_step();
        assert_eq!(
            gba.sysbus.load_16(destination1, MemoryAccess::NonSeq),
            0x2468,
            "DMA1 should run on the next bus unit",
        );
        assert!(!gba.io_devs.dmac.is_active());
    }

    #[test]
    fn dma_source_and_destination_address_modes_copy_the_expected_halfwords() {
        // Exercise the real bus path for every implemented source and
        // destination adjustment mode. This catches regressions where the
        // address-delta helper is correct in isolation but the latched address
        // is advanced or masked incorrectly at a transfer boundary.
        for source_mode in 0..=2 {
            for destination_mode in 0..=2 {
                let mut gba = test_gba();
                let source_base = 0x0200_0040;
                let destination_base = 0x0200_0100;
                let source_start = if source_mode == 1 {
                    source_base + 2
                } else {
                    source_base
                };
                let destination_start = if destination_mode == 1 {
                    destination_base + 2
                } else {
                    destination_base
                };

                for (offset, value) in [(0, 0x1357), (2, 0x2468), (4, 0x369a)] {
                    gba.sysbus.store_16(
                        source_base + offset,
                        value,
                        MemoryAccess::NonSeq,
                    );
                }

                let expected_first = gba.sysbus.load_16(
                    source_start,
                    MemoryAccess::NonSeq,
                );
                let source_second = match source_mode {
                    0 => source_start + 2,
                    1 => source_start - 2,
                    2 => source_start,
                    _ => unreachable!(),
                };
                let expected_second = gba.sysbus.load_16(
                    source_second,
                    MemoryAccess::NonSeq,
                );

                gba.io_devs.dmac.write_16(
                    0, 0, source_start as u16, &mut gba.scheduler,
                );
                gba.io_devs.dmac.write_16(
                    0, 2, (source_start >> 16) as u16, &mut gba.scheduler,
                );
                gba.io_devs.dmac.write_16(
                    0, 4, destination_start as u16, &mut gba.scheduler,
                );
                gba.io_devs.dmac.write_16(
                    0, 6, (destination_start >> 16) as u16, &mut gba.scheduler,
                );
                gba.io_devs.dmac.write_16(0, 8, 2, &mut gba.scheduler);
                let control = (1 << 15)
                    | ((source_mode as u16) << 7)
                    | ((destination_mode as u16) << 5);
                gba.io_devs.dmac.write_16(0, 10, control, &mut gba.scheduler);

                gba.run::<false>(64);

                let (first_destination, second_destination) = match destination_mode {
                    0 => (destination_base, destination_base + 2),
                    1 => (destination_base + 2, destination_base),
                    2 => (destination_base, destination_base),
                    _ => unreachable!(),
                };
                assert_eq!(
                    gba.sysbus.load_16(first_destination, MemoryAccess::NonSeq),
                    if destination_mode == 2 { expected_second } else { expected_first },
                    "source mode {source_mode}, destination mode {destination_mode}: first destination",
                );
                if destination_mode != 2 {
                    assert_eq!(
                        gba.sysbus.load_16(second_destination, MemoryAccess::NonSeq),
                        expected_second,
                        "source mode {source_mode}, destination mode {destination_mode}: second destination",
                    );
                }
                assert!(
                    !gba.io_devs.dmac.is_active(),
                    "source mode {source_mode}, destination mode {destination_mode}: transfer should complete",
                );
            }
        }
    }

    #[test]
    fn repeated_hblank_dma_reloads_destination_address_between_bursts() {
        let mut gba = test_gba();
        let source = 0x0200_0040;
        let destination = 0x0200_0100;
        let values = [0x1357, 0x2468, 0x369a, 0x4bcd];

        for (index, value) in values.into_iter().enumerate() {
            gba.sysbus.store_16(
                source + index as u32 * 2,
                value,
                MemoryAccess::NonSeq,
            );
        }

        gba.io_devs.dmac.write_16(0, 0, source as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 2, (source >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 4, destination as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 6, (destination >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 8, 2, &mut gba.scheduler);

        // HBlank-triggered repeated DMA, incrementing source and increment/reload
        // destination. The second burst must start at the original destination.
        let control = (1 << 15) | (1 << 9) | (2 << 12) | (3 << 5);
        gba.io_devs.dmac.write_16(0, 10, control, &mut gba.scheduler);
        gba.scheduler.cancel_pending(EventType::DmaActivateChannel(0));

        gba.io_devs.dmac.notify_from_gpu(crate::dma::TIMING_HBLANK);
        while gba.io_devs.dmac.is_active() {
            gba.single_step();
        }

        assert!((gba.io_devs.dmac.read_16(0, 10) & (1 << 15)) != 0);
        assert_eq!(
            gba.sysbus.load_16(destination, MemoryAccess::NonSeq),
            values[0],
            "first burst must write its first halfword at the programmed destination",
        );
        assert_eq!(
            gba.sysbus.load_16(destination + 2, MemoryAccess::NonSeq),
            values[1],
            "first burst must increment the destination within the burst",
        );

        gba.io_devs.dmac.notify_from_gpu(crate::dma::TIMING_HBLANK);
        while gba.io_devs.dmac.is_active() {
            gba.single_step();
        }

        assert_eq!(
            gba.sysbus.load_16(destination, MemoryAccess::NonSeq),
            values[2],
            "second burst must reload the original destination address",
        );
        assert_eq!(
            gba.sysbus.load_16(destination + 2, MemoryAccess::NonSeq),
            values[3],
            "second burst must increment from the reloaded destination",
        );
        assert!((gba.io_devs.dmac.read_16(0, 10) & (1 << 15)) != 0);
    }

    #[test]
    fn invalid_restored_dma_and_timer_event_indices_are_discarded() {
        let mut gba = test_gba();
        let pending_before = gba.scheduler.num_pending_events();
        gba.scheduler.schedule_at(EventType::DmaActivateChannel(usize::MAX), 0);
        gba.scheduler.schedule_at(EventType::TimerOverflow(usize::MAX), 0);

        assert!(!gba.handle_events());
        // The GBA constructor has legitimate future GPU/APU events queued. The
        // malformed events must be consumed without disturbing those deadlines.
        assert_eq!(gba.scheduler.num_pending_events(), pending_before);
    }

    #[test]
    fn uart_completion_callback_while_idle_is_ignored() {
        let mut gba = test_gba();
        let serial_irq = 1 << Interrupt::SerialCommunication as u16;

        // A delayed host callback may arrive after a transfer was aborted or
        // after the adapter was detached. It must not synthesize completion.
        assert!(!gba.complete_uart_transmit_byte());
        assert_eq!(gba.interrupt_flags.get().value() & serial_irq, 0);
        assert!(!gba.complete_uart_transmit_byte());
        assert_eq!(gba.interrupt_flags.get().value() & serial_irq, 0);
    }

    #[test]
    fn extended_waitcnt_mirrors_updates_ewram_timing_and_survives_save_state() {
        let mut gba = test_gba();
        assert_eq!(gba.sysbus.load_16(0x0400_0800, MemoryAccess::NonSeq), 0x0020);
        assert_eq!(gba.sysbus.load_16(0x0400_0802, MemoryAccess::NonSeq), 0x0d00);
        assert_eq!(gba.sysbus.load_16(0x0401_0800, MemoryAccess::NonSeq), 0x0020);
        assert_eq!(gba.sysbus.load_16(0x04ff_0802, MemoryAccess::NonSeq), 0x0d00);

        let start = gba.scheduler.timestamp();
        gba.sysbus.store_16(0x0200_0000, 0x1234, MemoryAccess::NonSeq);
        assert_eq!(gba.scheduler.timestamp() - start, 3);

        gba.sysbus.store_16(0x0400_0802, 0x0e00, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0802, MemoryAccess::NonSeq), 0x0e00);
        let start = gba.scheduler.timestamp();
        gba.sysbus.store_16(0x0200_0002, 0x5678, MemoryAccess::NonSeq);
        assert_eq!(gba.scheduler.timestamp() - start, 2);

        let bytes = gba.save_state().expect("save state should encode");
        gba.sysbus.store_16(0x0400_0802, 0x0d00, MemoryAccess::NonSeq);
        gba.restore_state(&bytes).expect("save state should restore");
        assert_eq!(gba.sysbus.load_16(0x0400_0802, MemoryAccess::NonSeq), 0x0e00);
        let start = gba.scheduler.timestamp();
        gba.sysbus.store_16(0x0200_0004, 0x9abc, MemoryAccess::NonSeq);
        assert_eq!(gba.scheduler.timestamp() - start, 2);

        // The 0xF encoding locks the WRAM bus on hardware. Until a lock-up
        // state exists in the scheduler, keep the last valid timing unchanged.
        gba.sysbus.store_16(0x0400_0802, 0x0f00, MemoryAccess::NonSeq);
        let start = gba.scheduler.timestamp();
        gba.sysbus.store_16(0x0200_0006, 0xdef0, MemoryAccess::NonSeq);
        assert_eq!(gba.scheduler.timestamp() - start, 2);
    }

    #[test]
    fn joybus_word_access_side_effects_and_host_irq_are_preserved() {
        let mut gba = test_gba();
        let serial_irq = 1 << Interrupt::SerialCommunication as u16;
        gba.sysbus.store_16(0x0400_0134, 0xc000, MemoryAccess::NonSeq);

        // JOYCNT bit 6 is not the documented JOYBUS IRQ enable.
        gba.sysbus.store_16(0x0400_0140, 0x0040, MemoryAccess::NonSeq);
        assert_eq!(gba.joybus_execute_host_command(0x15, [0x78, 0x56, 0x34, 0x12]), Some(vec![0x08]));
        assert_eq!(gba.interrupt_flags.get().value() & serial_irq, 0);

        // Bit 5 enables the documented Data Write, Data Read and Device Reset IRQs.
        gba.sysbus.store_16(0x0400_0140, 0x0020, MemoryAccess::NonSeq);
        assert_eq!(gba.joybus_execute_host_command(0x15, [0x78, 0x56, 0x34, 0x12]), Some(vec![0x08]));
        assert_ne!(gba.interrupt_flags.get().value() & serial_irq, 0);
        gba.sysbus.store_16(0x0400_0202, serial_irq, MemoryAccess::NonSeq);

        assert_eq!(gba.sysbus.load_16(0x0400_0158, MemoryAccess::NonSeq) & 0x0008, 0x0008);
        assert_eq!(gba.sysbus.load_32(0x0400_0150, MemoryAccess::NonSeq), 0x1234_5678);
        assert_eq!(gba.sysbus.load_16(0x0400_0158, MemoryAccess::NonSeq) & 0x0008, 0);
        gba.sysbus.store_32(0x0400_0154, 0x89ab_cdef, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0158, MemoryAccess::NonSeq) & 0x0002, 0x0002);
        assert_eq!(gba.joybus_execute_host_command(0x14, [0; 4]), Some(vec![0xef, 0xcd, 0xab, 0x89, 0x02]));
        assert_eq!(gba.sysbus.load_16(0x0400_0158, MemoryAccess::NonSeq) & 0x0002, 0);
        assert_ne!(gba.interrupt_flags.get().value() & serial_irq, 0);
        gba.sysbus.store_16(0x0400_0202, serial_irq, MemoryAccess::NonSeq);

        assert_eq!(gba.joybus_execute_host_command(0xff, [0; 4]), Some(vec![0x00, 0x04, 0x00]));
        assert_ne!(gba.interrupt_flags.get().value() & serial_irq, 0);
    }

    #[test]
    fn joybus_state_survives_current_save_state_round_trip() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0134, 0xc000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0140, 0x0020, MemoryAccess::NonSeq);
        gba.sysbus.store_32(0x0400_0154, 0x7654_3210, MemoryAccess::NonSeq);
        gba.joybus_execute_host_command(0x15, [1, 2, 3, 4]).unwrap();
        let bytes = gba.save_state().expect("save state should encode");
        gba.sysbus.store_32(0x0400_0154, 0, MemoryAccess::NonSeq);
        gba.restore_state(&bytes).expect("save state should restore");
        assert_eq!(gba.sysbus.load_16(0x0400_0140, MemoryAccess::NonSeq) & 0x0003, 0x0002);
        assert_eq!(gba.sysbus.load_16(0x0400_0150, MemoryAccess::NonSeq), 0x0201);
        assert_eq!(gba.sysbus.load_16(0x0400_0152, MemoryAccess::NonSeq), 0x0403);
        assert_eq!(gba.sysbus.load_32(0x0400_0154, MemoryAccess::NonSeq), 0x7654_3210);
    }

    #[test]
    fn save_state_round_trip_preserves_fractional_uart_frame_phase() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        let baud = gba.uart_baud_rate().unwrap();
        let first = gba.io_devs.serial.uart_next_frame_cycles(11).unwrap();

        let bytes = gba.save_state().expect("state should encode");
        gba.restore_state(&bytes).expect("state should restore");

        let mut reference = UartBitClock::new(crate::iodev::GBA_CPU_CLOCK_HZ, baud).unwrap();
        assert_eq!(first, reference.next_frame_cycles(11));
        let expected_next = reference.next_frame_cycles(10);
        assert_eq!(gba.io_devs.serial.uart_next_frame_cycles(10), Some(expected_next));
    }

    #[test]
    fn save_state_v11_migrates_with_default_uart_frame_clock() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        let baud = gba.uart_baud_rate().unwrap();
        let _ = gba.io_devs.serial.uart_next_frame_cycles(11).unwrap();

        let current = gba.save_state().expect("current state should encode");
        let decoded = decode_save_state(&current).expect("current state should decode");
        let previous = SaveStateV11 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_open_bus_latch: decoded.cpu_open_bus_latch,
            iwram_open_bus: decoded.iwram_open_bus,
            dma_bus_values: decoded.dma_bus_values,
            dma_shared_bus_value: decoded.dma_shared_bus_value,
            dma_start_pc: decoded.dma_start_pc,
            extended_waitcnt: decoded.extended_waitcnt,
            green_swap: decoded.green_swap,
            serial: decoded.serial.to_v11_state(),
        };
        let bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("V11 state should encode");
        gba.restore_state(&bytes).expect("V11 state should migrate");

        let mut fresh_clock = UartBitClock::new(crate::iodev::GBA_CPU_CLOCK_HZ, baud).unwrap();
        let expected = fresh_clock.next_frame_cycles(10);
        let mut continued_clock = UartBitClock::new(crate::iodev::GBA_CPU_CLOCK_HZ, baud).unwrap();
        let _ = continued_clock.next_frame_cycles(11);
        assert_ne!(continued_clock.next_frame_cycles(10), expected);
        assert_eq!(gba.io_devs.serial.uart_next_frame_cycles(10), Some(expected));
    }

    #[test]
    fn save_state_v10_migrates_with_default_joybus_registers() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0134, 0xc000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0140, 0x0020, MemoryAccess::NonSeq);
        gba.joybus_execute_host_command(0x15, [1, 2, 3, 4]).unwrap();
        let current = gba.save_state().expect("current state should encode");
        let decoded = decode_save_state(&current).expect("current state should decode");
        let previous = SaveStateV10 {
            scheduler: decoded.scheduler.clone(), io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(), ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(), interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(), backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_open_bus_latch: decoded.cpu_open_bus_latch, iwram_open_bus: decoded.iwram_open_bus,
            dma_bus_values: decoded.dma_bus_values, dma_shared_bus_value: decoded.dma_shared_bus_value,
            dma_start_pc: decoded.dma_start_pc, extended_waitcnt: decoded.extended_waitcnt,
            green_swap: decoded.green_swap, serial: decoded.serial.to_v10_state(),
        };
        let bytes = bincode::serde::encode_to_vec(&previous, CONFIG).expect("V10 state should encode");
        gba.restore_state(&bytes).expect("V10 state should migrate");
        assert_eq!(gba.sysbus.load_16(0x0400_0140, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_16(0x0400_0150, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_16(0x0400_0152, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_32(0x0400_0154, MemoryAccess::NonSeq), 0);
    }

    #[test]
    fn green_swap_register_and_state_survive_save_state_round_trip() {
        let mut gba = test_gba();
        assert_eq!(gba.sysbus.load_16(0x0400_0002, MemoryAccess::NonSeq), 0);

        gba.sysbus.store_16(0x0400_0002, 0xffff, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0002, MemoryAccess::NonSeq), 1);
        let bytes = gba.save_state().expect("save state should encode");

        gba.sysbus.store_16(0x0400_0002, 0, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0002, MemoryAccess::NonSeq), 0);
        gba.restore_state(&bytes).expect("save state should restore");
        assert_eq!(gba.sysbus.load_16(0x0400_0002, MemoryAccess::NonSeq), 1);
        assert!(gba.io_devs.gpu.green_swap);
    }

    #[test]
    fn disabling_uart_transmitter_cancels_its_scheduled_completion() {
        let mut gba = test_gba();
        // UART mode, TX enabled, FIFO enabled, CTS disabled.
        gba.sysbus.store_16(0x0400_0128, 0x7d80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x5a, MemoryAccess::NonSeq);

        assert!(gba.take_uart_transmit_frame().is_some());
        assert!(gba.scheduler.cycles_until_event(EventType::UartTransmitComplete).is_some());

        // Disabling TX while a frame is in flight must cancel the core fallback
        // event and discard the transmitter's in-flight state.
        gba.sysbus.store_16(0x0400_0128, 0x7900, MemoryAccess::NonSeq);
        assert!(gba.scheduler.cycles_until_event(EventType::UartTransmitComplete).is_none());
        assert!(!gba.complete_uart_transmit_byte());

        // Re-enable TX and send a fresh byte. No stale event may complete it.
        gba.sysbus.store_16(0x0400_0128, 0x7d80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0xa5, MemoryAccess::NonSeq);
        assert!(gba.take_uart_transmit_frame().is_some());
        assert!(gba.scheduler.cycles_until_event(EventType::UartTransmitComplete).is_some());
        gba.complete_uart_transmit_byte();
        assert!(gba.scheduler.cycles_until_event(EventType::UartTransmitComplete).is_none());
    }
    #[test]
    fn uart_cts_blocks_new_frames_without_aborting_an_in_flight_frame() {
        let mut gba = test_gba();
        // Enter UART mode, enable TX/RX and FIFO, and require asserted CTS.
        gba.set_uart_cts_ready(false);
        gba.sysbus.store_16(0x0400_0128, 0x7c84, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d84, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x12, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x34, MemoryAccess::NonSeq);

        assert!(gba.take_uart_transmit_frame().is_none(), "deasserted CTS must block a new frame");

        gba.set_uart_cts_ready(true);
        let first = gba.take_uart_transmit_frame().expect("asserted CTS should release the first byte");
        assert_eq!(UartFrame::decode(first.bits(), 8, None), Ok(0x12));

        // CTS gates frame starts, not a frame already being shifted out.
        gba.set_uart_cts_ready(false);
        assert!(gba.take_uart_transmit_frame().is_none(), "an in-flight frame must not be dequeued twice");
        gba.complete_uart_transmit_byte();
        assert!(
            gba.take_uart_transmit_frame().is_none(),
            "deasserted CTS must block the next queued frame after completion",
        );

        gba.set_uart_cts_ready(true);
        let second = gba.take_uart_transmit_frame().expect("reasserted CTS should resume transmission");
        assert_eq!(UartFrame::decode(second.bits(), 8, None), Ok(0x34));
        gba.complete_uart_transmit_byte();
    }

    #[test]
    fn uart_fifo_holds_four_bytes_and_preserves_order() {
        let mut gba = test_gba();
        // UART mode, 8-bit data, FIFO enabled, transmitter and receiver enabled, IRQ enabled.
        gba.sysbus.store_16(0x0400_0128, 0x7c80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d80, MemoryAccess::NonSeq);
        for byte in [0x11u16, 0x22, 0x33, 0x44, 0x55] {
            gba.sysbus.store_16(0x0400_012a, byte, MemoryAccess::NonSeq);
        }
        let status = gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq);
        assert_ne!(status & 0x0010, 0, "TX FIFO full status must assert");
        assert_ne!(status & 0x0020, 0, "RX FIFO empty status must assert");
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x11));
        assert!(!gba.complete_uart_transmit_byte());
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x22));
        assert!(!gba.complete_uart_transmit_byte());
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x33));
        assert!(!gba.complete_uart_transmit_byte());
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x44));
        assert!(!gba.complete_uart_transmit_byte());
        assert_eq!(gba.take_uart_transmit_byte(), None);
        assert_ne!(
            gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0,
            "FIFO-mode TX IRQ must assert when the queue becomes empty"
        );
    }

    #[test]
    fn uart_receive_fifo_reports_full_and_drains_in_order() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d80, MemoryAccess::NonSeq);
        for (index, byte) in [0xa1u8, 0xb2, 0xc3, 0xd4].into_iter().enumerate() {
            assert_eq!(gba.receive_uart_byte(byte, false), index == 3);
        }
        let status = gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq);
        assert_eq!(status & 0x0020, 0, "RX FIFO must no longer report empty");
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0xa1);
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0xb2);
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0xc3);
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0xd4);
        assert_ne!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0020, 0);
    }

    #[test]
    fn uart_receive_fifo_overrun_preserves_queued_bytes_and_sets_read_to_clear_error() {
        let mut gba = test_gba();
        // UART mode, 8-bit data, FIFO enabled, receiver enabled and IRQ enabled.
        gba.sysbus.store_16(0x0400_0128, 0x7c80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d80, MemoryAccess::NonSeq);

        for (index, byte) in [0x11u8, 0x22, 0x33, 0x44].into_iter().enumerate() {
            assert_eq!(gba.receive_uart_byte(byte, false), index == 3);
        }
        assert!(gba.receive_uart_byte(0x55, false), "overflow must request the enabled UART IRQ");

        let status = gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq);
        assert_ne!(status & 0x0040, 0, "RX FIFO overflow must set the error flag");
        assert_eq!(
            gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0040,
            0,
            "reading SIOCNT clears the UART error flag"
        );

        for expected in [0x11u16, 0x22, 0x33, 0x44] {
            assert_eq!(
                gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq),
                expected,
                "overflow must not overwrite or reorder queued receive bytes"
            );
        }
        assert_ne!(
            gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0020,
            0,
            "draining the FIFO must restore RX-empty status"
        );
    }

    #[test]
    fn uart_non_fifo_overrun_sets_read_to_clear_error() {
        let mut gba = test_gba();
        // UART mode, receiver enabled, serial IRQ enabled, FIFO disabled.
        gba.sysbus.store_16(0x0400_0128, 0x7c00, MemoryAccess::NonSeq);
        assert!(gba.receive_uart_byte(0x42, false));
        assert!(gba.receive_uart_byte(0x43, false));
        let first_status = gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq);
        assert_ne!(first_status & 0x0040, 0, "overrun must set the error flag");
        let second_status = gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq);
        assert_eq!(second_status & 0x0040, 0, "reading SIOCNT clears the error flag");
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0x42);
    }

    #[test]
    fn uart_transmit_completion_requests_irq_when_enabled() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        assert!(!gba.complete_uart_transmit_byte(), "completion without a pending byte must be ignored");
        gba.sysbus.store_16(0x0400_012a, 0x5a, MemoryAccess::NonSeq);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x5a));
        assert!(gba.complete_uart_transmit_byte());
        assert!(!gba.complete_uart_transmit_byte(), "a frame can complete only once");
        assert_ne!(
            gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0
        );
    }

    #[test]
    fn uart_non_fifo_send_flag_stays_full_until_frame_completion() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7480, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x5a, MemoryAccess::NonSeq);
        assert_ne!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010, 0);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x5a));
        assert_eq!(gba.take_uart_transmit_byte(), None, "one UART frame may be in flight");
        assert_ne!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010, 0);
        assert!(gba.complete_uart_transmit_byte());
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010, 0);
        gba.sysbus.store_16(0x0400_012a, 0xa5, MemoryAccess::NonSeq);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0xa5));
    }

    #[test]
    fn uart_non_fifo_in_flight_state_survives_save_state() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x6b, MemoryAccess::NonSeq);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x6b));
        let state = gba.save_state().expect("in-flight UART state should encode");
        gba.restore_state(&state).expect("in-flight UART state should restore");
        assert_eq!(gba.take_uart_transmit_byte(), None, "restored frame must remain in flight");
        assert!(gba.complete_uart_transmit_byte());
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010, 0);
    }

    #[test]
    fn uart_mode_change_waits_until_send_and_receive_are_disabled() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c00, MemoryAccess::NonSeq);
        // Request normal 8-bit mode while both UART directions are enabled.
        // The write disables both directions but must not switch modes yet.
        gba.sysbus.store_16(0x0400_0128, 0x4000, MemoryAccess::NonSeq);
        assert_eq!(gba.uart_baud_rate(), Some(9_600));
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0c00, 0);
        // A subsequent write may select normal mode now that TX/RX are off.
        gba.sysbus.store_16(0x0400_0128, 0x4000, MemoryAccess::NonSeq);
        assert_eq!(gba.uart_baud_rate(), None);
    }

    #[test]
    fn uart_rcnt_can_switch_to_gpio_after_disabling_both_directions() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c00, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0134, 0x8000, MemoryAccess::NonSeq);
        assert_eq!(gba.uart_baud_rate(), None);
        assert_eq!(gba.sysbus.load_16(0x0400_0134, MemoryAccess::NonSeq) & 0x8000, 0x8000);
    }

    #[test]
    fn uart_rcnt_cannot_switch_to_gpio_while_send_or_receive_is_enabled() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0134, 0x8000, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0134, MemoryAccess::NonSeq) & 0x8000, 0);
        assert_eq!(gba.uart_data_bits(), Some(8));
    }

    #[test]
    fn uart_cts_blocks_transmit_until_peer_asserts_ready() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7404, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x5a, MemoryAccess::NonSeq);
        assert_eq!(gba.take_uart_transmit_byte(), None);
        gba.set_uart_cts_ready(true);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x5a));
    }

    #[test]
    fn uart_reports_baud_width_and_parity_configuration() {
        let mut gba = test_gba();
        assert_eq!(gba.uart_baud_rate(), None);
        gba.sysbus.store_16(0x0400_0128, 0x7c00, MemoryAccess::NonSeq);
        assert_eq!(gba.uart_baud_rate(), Some(9_600));
        assert_eq!(gba.uart_data_bits(), Some(7));
        assert_eq!(gba.uart_parity(), Some(None));
        gba.sysbus.store_16(0x0400_0128, 0x7f8b, MemoryAccess::NonSeq);
        assert_eq!(gba.uart_baud_rate(), Some(115_200));
        assert_eq!(gba.uart_data_bits(), Some(8));
        assert_eq!(gba.uart_parity(), Some(Some(true)));
    }

    #[test]
    fn uart_frame_api_uses_configured_parity_and_rational_bit_clock() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c00 | 0x0200 | 0x0080, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x00a5, MemoryAccess::NonSeq);

        let frame = gba.take_uart_transmit_frame().expect("UART TX frame should be available");
        assert_eq!(frame.bit_count(), 11);
        assert_eq!(frame.bits()[0], false);
        assert_eq!(frame.bits()[10], true);
        assert_eq!(UartFrame::decode(frame.bits(), 8, Some(false)), Ok(0xa5));
        assert_eq!(gba.uart_bit_period_cpu_cycles(), Some((16_777_216, 9_600)));
        assert!(gba.complete_uart_transmit_byte());

        let received = UartFrame::encode(0x5a, 8, Some(false)).unwrap();
        assert_eq!(gba.receive_uart_frame(received.bits()), Ok(true));
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0x005a);
    }

    #[test]
    fn uart_frame_transmit_completes_at_scheduled_hardware_deadline() {
        let mut gba = test_gba();
        // UART, 9,600 baud, 7 data bits, TX enabled, completion IRQ enabled.
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x005a, MemoryAccess::NonSeq);

        let frame = gba.take_uart_transmit_frame().expect("UART TX frame should be available");
        assert_eq!(frame.bit_count(), 9);
        let baud = gba.uart_baud_rate().unwrap() as u64;
        let frame_cycles = (frame.bit_count() as u64 * 16_777_216) / baud;
        let deadline = gba.scheduler.timestamp() + frame_cycles as usize;

        // Leave enough margin for the MMIO status read itself to consume cycles.
        gba.scheduler.update(frame_cycles as usize - 128);
        assert!(!gba.handle_events());
        assert_ne!(
            gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010,
            0,
            "TX must remain busy before the final stop-bit deadline"
        );

        let remaining = deadline.saturating_sub(gba.scheduler.timestamp());
        gba.scheduler.update(remaining);
        assert!(!gba.handle_events());
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010, 0);
        assert_ne!(
            gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0,
            "scheduled frame completion must assert the enabled serial IRQ"
        );
    }

    #[test]
    fn uart_frame_deadlines_match_fractional_clock_for_all_baud_and_frame_modes() {
        for baud_code in 0..4u16 {
            for data_bits_8 in [false, true] {
                for parity_mode in 0..3u16 {
                    let mut gba = test_gba();
                    let parity_bits = match parity_mode {
                        0 => 0,
                        1 => 1 << 9,
                        _ => (1 << 9) | (1 << 3),
                    };
                    let control = 0x7400
                        | baud_code
                        | if data_bits_8 { 1 << 7 } else { 0 }
                        | parity_bits;
                    gba.sysbus.store_16(0x0400_0128, control, MemoryAccess::NonSeq);
                    gba.sysbus.store_16(0x0400_012a, 0x005a, MemoryAccess::NonSeq);

                    let frame = gba.take_uart_transmit_frame()
                        .expect("configured UART frame should be available");
                    let baud = gba.uart_baud_rate().unwrap();
                    let mut bit_clock = UartBitClock::new(16_777_216, baud).unwrap();
                    let expected_cycles: usize = (0..frame.bit_count())
                        .map(|_| bit_clock.next_bit_cycles() as usize)
                        .sum();

                    // The scheduler fallback must agree with the exact same
                    // rational accumulator used by a host line adapter.
                    gba.scheduler.update(expected_cycles.saturating_sub(256));
                    assert!(!gba.handle_events());
                    assert_ne!(
                        gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010,
                        0,
                        "UART must remain busy before the final bit: baud={baud}, bits={}",
                        frame.bit_count()
                    );

                    gba.scheduler.update(512);
                    assert!(!gba.handle_events());
                    assert_eq!(
                        gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010,
                        0,
                        "UART must complete at the rational frame deadline: baud={baud}, bits={}",
                        frame.bit_count()
                    );
                }
            }
        }
    }

    #[test]
    fn host_uart_completion_cancels_the_scheduled_fallback() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x005a, MemoryAccess::NonSeq);
        let first = gba.take_uart_transmit_frame().expect("first frame should start");
        let mut frame_clock = UartBitClock::new(
            crate::iodev::GBA_CPU_CLOCK_HZ,
            gba.uart_baud_rate().unwrap(),
        ).unwrap();
        let frame_cycles = frame_clock.next_frame_cycles(first.bit_count() as u32);
        let first_deadline = gba.scheduler.timestamp() + frame_cycles as usize;

        gba.scheduler.update(frame_cycles as usize / 2);
        assert!(!gba.handle_events());
        assert!(gba.complete_uart_transmit_byte());

        // A second frame starts before the first frame's original deadline.
        gba.sysbus.store_16(0x0400_012a, 0x00a5, MemoryAccess::NonSeq);
        let second = gba.take_uart_transmit_frame().expect("second frame should start");
        let second_frame_cycles = frame_clock.next_frame_cycles(second.bit_count() as u32);
        let second_deadline = gba.scheduler.timestamp() + second_frame_cycles as usize;

        // The first frame's old deadline must not complete the second frame.
        let until_old_deadline = first_deadline.saturating_sub(gba.scheduler.timestamp());
        assert!(until_old_deadline > 128);
        gba.scheduler.update(until_old_deadline - 128);
        assert!(!gba.handle_events());
        assert_ne!(
            gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010,
            0,
            "a cancelled frame event must not complete a subsequent frame"
        );

        let remaining = second_deadline.saturating_sub(gba.scheduler.timestamp());
        gba.scheduler.update(remaining);
        assert!(!gba.handle_events());
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010, 0);
    }

    #[test]
    fn uart_frame_completion_deadline_survives_save_state_restore() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x005a, MemoryAccess::NonSeq);
        let frame = gba.take_uart_transmit_frame().expect("UART TX frame should start");
        let duration = (frame.bit_count() as u64 * 16_777_216)
            / gba.uart_baud_rate().unwrap() as u64;
        let deadline = gba.scheduler.timestamp() + duration as usize;

        gba.scheduler.update(duration as usize / 2);
        assert!(!gba.handle_events());
        let state = gba.save_state().expect("in-flight UART state should encode");
        gba.restore_state(&state).expect("in-flight UART state should restore");

        let remaining = deadline.saturating_sub(gba.scheduler.timestamp());
        gba.scheduler.update(remaining);
        assert!(!gba.handle_events());
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010, 0);
    }

    #[test]
    fn disabling_uart_tx_cancels_its_old_completion_event() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x005a, MemoryAccess::NonSeq);
        let frame = gba.take_uart_transmit_frame().expect("first frame should start");
        let duration = (frame.bit_count() as u64 * 16_777_216)
            / gba.uart_baud_rate().unwrap() as u64;
        let old_deadline = gba.scheduler.timestamp() + duration as usize;

        gba.scheduler.update(duration as usize / 2);
        assert!(!gba.handle_events());

        // Disable TX, then re-enable it and start a byte through the legacy
        // host adapter API. The old frame deadline must not complete this byte.
        gba.sysbus.store_16(0x0400_0128, 0x7000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x00a5, MemoryAccess::NonSeq);
        // This test uses 7-bit UART mode, so the high bit is discarded.
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x25));

        let until_old_deadline = old_deadline.saturating_sub(gba.scheduler.timestamp());
        assert!(until_old_deadline > 128);
        gba.scheduler.update(until_old_deadline - 128);
        assert!(!gba.handle_events());
        assert_ne!(
            gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0010,
            0,
            "a stale event must not complete a new byte after TX is re-enabled"
        );
        assert!(gba.complete_uart_transmit_byte());
    }

    #[test]
    fn uart_start_and_stop_bit_errors_set_error_without_injecting_data() {
        for (bit_index, expected_error) in [
            (0, UartFrameError::StartBitHigh),
            (9, UartFrameError::StopBitLow),
        ] {
            let mut gba = test_gba();
            // UART RX enabled, 8 data bits, no parity.
            gba.sysbus.store_16(0x0400_0128, 0x7c00 | 0x0800 | 0x0080, MemoryAccess::NonSeq);
            let frame = UartFrame::encode(0xa5, 8, None).unwrap();
            let mut bits = frame.bits().to_vec();
            bits[bit_index] = !bits[bit_index];

            assert_eq!(gba.receive_uart_frame(&bits), Err(expected_error));
            assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0);
            assert_ne!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0040, 0);
            assert_ne!(
                gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
                0,
                "start/stop framing errors must follow the configured serial IRQ path",
            );
        }
    }

    #[test]
    fn uart_framing_errors_are_ignored_when_receive_is_disabled() {
        let mut gba = test_gba();
        // UART mode, 8 data bits, RX disabled (bit 11 clear), IRQ enabled.
        gba.sysbus.store_16(0x0400_0128, 0x7400 | 0x0080, MemoryAccess::NonSeq);
        let frame = UartFrame::encode(0xa5, 8, None).unwrap();
        let mut bits = frame.bits().to_vec();
        bits[0] = true;

        assert_eq!(gba.receive_uart_frame(&bits), Err(UartFrameError::StartBitHigh));
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0040, 0);
        assert_eq!(
            gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0,
            "disabled RX must not latch an error or request an IRQ",
        );
    }

    #[test]
    fn uart_frame_parity_error_does_not_inject_a_receive_byte() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c00 | 0x0200 | 0x0080, MemoryAccess::NonSeq);
        let frame = UartFrame::encode(0xa5, 8, Some(false)).unwrap();
        let mut bits = frame.bits().to_vec();
        bits[9] = !bits[9];

        assert_eq!(gba.receive_uart_frame(&bits), Err(UartFrameError::ParityMismatch));
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0);
        assert_ne!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0040, 0);
        assert_ne!(
            gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0,
            "malformed UART frames must request the configured serial IRQ",
        );
    }

    #[test]
    fn uart_seven_bit_mode_masks_transmit_and_receive_data() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c00, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x00ff, MemoryAccess::NonSeq);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x7f));
        assert!(gba.receive_uart_byte(0xff, false));
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0x7f);
    }

    #[test]
    fn uart_byte_writes_do_not_consume_receive_fifo() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c00, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d00, MemoryAccess::NonSeq);
        assert!(!gba.receive_uart_byte(0x33, false));
        gba.sysbus.store_8(0x0400_012b, 0x99, MemoryAccess::NonSeq);
        assert_eq!(gba.take_uart_transmit_byte(), None, "high-byte write must be ignored");
        gba.sysbus.store_8(0x0400_012a, 0x77, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_8(0x0400_012b, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_8(0x0400_012a, MemoryAccess::NonSeq), 0x33);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x77));
    }

    #[test]
    fn uart_fifo_and_pending_receive_data_survive_save_state() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7c00, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d00, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x12, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x34, MemoryAccess::NonSeq);
        assert!(!gba.receive_uart_byte(0x56, false));
        let state = gba.save_state().expect("UART save state should encode");

        assert_eq!(gba.take_uart_transmit_byte(), Some(0x12));
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0x56);
        gba.restore_state(&state).expect("UART save state should restore");

        assert_eq!(gba.take_uart_transmit_byte(), Some(0x12));
        assert!(!gba.complete_uart_transmit_byte(), "FIFO mode does not request the non-FIFO completion IRQ");
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x34));
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0x56);
    }

    #[test]
    fn uart_fifo_requires_uart_mode_to_be_selected_first() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x7d00, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0100, 0);
        gba.sysbus.store_16(0x0400_0128, 0x7c00, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d00, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0100, 0x0100);
    }

    #[test]
    fn normal_serial_transfer_completes_after_512_cycles_and_raises_irq() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_012a, 0x005a, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x4081, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0x0080);
        gba.scheduler.update(512);
        assert!(!gba.handle_events());
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0);
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0x00ff);
        assert_ne!(gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16), 0);
    }

    #[test]
    fn normal_serial_32_bit_fast_transfer_receives_idle_high_without_irq() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x1000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0120, 0x1234, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0122, 0x5678, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x1083, MemoryAccess::NonSeq);

        gba.scheduler.update(256);
        assert!(!gba.handle_events());
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0);
        assert_eq!(gba.sysbus.load_16(0x0400_0120, MemoryAccess::NonSeq), 0xffff);
        assert_eq!(gba.sysbus.load_16(0x0400_0122, MemoryAccess::NonSeq), 0xffff);
        assert_eq!(gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16), 0);
    }

    #[test]
    fn normal_serial_all_clock_rates_complete_on_the_exact_hardware_deadline() {
        // SIOCNT bit 1 selects 256 kHz (64 cycles/bit) or 2 MHz
        // (8 cycles/bit); bit 12 selects an 8- or 32-bit transfer.
        for (control, transfer_cycles) in [
            (0x4081, 512usize),
            (0x4083, 64),
            (0x5081, 2_048),
            (0x5083, 256),
        ] {
            let mut gba = test_gba();
            gba.sysbus.store_16(0x0400_0128, control, MemoryAccess::NonSeq);
            assert_eq!(
                gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080,
                0x0080,
                "transfer should be active for SIOCNT={control:#06x}",
            );

            // The test fixture may already have advanced the scheduler while
            // initializing devices. Check completion after a full transfer
            // budget rather than assuming an absolute zero-based timestamp.
            gba.scheduler.update(transfer_cycles);
            assert!(!gba.handle_events());
            assert_eq!(
                gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080,
                0,
                "transfer did not complete at its deadline for SIOCNT={control:#06x}",
            );
        }
    }

    #[test]
    fn multiplayer_registers_survive_save_state_round_trip() {
        let mut gba = test_gba();
        gba.set_multiplayer_link_status(false, true, None);
        gba.sysbus.store_16(0x0400_0128, 0x6000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0xbeef, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x6080, MemoryAccess::NonSeq);
        assert!(gba.complete_multiplayer_transfer(
            [0x1111, 0x2222, 0x3333, 0x4444],
            2,
            true,
        ));

        let state = gba.save_state().expect("save state should encode");
        gba.sysbus.store_16(0x0400_012a, 0, MemoryAccess::NonSeq);
        for addr in [0x0400_0120, 0x0400_0122, 0x0400_0124, 0x0400_0126] {
            gba.sysbus.store_16(addr, 0, MemoryAccess::NonSeq);
        }
        gba.restore_state(&state).expect("save state should restore");

        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0xbeef);
        assert_eq!(gba.sysbus.load_16(0x0400_0120, MemoryAccess::NonSeq), 0x1111);
        assert_eq!(gba.sysbus.load_16(0x0400_0122, MemoryAccess::NonSeq), 0x2222);
        assert_eq!(gba.sysbus.load_16(0x0400_0124, MemoryAccess::NonSeq), 0xbeef);
        assert_eq!(gba.sysbus.load_16(0x0400_0126, MemoryAccess::NonSeq), 0x4444);
        // Link electrical state is host-owned and resets to disconnected,
        // but the completed player ID and communication error remain saved.
        assert_eq!(
            gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x007c,
            0x0064
        );
    }

    #[test]
    fn multiplayer_link_endpoints_exchange_words_between_two_consoles() {
        let mut parent = test_gba();
        let mut child = test_gba();

        parent.set_multiplayer_link_status(false, true, None);
        child.set_multiplayer_link_status(true, true, None);
        // Select multiplayer mode before writing the shared SIOMLT_SEND
        // register; this address is SIODATA8 in normal 8-bit mode.
        parent.sysbus.store_16(0x0400_0128, 0x6000, MemoryAccess::NonSeq);
        child.sysbus.store_16(0x0400_0128, 0x6000, MemoryAccess::NonSeq);
        parent.sysbus.store_16(0x0400_012a, 0xaaaa, MemoryAccess::NonSeq);
        child.sysbus.store_16(0x0400_012a, 0xbbbb, MemoryAccess::NonSeq);

        // Only the parent may set Start; the host adapter marks the child
        // busy on receipt of that edge.
        parent.sysbus.store_16(0x0400_0128, 0x6080, MemoryAccess::NonSeq);
        assert!(parent.multiplayer_transfer_active());
        assert!(child.begin_multiplayer_transfer_from_link());
        assert!(child.multiplayer_transfer_active());

        // Slave Start/Busy is read-only: rewriting the IRQ/control bits with
        // Start=0 must not cancel the parent's in-flight transfer.
        child.sysbus.store_16(0x0400_0128, 0x6000, MemoryAccess::NonSeq);
        assert!(child.multiplayer_transfer_active());
        assert_eq!(
            child.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080,
            0x0080
        );

        // The adapter provides each endpoint's remote words; the core inserts
        // that endpoint's own SIOMLT_SEND value into its assigned player slot.
        assert!(parent.complete_multiplayer_transfer(
            [0, 0xbbbb, u16::MAX, u16::MAX],
            0,
            false,
        ));
        assert!(child.complete_multiplayer_transfer(
            [0xaaaa, 0, u16::MAX, u16::MAX],
            1,
            false,
        ));

        for (gba, expected) in [
            (&mut parent, [0xaaaa, 0xbbbb, u16::MAX, u16::MAX]),
            (&mut child, [0xaaaa, 0xbbbb, u16::MAX, u16::MAX]),
        ] {
            for (index, value) in expected.into_iter().enumerate() {
                let addr = 0x0400_0120 + index as u32 * 2;
                assert_eq!(gba.sysbus.load_16(addr, MemoryAccess::NonSeq), value);
            }
            assert_ne!(
                gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
                0
            );
        }
    }

    #[test]
    fn multiplayer_four_console_transfer_populates_all_player_slots() {
        let mut consoles = [test_gba(), test_gba(), test_gba(), test_gba()];
        let sent = [0x1111, 0x2222, 0x3333, 0x4444];

        for (index, console) in consoles.iter_mut().enumerate() {
            console.set_multiplayer_link_status(index != 0, true, None);
            console.sysbus.store_16(0x0400_0128, 0x6000, MemoryAccess::NonSeq);
            console.sysbus.store_16(
                0x0400_012a,
                sent[index],
                MemoryAccess::NonSeq,
            );
        }

        consoles[0]
            .sysbus
            .store_16(0x0400_0128, 0x6080, MemoryAccess::NonSeq);
        assert!(consoles[0].multiplayer_transfer_active());
        for console in consoles.iter_mut().skip(1) {
            assert!(console.begin_multiplayer_transfer_from_link());
            assert!(console.multiplayer_transfer_active());
        }

        for (player_id, console) in consoles.iter_mut().enumerate() {
            let mut received = [u16::MAX; 4];
            for (slot, value) in received.iter_mut().enumerate() {
                if slot != player_id {
                    *value = sent[slot];
                }
            }
            assert!(console.complete_multiplayer_transfer(
                received,
                player_id as u8,
                false,
            ));
        }

        for console in &mut consoles {
            for (slot, expected) in sent.iter().copied().enumerate() {
                let address = 0x0400_0120 + slot as u32 * 2;
                assert_eq!(
                    console.sysbus.load_16(address, MemoryAccess::NonSeq),
                    expected
                );
            }
            assert_ne!(
                console.interrupt_flags.get().value()
                    & (1 << Interrupt::SerialCommunication as u16),
                0
            );
        }
    }

    #[test]
    fn multiplayer_link_endpoint_completes_transfer_and_raises_irq() {
        let mut gba = test_gba();
        gba.set_multiplayer_link_status(false, true, None);
        gba.sysbus.store_16(0x0400_0128, 0x6000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0xbeef, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x6080, MemoryAccess::NonSeq);

        assert!(gba.multiplayer_transfer_active());
        assert_eq!(gba.multiplayer_send_data(), Some(0xbeef));
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x00fc, 0x0088);
        for addr in [0x0400_0120, 0x0400_0122, 0x0400_0124, 0x0400_0126] {
            assert_eq!(gba.sysbus.load_16(addr, MemoryAccess::NonSeq), 0xffff);
        }

        assert!(gba.complete_multiplayer_transfer(
            [0x1111, 0x2222, 0x3333, 0x4444],
            0,
            false,
        ));
        assert!(!gba.multiplayer_transfer_active());
        assert_eq!(gba.sysbus.load_16(0x0400_0120, MemoryAccess::NonSeq), 0xbeef);
        assert_eq!(gba.sysbus.load_16(0x0400_0122, MemoryAccess::NonSeq), 0x2222);
        assert_eq!(gba.sysbus.load_16(0x0400_0124, MemoryAccess::NonSeq), 0x3333);
        assert_eq!(gba.sysbus.load_16(0x0400_0126, MemoryAccess::NonSeq), 0x4444);
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x00fc, 0x0008);
        assert_ne!(
            gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0
        );
    }

    #[test]
    fn multiplayer_invalid_player_id_does_not_consume_transfer_or_raise_irq() {
        let mut gba = test_gba();
        gba.set_multiplayer_link_status(false, true, None);
        gba.sysbus.store_16(0x0400_0128, 0xe000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0xbeef, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0xe080, MemoryAccess::NonSeq);

        assert!(gba.multiplayer_transfer_active());
        let irq_mask = 1 << Interrupt::SerialCommunication as u16;
        assert_eq!(gba.interrupt_flags.get().value() & irq_mask, 0);

        assert!(
            !gba.complete_multiplayer_transfer([0x1111, 0x2222, 0x3333, 0x4444], 4, false),
            "player IDs outside the four-console range must be rejected",
        );
        assert!(gba.multiplayer_transfer_active(), "invalid host metadata must not finish the transfer");
        assert_ne!(
            gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080,
            0,
            "Start/Busy must remain asserted after a rejected completion",
        );
        for address in [0x0400_0120, 0x0400_0122, 0x0400_0124, 0x0400_0126] {
            assert_eq!(
                gba.sysbus.load_16(address, MemoryAccess::NonSeq),
                u16::MAX,
                "rejected completion must not publish partial receive data",
            );
        }
        assert_eq!(gba.interrupt_flags.get().value() & irq_mask, 0);

        assert!(gba.complete_multiplayer_transfer(
            [0x1111, 0x2222, 0x3333, 0x4444],
            3,
            true,
        ));
        assert!(!gba.multiplayer_transfer_active());
        assert_eq!(gba.sysbus.load_16(0x0400_0120, MemoryAccess::NonSeq), 0x1111);
        assert_eq!(gba.sysbus.load_16(0x0400_0122, MemoryAccess::NonSeq), 0x2222);
        assert_eq!(gba.sysbus.load_16(0x0400_0124, MemoryAccess::NonSeq), 0x3333);
        assert_eq!(gba.sysbus.load_16(0x0400_0126, MemoryAccess::NonSeq), 0xbeef);
        assert_eq!(
            gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0070,
            0x0070,
            "player ID 3 and the communication error flag must be reported",
        );
        assert_ne!(gba.interrupt_flags.get().value() & irq_mask, 0);
    }

    #[test]
    fn gba_exposes_gpio_output_state_for_external_link_adapters() {
        let mut gba = test_gba();
        assert_eq!(gba.serial_gpio_output_state(), None);

        gba.sysbus.store_16(0x0400_0134, 0x8054, MemoryAccess::NonSeq);
        assert_eq!(gba.serial_gpio_output_state(), Some((0x05, 0x04)));

        gba.sysbus.store_16(0x0400_0134, 0xc054, MemoryAccess::NonSeq);
        assert_eq!(gba.serial_gpio_output_state(), None);
    }

    #[test]
    fn gpio_external_inputs_reset_to_pulled_high_after_save_state_restore() {
        let mut gba = test_gba();
        // GPIO mode, SI falling-edge IRQ enabled, all four pins configured as inputs.
        gba.sysbus.store_16(0x0400_0134, 0x8100, MemoryAccess::NonSeq);
        gba.set_serial_gpio_inputs(0x0b);
        assert_eq!(gba.sysbus.load_16(0x0400_0134, MemoryAccess::NonSeq) & 0x000f, 0x0b);

        let state = gba.save_state().expect("save state should encode");
        gba.set_serial_gpio_inputs(0x0f);
        gba.restore_state(&state).expect("save state should restore");

        // External electrical levels belong to the host/link adapter, not the
        // console save state. A restored disconnected port must use pull-ups.
        assert_eq!(gba.sysbus.load_16(0x0400_0134, MemoryAccess::NonSeq), 0x810f);
    }

    #[test]
    fn normal_serial_external_clock_and_save_state_keep_transfer_pending() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x4080, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0x0080);
        let state = gba.save_state().expect("save state should encode");
        gba.restore_state(&state).expect("save state should restore");
        gba.scheduler.update(4096);
        assert!(!gba.handle_events());
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0x0080);
    }

    #[test]
    fn external_clocked_normal_8_bit_transfer_accepts_peer_data_and_requests_irq() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_012a, 0x005a, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x4080, MemoryAccess::NonSeq);

        assert!(gba.complete_external_serial_transfer(0x1234_00a5));
        assert_eq!(gba.sysbus.load_16(0x0400_012a, MemoryAccess::NonSeq), 0x00a5);
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0);
        assert_ne!(
            gba.interrupt_flags.get().value() & (1 << Interrupt::SerialCommunication as u16),
            0,
        );
        assert!(!gba.complete_external_serial_transfer(0));
    }

    #[test]
    fn external_clocked_normal_32_bit_transfer_accepts_peer_data() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x5080, MemoryAccess::NonSeq);
        assert!(gba.complete_external_serial_transfer(0x89ab_cdef));
        assert_eq!(gba.sysbus.load_32(0x0400_0120, MemoryAccess::NonSeq), 0x89ab_cdef);
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0);
    }

    #[test]
    fn external_serial_completion_rejects_internal_clock_and_non_normal_modes() {
        let mut gba = test_gba();
        gba.sysbus.store_16(0x0400_0128, 0x4081, MemoryAccess::NonSeq);
        assert!(!gba.complete_external_serial_transfer(0x55));
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0x0080);

        gba.sysbus.store_16(0x0400_0128, 0x6080, MemoryAccess::NonSeq);
        assert!(!gba.complete_external_serial_transfer(0x55));
        assert_eq!(gba.sysbus.load_16(0x0400_0128, MemoryAccess::NonSeq) & 0x0080, 0);
    }

    #[test]
    fn iwram_open_bus_tracks_cpu_and_dma_access_widths() {
        let mut gba = test_gba();
        let base = 0x0300_0100;

        gba.sysbus.store_32(base, 0x1122_3344, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0x1122_3344);

        gba.sysbus.store_8(base + 1, 0xaa, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0x1122_aa44);

        gba.sysbus.store_16(base + 2, 0xbeef, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0xbeef_aa44);

        gba.sysbus.set_iwram_open_bus_value(0);
        assert_eq!(
            gba.sysbus.dma_load_32(0, base, MemoryAccess::NonSeq),
            0xbeef_aa44
        );
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0xbeef_aa44);

        gba.sysbus.dma_store_16(0, base + 2, 0x5566, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0x5566_aa44);

        // Instruction fetches and CPU data reads update only the addressed
        // IWRAM lanes; unrelated memory traffic must leave this residue alone.
        gba.sysbus.set_iwram_open_bus_value(0xdead_beef);
        assert_eq!(gba.sysbus.fetch_16(base + 2, MemoryAccess::NonSeq), 0x5566);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0x5566_beef);
        assert_eq!(gba.sysbus.load_8(base + 1, MemoryAccess::NonSeq), 0xaa);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0x5566_aaef);
        assert_eq!(gba.sysbus.load_16(base, MemoryAccess::NonSeq), 0xaa44);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0x5566_aa44);
        assert_eq!(gba.sysbus.load_32(base, MemoryAccess::NonSeq), 0x5566_aa44);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0x5566_aa44);

        gba.sysbus.set_iwram_open_bus_value(0xdead_beef);
        gba.sysbus.store_32(0x0200_0000, 0x1234_5678, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0xdead_beef);
    }

    #[test]
    fn sysbus_instruction_fetches_preserve_data_values_and_bus_timing() {
        let mut gba = test_gba();
        let address = 0x0200_0000;
        gba.sysbus.store_32(address, 0x89ab_cdef, MemoryAccess::NonSeq);

        let start = gba.scheduler.timestamp();
        assert_eq!(gba.sysbus.fetch_16(address, MemoryAccess::NonSeq), 0xcdef);
        assert_eq!(gba.scheduler.timestamp() - start, 3);
        assert_eq!(
            gba.sysbus.cpu_open_bus_latch(),
            CpuOpenBusLatch::from_lanes(Some(0xcdef), None)
        );

        let start = gba.scheduler.timestamp();
        assert_eq!(gba.sysbus.load_16(address, MemoryAccess::NonSeq), 0xcdef);
        assert_eq!(gba.scheduler.timestamp() - start, 3);

        let start = gba.scheduler.timestamp();
        assert_eq!(gba.sysbus.fetch_32(address, MemoryAccess::NonSeq), 0x89ab_cdef);
        assert_eq!(gba.scheduler.timestamp() - start, 6);
        assert_eq!(gba.sysbus.cpu_open_bus_latch(), CpuOpenBusLatch::from_word(Some(0x89ab_cdef)));

        let start = gba.scheduler.timestamp();
        assert_eq!(gba.sysbus.load_32(address, MemoryAccess::NonSeq), 0x89ab_cdef);
        assert_eq!(gba.scheduler.timestamp() - start, 6);
    }

    #[test]
    fn thumb_pipeline_fetches_update_both_iwram_open_bus_lanes() {
        let mut gba = test_gba();
        let address = 0x0300_0000;
        gba.sysbus.store_16(address, 0x1122, MemoryAccess::NonSeq);
        gba.sysbus.store_16(address + 2, 0x3344, MemoryAccess::NonSeq);

        gba.cpu.pc = address;
        gba.cpu.reload_pipeline16();

        assert_eq!(
            gba.sysbus.cpu_open_bus_latch(),
            CpuOpenBusLatch::from_word(Some(0x3344_1122))
        );
        assert_eq!(gba.cpu.get_decoded_opcode() as u16, 0x1122);
        assert_eq!(gba.cpu.get_prefetched_opcode() as u16, 0x3344);
    }

    #[test]
    fn cpu_data_reads_update_the_open_bus_latch_with_width_masking() {
        let mut gba = test_gba();
        let address = 0x0200_0000;
        gba.sysbus.store_32(address, 0x89ab_cdef, MemoryAccess::NonSeq);

        assert_eq!(gba.sysbus.cpu_open_bus_latch(), CpuOpenBusLatch::default());
        assert_eq!(gba.sysbus.load_8(address, MemoryAccess::NonSeq), 0xef);
        assert_eq!(gba.sysbus.cpu_open_bus_latch(), CpuOpenBusLatch::from_word(Some(0xef)));
        assert_eq!(gba.sysbus.load_16(address, MemoryAccess::NonSeq), 0xcdef);
        assert_eq!(gba.sysbus.cpu_open_bus_latch(), CpuOpenBusLatch::from_word(Some(0xcdef)));
        assert_eq!(gba.sysbus.load_32(address, MemoryAccess::NonSeq), 0x89ab_cdef);
        assert_eq!(gba.sysbus.cpu_open_bus_latch(), CpuOpenBusLatch::from_word(Some(0x89ab_cdef)));
    }

    #[test]
    fn disabled_ewram_routes_cpu_and_dma_accesses_to_iwram_backing() {
        let mut gba = test_gba();
        const EWRAM: u32 = 0x0200_0000;
        const IWRAM: u32 = 0x0300_0000;

        // Start with a value in physical EWRAM so the test can prove that
        // disabling the window redirects accesses rather than modifying it.
        gba.sysbus.store_32(EWRAM + 0x100, 0xcafe_babe, MemoryAccess::NonSeq);
        gba.sysbus.store_16(IWRAM + 0x100, 0x1122, MemoryAccess::NonSeq);

        // Disable the 256 KiB EWRAM window (extended WRAM control bit 5).
        gba.sysbus.store_16(0x0400_0800, 0x0000, MemoryAccess::NonSeq);
        assert_eq!(gba.io_devs.extended_waitcnt & (1 << 5), 0);

        // CPU byte, halfword and word writes through the EWRAM aperture
        // must update the corresponding IWRAM physical bytes.
        gba.sysbus.store_8(EWRAM + 0x100, 0xa5, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_8(IWRAM + 0x100, MemoryAccess::NonSeq), 0xa5);

        gba.sysbus.store_16(EWRAM + 0x102, 0xbeef, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(IWRAM + 0x102, MemoryAccess::NonSeq), 0xbeef);
        assert_eq!(gba.sysbus.load_16(EWRAM + 0x102, MemoryAccess::NonSeq), 0xbeef);

        gba.sysbus.store_32(EWRAM + 0x104, 0x1234_5678, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_32(IWRAM + 0x104, MemoryAccess::NonSeq), 0x1234_5678);
        assert_eq!(gba.sysbus.load_32(EWRAM + 0x104, MemoryAccess::NonSeq), 0x1234_5678);

        // The 32 KiB IWRAM backing repeats throughout the complete 16 MiB
        // EWRAM address window, including its physical end boundary.
        gba.sysbus.store_8(EWRAM + 0x7fff, 0x5a, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_8(IWRAM + 0x7fff, MemoryAccess::NonSeq), 0x5a);
        gba.sysbus.store_16(EWRAM + 0x8000, 0x6677, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(IWRAM, MemoryAccess::NonSeq), 0x6677);

        // DMA uses the same backing-store mapping for both source and target.
        gba.sysbus.dma_store_32(1, EWRAM + 0x108, 0xdead_c0de, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_32(IWRAM + 0x108, MemoryAccess::NonSeq), 0xdead_c0de);
        assert_eq!(gba.sysbus.dma_load_32(1, EWRAM + 0x108, MemoryAccess::NonSeq), 0xdead_c0de);

        // The physical EWRAM contents remain untouched while its window is
        // mapped onto IWRAM.
        gba.sysbus.store_16(0x0400_0800, 0x0020, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_32(EWRAM + 0x100, MemoryAccess::NonSeq), 0xcafe_babe);
        assert_eq!(gba.sysbus.load_32(EWRAM + 0x104, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_32(EWRAM + 0x108, MemoryAccess::NonSeq), 0);
    }

    #[test]
    fn cpu_reads_from_write_only_dma_address_registers_use_open_bus() {
        let mut gba = test_gba();
        let prefetched = gba.cpu.get_prefetched_opcode();

        // DMA source and destination registers are write-only. Their
        // halfword reads expose the CPU's open-bus prefetch, not zero or
        // the internal register storage.
        assert_eq!(
            gba.sysbus.load_16(0x0400_00b0, MemoryAccess::NonSeq),
            prefetched as u16
        );
        assert_eq!(
            gba.sysbus.load_16(0x0400_00b2, MemoryAccess::NonSeq),
            (prefetched >> 16) as u16
        );
        assert_eq!(
            gba.sysbus.load_16(0x0400_00b4, MemoryAccess::NonSeq),
            prefetched as u16
        );
        assert_eq!(
            gba.sysbus.load_32(0x0400_00b0, MemoryAccess::NonSeq),
            prefetched
        );
        assert_eq!(
            gba.sysbus.load_32(0x0400_00b4, MemoryAccess::NonSeq),
            prefetched
        );

        // DMA count registers are readable as zero; the control halfword
        // remains independently decoded by the existing register handler.
        assert_eq!(gba.sysbus.load_16(0x0400_00b8, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_32(0x0400_00b8, MemoryAccess::NonSeq), 0);
    }

    #[test]
    fn cpu_byte_reads_from_write_only_dma_registers_use_open_bus() {
        let mut gba = test_gba();
        let prefetched = gba.cpu.get_prefetched_opcode();

        // Both byte lanes of SAD and DAD are write-only. Their byte reads
        // must select the matching lane from the CPU's open-bus word.
        for base in [0x0400_00b0, 0x0400_00b4] {
            for lane in 0..4 {
                assert_eq!(
                    gba.sysbus.load_8(base + lane, MemoryAccess::NonSeq),
                    (prefetched >> (lane * 8)) as u8,
                    "unexpected open-bus byte at {:#010x}",
                    base + lane
                );
            }
        }

        // CNT_L is write-only and reads as zero, including byte accesses.
        assert_eq!(gba.sysbus.load_8(0x0400_00b8, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_8(0x0400_00b9, MemoryAccess::NonSeq), 0);

        // CNT_H remains readable, with its reserved bits masked. Channel 0
        // exposes mask 0xF7E0, so its low byte is 0xE0 and high byte 0xF7.
        gba.io_devs.dmac.channels[0].ctrl.0 = 0xffff;
        assert_eq!(gba.sysbus.load_8(0x0400_00ba, MemoryAccess::NonSeq), 0xe0);
        assert_eq!(gba.sysbus.load_8(0x0400_00bb, MemoryAccess::NonSeq), 0xf7);

        // DMA3 additionally exposes the Game Pak DRQ bit (mask 0xFFE0).
        gba.io_devs.dmac.channels[3].ctrl.0 = 0xffff;
        assert_eq!(gba.sysbus.load_8(0x0400_00de, MemoryAccess::NonSeq), 0xe0);
        assert_eq!(gba.sysbus.load_8(0x0400_00df, MemoryAccess::NonSeq), 0xff);
    }

    #[test]
    fn sound_bias_is_readable_and_writable_through_sysbus_while_sound_is_disabled() {
        let mut gba = test_gba();
        const SOUNDBIAS: u32 = 0x0400_0088;

        // SOUNDBIAS is R/W and remains accessible with the PSG master switch off.
        assert_eq!(gba.sysbus.load_16(SOUNDBIAS, MemoryAccess::NonSeq), 0x0200);
        gba.sysbus.store_16(SOUNDBIAS, 0xc2ab, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.load_16(SOUNDBIAS, MemoryAccess::NonSeq), 0xc2aa);
        assert_eq!(gba.sysbus.load_8(SOUNDBIAS, MemoryAccess::NonSeq), 0xaa);
        assert_eq!(gba.sysbus.load_8(SOUNDBIAS + 1, MemoryAccess::NonSeq), 0xc2);
    }

    #[test]
    fn unused_io_gap_reads_use_cpu_open_bus_for_all_access_widths() {
        let mut gba = test_gba();
        let prefetched = gba.cpu.get_prefetched_opcode();

        // 0x04000110..=0x0400011F is not assigned to a GBA I/O device.
        // Seed the real CPU pipeline so this checks SysBus open-bus routing,
        // not just the address-classification helper.
        for addr in [0x0400_0110, 0x0400_0114, 0x0400_0118, 0x0400_011c] {
            assert_eq!(
                gba.sysbus.load_32(addr, MemoryAccess::NonSeq),
                prefetched,
                "unused I/O word at {addr:#010x} must expose CPU open bus"
            );
            assert_eq!(
                gba.sysbus.load_16(addr, MemoryAccess::NonSeq),
                prefetched as u16,
                "unused I/O halfword at {addr:#010x} must select the low bus lane"
            );
            assert_eq!(
                gba.sysbus.load_16(addr + 2, MemoryAccess::NonSeq),
                (prefetched >> 16) as u16,
                "unused I/O halfword at {:#010x} must select the high bus lane",
                addr + 2
            );
            for byte_lane in 0..4 {
                assert_eq!(
                    gba.sysbus.load_8(addr + byte_lane, MemoryAccess::NonSeq),
                    (prefetched >> (byte_lane * 8)) as u8,
                    "unused I/O byte at {:#010x} must select the correct open-bus lane",
                    addr + byte_lane
                );
            }
        }

        gba.sysbus.store_16(0x0400_010e, 0xffff, MemoryAccess::NonSeq);
        assert_eq!(
            gba.sysbus.load_16(0x0400_010e, MemoryAccess::NonSeq),
            0x00c7,
            "the adjacent TM3CNT_H register must remain readable with its hardware mask"
        );
    }

    #[test]
    fn documented_unused_io_registers_use_cpu_open_bus() {
        let mut gba = test_gba();
        let prefetched = gba.cpu.get_prefetched_opcode();
        let unused_registers = [
            0x0400_004e, 0x0400_0056, 0x0400_008c, 0x0400_00a8,
            0x0400_00e0, 0x0400_0110, 0x0400_012c,
            0x0400_0138, 0x0400_0144, 0x0400_015c, 0x0400_020a,
            0x0400_0302,
        ];

        for addr in unused_registers {
            let halfword_shift = (addr & 2) * 8;
            assert_eq!(
                gba.sysbus.load_16(addr, MemoryAccess::NonSeq),
                (prefetched >> halfword_shift) as u16,
                "unused I/O halfword {addr:#010x} must expose the addressed bus lane"
            );
            for lane in 0..2 {
                let byte_addr = addr + lane;
                let byte_shift = (byte_addr & 3) * 8;
                assert_eq!(
                    gba.sysbus.load_8(byte_addr, MemoryAccess::NonSeq),
                    (prefetched >> byte_shift) as u8,
                    "unused I/O byte {byte_addr:#010x} must expose the correct bus lane"
                );
            }
        }

        for addr in [
            0x0400_008c, 0x0400_00a8, 0x0400_00e0, 0x0400_0110,
            0x0400_012c, 0x0400_0138, 0x0400_0144, 0x0400_015c,
            0x0400_0180, 0x0400_020c, 0x0400_0304,
        ] {
            assert_eq!(
                gba.sysbus.load_32(addr, MemoryAccess::NonSeq),
                prefetched,
                "unused aligned I/O word {addr:#010x} must expose open bus"
            );
        }

        // Reads of the adjacent implemented registers must remain functional.
        assert_eq!(gba.sysbus.load_16(0x0400_010e, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_16(0x0400_0130, MemoryAccess::NonSeq), 0x03ff);
        assert_eq!(gba.sysbus.load_16(0x0400_0208, MemoryAccess::NonSeq), 0);
        assert_eq!(gba.sysbus.load_8(0x0400_0300, MemoryAccess::NonSeq), 0);
    }

    #[test]
    fn mixed_32bit_io_reads_keep_readable_low_halfword() {
        let mut gba = test_gba();

        gba.sysbus.store_16(0x0400_004c, 0x1234, MemoryAccess::NonSeq);
        assert_eq!(
            gba.sysbus.load_32(0x0400_004c, MemoryAccess::NonSeq),
            0x0000_1234,
            "MOSAIC followed by an unused halfword must retain the readable low half"
        );

        gba.sysbus.store_16(0x0400_0204, 0x1234, MemoryAccess::NonSeq);
        assert_eq!(
            gba.sysbus.load_32(0x0400_0204, MemoryAccess::NonSeq),
            0x0000_1234,
            "WAITCNT followed by an unused halfword must retain the readable low half"
        );

        gba.sysbus.store_8(0x0400_0300, 1, MemoryAccess::NonSeq);
        assert_eq!(
            gba.sysbus.load_32(0x0400_0300, MemoryAccess::NonSeq),
            1,
            "POSTFLG/HALTCNT followed by unused I/O must not become open bus"
        );
    }

    #[test]
    fn documented_zero_read_io_slots_return_zero() {
        let mut gba = test_gba();
        for addr in [0x0400_0136, 0x0400_0142, 0x0400_015a, 0x0400_0206] {
            assert_eq!(
                gba.sysbus.load_16(addr, MemoryAccess::NonSeq),
                0,
                "documented zero-read I/O slot {addr:#010x}"
            );
        }
    }

    #[test]
    fn wave_ram_sysbus_access_targets_the_bank_not_currently_played() {
        let mut gba = test_gba();
        const SOUNDCNT_X: u32 = 0x0400_0084;
        const SOUND3CNT_L: u32 = 0x0400_0070;
        const WAVE_RAM: u32 = 0x0400_0090;

        gba.sysbus.store_16(SOUNDCNT_X, 0x0080, MemoryAccess::NonSeq);

        // Bank 0 is selected for playback, so CPU accesses target bank 1.
        gba.sysbus.store_16(SOUND3CNT_L, 0x0000, MemoryAccess::NonSeq);
        gba.sysbus.store_16(WAVE_RAM, 0x3344, MemoryAccess::NonSeq);

        // Select bank 1 for playback; accesses now target bank 0.
        gba.sysbus.store_16(SOUND3CNT_L, 0x0040, MemoryAccess::NonSeq);
        gba.sysbus.store_16(WAVE_RAM, 0x1122, MemoryAccess::NonSeq);
        assert_eq!(
            gba.sysbus.load_16(WAVE_RAM, MemoryAccess::NonSeq),
            0x1122
        );

        // Switching playback back to bank 0 exposes the independent bank 1.
        gba.sysbus.store_16(SOUND3CNT_L, 0x0000, MemoryAccess::NonSeq);
        assert_eq!(
            gba.sysbus.load_16(WAVE_RAM, MemoryAccess::NonSeq),
            0x3344
        );
    }

    #[test]
    fn cpu_byte_read_from_haltcnt_uses_open_bus_but_postflg_is_readable() {
        let mut gba = test_gba();
        const EXEC_ADDR: u32 = 0x0300_0100;

        // Put a distinctive ARM instruction in the pipeline so HALTCNT's
        // open-bus byte cannot accidentally match its internal zero readback.
        gba.sysbus.store_32(EXEC_ADDR, 0xe1a0_0000, MemoryAccess::NonSeq);
        gba.sysbus.store_32(EXEC_ADDR + 4, 0xe1a0_1234, MemoryAccess::NonSeq);
        gba.cpu.pc = EXEC_ADDR;
        gba.cpu.reload_pipeline32();
        let prefetched = gba.cpu.get_prefetched_opcode();
        let expected_haltcnt = (prefetched >> 8) as u8;
        assert_ne!(expected_haltcnt, 0, "test instruction must expose a nonzero HALTCNT lane");

        assert_eq!(
            gba.sysbus.load_8(0x0400_0301, MemoryAccess::NonSeq),
            expected_haltcnt,
            "HALTCNT byte reads must use the CPU open-bus lane"
        );
        assert_eq!(
            gba.sysbus.load_8(0x0400_0300, MemoryAccess::NonSeq),
            gba.io_devs.post_boot_flag as u8,
            "POSTFLG remains a readable byte register"
        );
    }

    #[test]
    fn cpu_reads_from_write_only_video_registers_use_open_bus() {
        let mut gba = test_gba();
        let prefetched = gba.cpu.get_prefetched_opcode();

        // Seed device state with values that must never leak through CPU
        // reads of registers documented as write-only.
        gba.io_devs.gpu.bg_hofs[0] = 0xaaaa;
        gba.io_devs.gpu.bg_vofs[0] = 0xbbbb;
        gba.io_devs.gpu.bg_aff[0].pa = 0x1234;
        gba.io_devs.gpu.bg_aff[0].pb = 0x5678;

        // Both halfwords of these words are write-only. Word reads expose
        // the prefetched instruction, not the internal PPU register state.
        for addr in [
            0x0400_0010,
            0x0400_0020,
            0x0400_0028,
            0x0400_0030,
            0x0400_0038,
            0x0400_0040,
            0x0400_0044,
            0x0400_00a0,
            0x0400_00a4,
        ] {
            assert_eq!(
                gba.sysbus.load_32(addr, MemoryAccess::NonSeq),
                prefetched,
                "unexpected write-only I/O word read at {addr:#010x}"
            );
        }

        // Halfword and byte reads must preserve the address-selected lane.
        assert_eq!(
            gba.sysbus.load_16(0x0400_0010, MemoryAccess::NonSeq),
            prefetched as u16
        );
        assert_eq!(
            gba.sysbus.load_16(0x0400_0012, MemoryAccess::NonSeq),
            (prefetched >> 16) as u16
        );
        assert_eq!(
            gba.sysbus.load_8(0x0400_0011, MemoryAccess::NonSeq),
            (prefetched >> 8) as u8
        );
        assert_eq!(
            gba.sysbus.load_8(0x0400_0013, MemoryAccess::NonSeq),
            (prefetched >> 24) as u8
        );

        // MOSAIC and BLDY each share a 32-bit fragment with an unused upper
        // halfword, so those complete fragments also behave as open bus.
        assert_eq!(
            gba.sysbus.load_32(0x0400_004c, MemoryAccess::NonSeq),
            prefetched
        );
        assert_eq!(
            gba.sysbus.load_32(0x0400_0054, MemoryAccess::NonSeq),
            prefetched
        );
        assert_eq!(
            gba.sysbus.load_16(0x0400_004c, MemoryAccess::NonSeq),
            prefetched as u16
        );
        assert_eq!(
            gba.sysbus.load_8(0x0400_004d, MemoryAccess::NonSeq),
            (prefetched >> 8) as u8
        );
        assert_eq!(
            gba.sysbus.load_16(0x0400_0054, MemoryAccess::NonSeq),
            prefetched as u16
        );

        // Direct Sound FIFO ports are write-only at all supported read
        // widths, even though their internal queues contain real samples.
        assert_eq!(
            gba.sysbus.load_16(0x0400_00a0, MemoryAccess::NonSeq),
            prefetched as u16
        );
        assert_eq!(
            gba.sysbus.load_16(0x0400_00a2, MemoryAccess::NonSeq),
            (prefetched >> 16) as u16
        );
        assert_eq!(
            gba.sysbus.load_8(0x0400_00a7, MemoryAccess::NonSeq),
            (prefetched >> 24) as u8
        );
    }

    fn test_gba_with_sram(save_path: Option<&std::path::Path>) -> GameBoyAdvance {
        let mut rom = vec![0; 0x200];
        rom[0xa0..0xac].copy_from_slice(b"SRAM TEST   ");
        rom[0xac..0xb0].copy_from_slice(b"SRAM");
        rom[0xb0..0xb2].copy_from_slice(b"01");
        rom[0xb2] = 0x96;

        let builder = GamepakBuilder::new().buffer(&rom).with_sram();
        let builder = if let Some(path) = save_path {
            builder.save_path(path)
        } else {
            builder.without_backup_to_file()
        };
        let cartridge = builder.build().expect("minimal SRAM test ROM should load");

        GameBoyAdvance::new(vec![0; 0x4000].into_boxed_slice(), cartridge, NullAudio::new())
    }

    fn test_gba_with_flash64k(save_path: Option<&std::path::Path>) -> GameBoyAdvance {
        let mut rom = vec![0; 0x200];
        rom[0xa0..0xac].copy_from_slice(b"FLASH TEST  ");
        rom[0xac..0xb0].copy_from_slice(b"FLSH");
        rom[0xb0..0xb2].copy_from_slice(b"01");
        rom[0xb2] = 0x96;
        let builder = GamepakBuilder::new().buffer(&rom).with_flash64k();
        let builder = if let Some(path) = save_path {
            builder.save_path(path)
        } else {
            builder.without_backup_to_file()
        };
        let cartridge = builder
            .build()
            .expect("minimal Flash test ROM should load");

        GameBoyAdvance::new(vec![0; 0x4000].into_boxed_slice(), cartridge, NullAudio::new())
    }

    fn test_gba_with_flash128k(save_path: Option<&std::path::Path>) -> GameBoyAdvance {
        let mut rom = vec![0; 0x200];
        rom[0xa0..0xac].copy_from_slice(b"FLASH 128K  ");
        rom[0xac..0xb0].copy_from_slice(b"FL12");
        rom[0xb0..0xb2].copy_from_slice(b"01");
        rom[0xb2] = 0x96;
        let builder = GamepakBuilder::new().buffer(&rom).with_flash128k();
        let builder = if let Some(path) = save_path {
            builder.save_path(path)
        } else {
            builder.without_backup_to_file()
        };
        let cartridge = builder
            .build()
            .expect("minimal 128 KiB Flash test ROM should load");

        GameBoyAdvance::new(vec![0; 0x4000].into_boxed_slice(), cartridge, NullAudio::new())
    }

    fn test_gba_with_eeprom() -> GameBoyAdvance {
        test_gba_with_eeprom_save_path(None)
    }

    fn test_gba_with_eeprom_save_path(save_path: Option<&std::path::Path>) -> GameBoyAdvance {
        test_gba_with_eeprom_rom_size(0x200, save_path)
    }

    fn test_gba_with_eeprom_rom_size(
        rom_size: usize,
        save_path: Option<&std::path::Path>,
    ) -> GameBoyAdvance {
        let mut rom = vec![0; rom_size.max(0x200)];
        rom[0xa0..0xac].copy_from_slice(b"EEPROM TEST ");
        rom[0xac..0xb0].copy_from_slice(b"EPRM");
        rom[0xb0..0xb2].copy_from_slice(b"01");
        rom[0xb2] = 0x96;
        let builder = GamepakBuilder::new().buffer(&rom).with_eeprom();
        let builder = if let Some(path) = save_path {
            builder.save_path(path)
        } else {
            builder.without_backup_to_file()
        };
        let cartridge = builder
            .build()
            .expect("minimal EEPROM test ROM should load");

        GameBoyAdvance::new(vec![0; 0x4000].into_boxed_slice(), cartridge, NullAudio::new())
    }

    fn start_dma3(
        gba: &mut GameBoyAdvance,
        source: u32,
        destination: u32,
        count: u16,
        control: u16,
    ) {
        gba.io_devs.dmac.write_16(3, 0, source as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(3, 2, (source >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(3, 4, destination as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(3, 6, (destination >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(3, 8, count, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(3, 10, control | (1 << 15), &mut gba.scheduler);

        gba.scheduler.update(3);
        assert!(!gba.handle_events());
        assert!(gba.io_devs.dmac.is_active());
    }

    fn finish_dma3(gba: &mut GameBoyAdvance, units: u16) {
        for _ in 0..units {
            gba.single_step();
        }
    }

    fn run_dma3(
        gba: &mut GameBoyAdvance,
        source: u32,
        destination: u32,
        count: u16,
        control: u16,
    ) {
        start_dma3(gba, source, destination, count, control);
        finish_dma3(gba, count);
        assert!(!gba.io_devs.dmac.is_active());
    }

    fn eeprom_write_request(block: usize, payload: [u8; 8]) -> Vec<u16> {
        let mut bits = vec![0; 73];
        bits[0] = 1;
        bits[1] = 0;
        for bit in 0..6 {
            bits[2 + bit] = ((block >> (5 - bit)) & 1) as u16;
        }
        for (byte_index, byte) in payload.into_iter().enumerate() {
            for bit in 0..8 {
                bits[8 + byte_index * 8 + bit] = ((byte >> (7 - bit)) & 1) as u16;
            }
        }
        bits
    }

    fn eeprom_read_request(block: usize) -> Vec<u16> {
        let mut bits = vec![0; 9];
        bits[0] = 1;
        bits[1] = 1;
        for bit in 0..6 {
            bits[2 + bit] = ((block >> (5 - bit)) & 1) as u16;
        }
        bits
    }

    fn eeprom_write_request_8k(block: usize, payload: [u8; 8]) -> Vec<u16> {
        let mut bits = vec![0; 81];
        bits[0] = 1;
        bits[1] = 0;
        for bit in 0..14 {
            bits[2 + bit] = ((block >> (13 - bit)) & 1) as u16;
        }
        for (byte_index, byte) in payload.into_iter().enumerate() {
            for bit in 0..8 {
                bits[16 + byte_index * 8 + bit] = ((byte >> (7 - bit)) & 1) as u16;
            }
        }
        bits
    }

    fn eeprom_read_request_8k(block: usize) -> Vec<u16> {
        let mut bits = vec![0; 17];
        bits[0] = 1;
        bits[1] = 1;
        for bit in 0..14 {
            bits[2 + bit] = ((block >> (13 - bit)) & 1) as u16;
        }
        bits
    }

    #[test]
    fn dma3_detects_eeprom_when_incrementing_destination_enters_mapped_window() {
        use crate::cartridge::BackupMedia;

        let mut gba = test_gba_with_eeprom();
        let source = 0x0200_0000;
        let request = eeprom_read_request(0);
        for (index, bit) in request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }

        // The DMA starts just before WS2. Its final halfword reaches the
        // EEPROM mapping; detection must use the original 9-unit count and
        // must not be permanently marked complete by the first out-of-window
        // units.
        run_dma3(
            &mut gba,
            source,
            0x0cff_fff0,
            request.len() as u16,
            0, // increment source and destination across the WS2 boundary
        );

        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom) if !eeprom.is_awaiting_size_detection()
        ));
    }

    #[test]
    fn dma3_only_detects_eeprom_inside_large_roms_mapped_window() {
        use crate::cartridge::{BackupMedia, EEPROM_BASE_ADDR};

        let mut gba = test_gba_with_eeprom_rom_size(16 * 1024 * 1024 + 1, None);
        let source = 0x0200_0000;
        let request = eeprom_read_request(0);
        for (index, bit) in request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }

        // A large ROM occupies the lower part of WS2; this address is not
        // mapped to EEPROM and must not lock in a guessed chip geometry.
        run_dma3(&mut gba, source, 0x0d00_0000, request.len() as u16, 1 << 6);
        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom) if eeprom.is_awaiting_size_detection()
        ));

        // The final 256 bytes are the actual EEPROM window for ROMs > 16 MiB.
        run_dma3(
            &mut gba,
            source,
            EEPROM_BASE_ADDR,
            request.len() as u16,
            1 << 6,
        );
        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom) if !eeprom.is_awaiting_size_detection()
        ));
    }

    #[test]
    fn dma3_32bit_transfers_do_not_trigger_eeprom_size_detection() {
        use crate::cartridge::{BackupMedia, EEPROM_BASE_ADDR};

        let mut gba = test_gba_with_eeprom();
        let source = 0x0200_0000;
        let destination = 0x0200_0400;

        for index in 0..73 {
            gba.sysbus.store_32(
                source + index * 4,
                0xa500_0000 | index,
                MemoryAccess::NonSeq,
            );
        }

        // EEPROM serial commands are halfword transfers. A 32-bit DMA3
        // access must not be interpreted as a chip-size detection request.
        run_dma3(
            &mut gba,
            source,
            EEPROM_BASE_ADDR,
            73,
            (1 << 6) | (1 << 10),
        );
        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom) if eeprom.is_awaiting_size_detection()
        ));

        run_dma3(
            &mut gba,
            EEPROM_BASE_ADDR,
            destination,
            68,
            (1 << 8) | (1 << 10),
        );
        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom) if eeprom.is_awaiting_size_detection()
        ));
    }

    #[test]
    fn dma3_detects_eeprom_and_round_trips_a_page_through_the_real_bus() {
        use crate::cartridge::EEPROM_BASE_ADDR;

        let mut gba = test_gba_with_eeprom();
        let write_source = 0x0200_0000;
        let read_request_source = 0x0200_0200;
        let readback_destination = 0x0200_0400;
        let payload = *b"DMA3-EEP";
        let block = 3usize;

        let write_request = eeprom_write_request(block, payload);
        for (index, bit) in write_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                write_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }

        // DMA3 sends a 73-halfword write transaction. The transfer length
        // identifies the 512-byte EEPROM before the serial bits are clocked.
        run_dma3(
            &mut gba,
            write_source,
            EEPROM_BASE_ADDR,
            write_request.len() as u16,
            1 << 6, // fixed EEPROM destination
        );

        let read_request = eeprom_read_request(block);
        for (index, bit) in read_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                read_request_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }

        // Issue READ command, then clock its four dummy bits and 64 data bits
        // back through a second real DMA3 transaction.
        run_dma3(
            &mut gba,
            read_request_source,
            EEPROM_BASE_ADDR,
            read_request.len() as u16,
            1 << 6, // fixed EEPROM destination
        );
        run_dma3(
            &mut gba,
            EEPROM_BASE_ADDR,
            readback_destination,
            68,
            1 << 8, // fixed EEPROM source
        );

        let mut actual = [0u8; 8];
        for (byte_index, byte) in actual.iter_mut().enumerate() {
            for bit in 0..8 {
                let value = gba.sysbus.load_16(
                    readback_destination + (4 + byte_index as u32 * 8 + bit) * 2,
                    MemoryAccess::NonSeq,
                );
                *byte = (*byte << 1) | (value as u8 & 1);
            }
        }

        assert_eq!(actual, payload);
        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            crate::cartridge::BackupMedia::Eeprom(_)
        ));
    }

    #[test]
    fn dma3_detects_8k_eeprom_and_round_trips_a_high_address_page() {
        use crate::cartridge::EEPROM_BASE_ADDR;

        let mut gba = test_gba_with_eeprom();
        let write_source = 0x0200_0000;
        let read_request_source = 0x0200_0300;
        let readback_destination = 0x0200_0500;
        let payload = *b"EEPROM-8";
        let block = 0x0234usize;

        let write_request = eeprom_write_request_8k(block, payload);
        for (index, bit) in write_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                write_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }

        // An 81-halfword DMA3 write identifies the 8 KiB EEPROM and carries
        // all fourteen address bits before the 64-bit page payload.
        run_dma3(
            &mut gba,
            write_source,
            EEPROM_BASE_ADDR,
            write_request.len() as u16,
            1 << 6,
        );

        let read_request = eeprom_read_request_8k(block);
        for (index, bit) in read_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                read_request_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }
        run_dma3(
            &mut gba,
            read_request_source,
            EEPROM_BASE_ADDR,
            read_request.len() as u16,
            1 << 6,
        );
        run_dma3(
            &mut gba,
            EEPROM_BASE_ADDR,
            readback_destination,
            68,
            1 << 8,
        );

        let mut actual = [0u8; 8];
        for (byte_index, byte) in actual.iter_mut().enumerate() {
            for bit in 0..8 {
                let value = gba.sysbus.load_16(
                    readback_destination + (4 + byte_index as u32 * 8 + bit) * 2,
                    MemoryAccess::NonSeq,
                );
                *byte = (*byte << 1) | (value as u8 & 1);
            }
        }

        assert_eq!(actual, payload);
        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            crate::cartridge::BackupMedia::Eeprom(_)
        ));
    }

    #[test]
    fn save_state_restores_in_memory_sram_contents() {
        let mut gba = test_gba_with_sram(None);
        let save_address = 0x0e00_0017;

        gba.sysbus.store_8(save_address, 0x42, MemoryAccess::NonSeq);
        let state = gba.save_state().expect("save state should encode");
        gba.sysbus.store_8(save_address, 0x99, MemoryAccess::NonSeq);

        gba.restore_state(&state)
            .expect("save state should restore");

        assert_eq!(
            gba.sysbus.load_8(save_address, MemoryAccess::NonSeq),
            0x42
        );
    }

    #[test]
    fn from_saved_state_never_writes_to_the_serialized_backup_path() {
        let untrusted_path = test_save_path("constructor-untrusted-path");
        let sentinel = b"keep this unrelated file unchanged";
        let mut source = test_gba_with_sram(Some(&untrusted_path));
        source.sysbus.store_8(0x0e00_0017, 0x42, MemoryAccess::NonSeq);
        std::fs::write(&untrusted_path, sentinel).unwrap();
        let state = source.save_state().expect("save state should encode");
        let rom = source.sysbus.cartridge.get_rom_bytes().to_vec().into_boxed_slice();

        let mut restored = GameBoyAdvance::from_saved_state(
            &state,
            vec![0; 0x4000].into_boxed_slice(),
            rom,
            NullAudio::new(),
        )
        .expect("save state should restore against its supplied ROM");

        assert_eq!(restored.get_game_code(), "SRAM");
        assert_eq!(
            restored.sysbus.load_8(0x0e00_0017, MemoryAccess::NonSeq),
            0x42,
            "the backup snapshot must be restored into detached in-memory storage",
        );
        assert_eq!(std::fs::read(&untrusted_path).unwrap(), sentinel);
        std::fs::remove_file(untrusted_path).unwrap();
    }

    #[test]
    fn from_saved_state_rejects_a_different_rom_before_constructing_machine() {
        let source = test_gba_with_sram(None);
        let state = source.save_state().expect("save state should encode");
        let other_rom = test_gba().sysbus.cartridge.get_rom_bytes().to_vec().into_boxed_slice();

        assert!(matches!(
            GameBoyAdvance::from_saved_state(
                &state,
                vec![0; 0x4000].into_boxed_slice(),
                other_rom,
                NullAudio::new(),
            ),
            Err(bincode::error::DecodeError::Other(
                "save state belongs to a different GBA cartridge"
            ))
        ));
    }

    #[test]
    fn save_state_from_a_different_cartridge_is_rejected_before_mutation() {
        let source = test_gba_with_sram(None);
        let state = source.save_state().expect("save state should encode");
        let mut target = test_gba();
        let original_game_code = target.sysbus.cartridge.header.game_code.clone();

        assert!(matches!(
            target.restore_state(&state),
            Err(bincode::error::DecodeError::Other(
                "save state belongs to a different GBA cartridge"
            ))
        ));
        assert_eq!(target.sysbus.cartridge.header.game_code, original_game_code);
    }

    #[test]
    fn save_state_with_different_backup_media_is_rejected_before_mutation() {
        let source = test_gba_with_sram(None);
        let state = source.save_state().expect("save state should encode");
        let mut target = test_gba();
        // Keep the game-code check equal to exercise the independent media check.
        target.sysbus.cartridge.header.game_code =
            source.sysbus.cartridge.header.game_code.clone();

        assert!(matches!(
            target.restore_state(&state),
            Err(bincode::error::DecodeError::Other(
                "save state backup media does not match the active cartridge"
            ))
        ));
        assert!(matches!(
            &target.sysbus.cartridge.backup,
            crate::cartridge::BackupMedia::Undetected
        ));
    }

    #[test]
    fn incompatible_backup_snapshot_is_rejected_before_machine_mutation() {
        let source = test_gba_with_sram(None);
        let state = source.save_state().expect("save state should encode");
        let mut decoded = decode_save_state(&state).expect("save state should decode");
        decoded.backup_save_snapshot = Some(vec![0x55; 4]);
        let malformed = bincode::serde::encode_to_vec(&*decoded, CONFIG)
            .expect("malformed snapshot fixture should encode");

        let mut target = test_gba_with_sram(None);
        target.sysbus.store_8(0x0e00_0017, 0xa5, MemoryAccess::NonSeq);
        assert!(matches!(
            target.restore_state(&malformed),
            Err(bincode::error::DecodeError::Other(
                "save state cartridge backup snapshot is incompatible"
            ))
        ));
        assert_eq!(
            target.sysbus.load_8(0x0e00_0017, MemoryAccess::NonSeq),
            0xa5,
            "a rejected snapshot must not mutate the active cartridge save",
        );
    }

    #[test]
    fn restore_state_resumes_an_in_flight_eeprom_dma3_transfer() {
        use crate::cartridge::BackupMedia;

        let path = test_save_path("restore-mid-eeprom-dma");
        let mut gba = test_gba_with_eeprom_save_path(Some(&path));
        let block = 3;
        let payload = [0x31, 0x42, 0x53, 0x64, 0x75, 0x86, 0x97, 0xa8];
        let request = eeprom_write_request(block, payload);
        let source_address = 0x0200_0400;
        for (index, bit) in request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                source_address + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }

        start_dma3(
            &mut gba,
            source_address,
            crate::cartridge::EEPROM_BASE_ADDR,
            request.len() as u16,
            1 << 6,
        );
        let completed_units = 20;
        for _ in 0..completed_units {
            gba.single_step();
        }
        assert!(gba.io_devs.dmac.is_active());

        let state = gba.save_state().expect("mid-transfer state should encode");
        let remaining_units = request.len() as u16 - completed_units;
        finish_dma3(&mut gba, remaining_units);
        assert!(!gba.io_devs.dmac.is_active());

        let expected = match &gba.sysbus.cartridge.backup {
            BackupMedia::Eeprom(eeprom) => eeprom.save_snapshot(),
            _ => panic!("test cartridge must use EEPROM backup"),
        };
        assert_eq!(&expected[block * 8..block * 8 + 8], &payload);

        gba.restore_state(&state)
            .expect("mid-transfer EEPROM state should restore");
        assert!(
            gba.io_devs.dmac.is_active(),
            "the saved DMA3 cursor must resume with the remaining transfer units",
        );
        finish_dma3(&mut gba, remaining_units);
        assert!(!gba.io_devs.dmac.is_active());

        let actual = match &gba.sysbus.cartridge.backup {
            BackupMedia::Eeprom(eeprom) => eeprom.save_snapshot(),
            _ => panic!("test cartridge must retain EEPROM backup"),
        };
        assert_eq!(actual, expected);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            expected,
            "the resumed EEPROM transfer must persist the same bytes",
        );

        drop(gba);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn restoring_pre_detection_eeprom_state_preserves_pending_8k_detection() {
        use crate::cartridge::BackupMedia;

        let source = test_gba_with_eeprom();
        let state = source.save_state().expect("pre-detection state should encode");
        let path = test_save_path("restore-pending-eeprom-detection");
        let mut target = test_gba_with_eeprom_save_path(Some(&path));

        // Advance the active instance to 8-KiB EEPROM geometry before loading
        // the earlier state, reproducing a restore across a later detection.
        let detection_request = eeprom_read_request_8k(0);
        let source_address = 0x0200_0200;
        for (index, bit) in detection_request.iter().copied().enumerate() {
            target.sysbus.store_16(
                source_address + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }
        run_dma3(
            &mut target,
            source_address,
            crate::cartridge::EEPROM_BASE_ADDR,
            detection_request.len() as u16,
            1 << 6,
        );
        assert!(matches!(
            &target.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom) if !eeprom.is_awaiting_size_detection()
        ));

        target
            .restore_state(&state)
            .expect("pre-detection EEPROM state should restore");
        assert!(matches!(
            &target.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom)
                if eeprom.is_awaiting_size_detection()
                    && eeprom.save_snapshot().len() == 512
        ));
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            512,
            "restoring the pre-detection snapshot must restore its 512-byte geometry",
        );

        // The next valid 8-KiB DMA must still be able to identify the larger chip.
        run_dma3(
            &mut target,
            source_address,
            crate::cartridge::EEPROM_BASE_ADDR,
            detection_request.len() as u16,
            1 << 6,
        );
        assert!(matches!(
            &target.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom)
                if !eeprom.is_awaiting_size_detection()
                    && eeprom.save_snapshot().len() == 8192
        ));

        drop(target);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn newly_created_save_states_do_not_embed_host_backup_paths() {
        let path = test_save_path("save-state-path-redaction");
        let gba = test_gba_with_sram(Some(&path));
        let state = gba.save_state().expect("save state should encode");
        assert!(
            state.len() <= MAX_SAVE_STATE_SIZE,
            "the encoder must never produce a state that the decoder rejects by size",
        );
        let path_bytes = path.to_string_lossy();

        assert!(
            !state
                .windows(path_bytes.len())
                .any(|window| window == path_bytes.as_bytes()),
            "save-state bytes must not disclose the host .sav path",
        );

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn restoring_save_state_never_writes_to_its_serialized_backup_path() {
        let untrusted_path = test_save_path("untrusted-backup-path");
        let active_path = test_save_path("active-backup-path");
        let sentinel = b"preserve unrelated file";

        let source = test_gba_with_sram(Some(&untrusted_path));
        std::fs::write(&untrusted_path, sentinel).unwrap();
        let state = source.save_state().expect("save state should encode");

        let mut target = test_gba_with_sram(Some(&active_path));
        target
            .restore_state(&state)
            .expect("save state should restore");

        assert_eq!(
            std::fs::read(&untrusted_path).unwrap(),
            sentinel,
            "a serialized path must never be opened or modified",
        );
        assert_eq!(
            std::fs::read(&active_path).unwrap(),
            vec![0xff; 0x8000],
            "snapshot bytes must be restored through the active cartridge save handle",
        );

        std::fs::remove_file(untrusted_path).unwrap();
        std::fs::remove_file(active_path).unwrap();
    }

    #[test]
    fn save_state_restores_persistent_sram_snapshot_to_memory_and_disk() {
        let path = test_save_path("sram-state");
        let _ = std::fs::remove_file(&path);
        let mut gba = test_gba_with_sram(Some(&path));
        let save_address = 0x0e00_0029;
        let save_offset = (save_address & 0x7fff) as usize;

        gba.sysbus.store_8(save_address, 0x37, MemoryAccess::NonSeq);
        let state = gba.save_state().expect("save state should encode");
        gba.sysbus.store_8(save_address, 0xa6, MemoryAccess::NonSeq);
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0xa6);

        gba.restore_state(&state)
            .expect("save state should restore");

        assert_eq!(
            gba.sysbus.load_8(save_address, MemoryAccess::NonSeq),
            0x37
        );
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x37);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn save_state_restores_flash64k_contents() {
        use crate::cartridge::BackupMedia;

        fn program(gba: &mut GameBoyAdvance, address: u32, value: u8) {
            let BackupMedia::Flash(flash) = &mut gba.sysbus.cartridge.backup else {
                panic!("test cartridge must use Flash");
            };
            flash.write(0x0e00_5555, 0xaa);
            flash.write(0x0e00_2aaa, 0x55);
            flash.write(0x0e00_5555, 0xa0);
            flash.write(address, value);
        }

        let path = test_save_path("flash-state");
        let _ = std::fs::remove_file(&path);
        let mut gba = test_gba_with_flash64k(Some(&path));
        let address = 0x0e00_1234;
        let save_offset = (address & 0xffff) as usize;

        program(&mut gba, address, 0x42);
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x42);
        let state = gba.save_state().expect("save state should encode");
        program(&mut gba, address, 0x00);
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x00);
        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Flash(flash) if flash.read(address) == 0x00
        ));

        gba.restore_state(&state)
            .expect("save state should restore");

        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Flash(flash) if flash.read(address) == 0x42
        ));
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x42);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn save_state_restores_flash128k_second_bank_to_memory_and_disk() {
        use crate::cartridge::BackupMedia;

        fn select_bank(gba: &mut GameBoyAdvance, bank: u8) {
            let BackupMedia::Flash(flash) = &mut gba.sysbus.cartridge.backup else {
                panic!("test cartridge must use Flash");
            };
            flash.write(0x0e00_5555, 0xaa);
            flash.write(0x0e00_2aaa, 0x55);
            flash.write(0x0e00_5555, 0xb0);
            flash.write(0x0e00_0000, bank);
        }

        fn program(gba: &mut GameBoyAdvance, bank: u8, address: u32, value: u8) {
            select_bank(gba, bank);
            let BackupMedia::Flash(flash) = &mut gba.sysbus.cartridge.backup else {
                unreachable!();
            };
            flash.write(0x0e00_5555, 0xaa);
            flash.write(0x0e00_2aaa, 0x55);
            flash.write(0x0e00_5555, 0xa0);
            flash.write(address, value);
        }

        let path = test_save_path("flash128-state");
        let _ = std::fs::remove_file(&path);
        let mut gba = test_gba_with_flash128k(Some(&path));
        let address = 0x0e00_1234;
        let save_offset = 0x1_0000 + (address & 0xffff) as usize;

        program(&mut gba, 1, address, 0x42);
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x42);
        let state = gba.save_state().expect("save state should encode");

        program(&mut gba, 1, address, 0x00);
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x00);

        gba.restore_state(&state)
            .expect("save state should restore");

        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Flash(flash) if flash.read(address) == 0x42
        ));
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x42);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn save_state_restores_eeprom_contents_after_a_later_dma_write() {
        use crate::cartridge::{BackupMedia, EEPROM_BASE_ADDR};

        let path = test_save_path("eeprom-state");
        let _ = std::fs::remove_file(&path);
        let mut gba = test_gba_with_eeprom_save_path(Some(&path));
        let write_source = 0x0200_0000;
        let read_request_source = 0x0200_0200;
        let readback_destination = 0x0200_0400;
        let block = 2usize;
        let original = *b"STATE-OK";
        let changed = *b"STATE-NO";

        let write_request = eeprom_write_request(block, original);
        for (index, bit) in write_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                write_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }
        run_dma3(
            &mut gba,
            write_source,
            EEPROM_BASE_ADDR,
            write_request.len() as u16,
            1 << 6,
        );

        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Eeprom(_)
        ));
        assert_eq!(&std::fs::read(&path).unwrap()[block * 8..block * 8 + 8], &original);
        let state = gba.save_state().expect("save state should encode");

        let changed_request = eeprom_write_request(block, changed);
        for (index, bit) in changed_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                write_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }
        run_dma3(
            &mut gba,
            write_source,
            EEPROM_BASE_ADDR,
            changed_request.len() as u16,
            1 << 6,
        );
        assert_eq!(&std::fs::read(&path).unwrap()[block * 8..block * 8 + 8], &changed);

        gba.restore_state(&state)
            .expect("save state should restore");

        let read_request = eeprom_read_request(block);
        for (index, bit) in read_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                read_request_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }
        run_dma3(
            &mut gba,
            read_request_source,
            EEPROM_BASE_ADDR,
            read_request.len() as u16,
            1 << 6,
        );
        run_dma3(
            &mut gba,
            EEPROM_BASE_ADDR,
            readback_destination,
            68,
            1 << 8,
        );

        let mut actual = [0u8; 8];
        for (byte_index, byte) in actual.iter_mut().enumerate() {
            for bit in 0..8 {
                let value = gba.sysbus.load_16(
                    readback_destination + (4 + byte_index as u32 * 8 + bit) * 2,
                    MemoryAccess::NonSeq,
                );
                *byte = (*byte << 1) | (value as u8 & 1);
            }
        }

        assert_eq!(actual, original);
        assert_eq!(&std::fs::read(&path).unwrap()[block * 8..block * 8 + 8], &original);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn from_saved_state_restores_sram_snapshot_without_writing_host_save_file() {
        use crate::cartridge::BackupMedia;

        let path = test_save_path("from-state-sram");
        let _ = std::fs::remove_file(&path);
        let mut gba = test_gba_with_sram(Some(&path));
        let address = 0x0e00_0123;

        gba.sysbus.store_8(address, 0x42, MemoryAccess::NonSeq);
        assert_eq!(std::fs::read(&path).unwrap()[0x123], 0x42);
        let state = gba.save_state().expect("save state should encode");

        gba.sysbus.store_8(address, 0x00, MemoryAccess::NonSeq);
        assert_eq!(std::fs::read(&path).unwrap()[0x123], 0x00);

        let mut rom = vec![0; 0x200];
        rom[0xa0..0xac].copy_from_slice(b"SRAM TEST   ");
        rom[0xac..0xb0].copy_from_slice(b"SRAM");
        rom[0xb0..0xb2].copy_from_slice(b"01");
        rom[0xb2] = 0x96;

        let restored = GameBoyAdvance::from_saved_state(
            &state,
            vec![0; 0x4000].into_boxed_slice(),
            rom.into_boxed_slice(),
            NullAudio::new(),
        )
        .expect("saved state should reconstruct a GBA instance");

        assert!(matches!(
            &restored.sysbus.cartridge.backup,
            BackupMedia::Sram(memory) if memory.bytes()[0x123] == 0x42
        ));
        // from_saved_state has no host save-path parameter; the serialized
        // path is untrusted and must not overwrite the source game's .sav.
        assert_eq!(std::fs::read(&path).unwrap()[0x123], 0x00);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn from_saved_state_restores_flash_snapshot_without_writing_host_save_file() {
        use crate::cartridge::BackupMedia;

        fn program(gba: &mut GameBoyAdvance, address: u32, value: u8) {
            let BackupMedia::Flash(flash) = &mut gba.sysbus.cartridge.backup else {
                panic!("test cartridge must use Flash");
            };
            flash.write(0x0e00_5555, 0xaa);
            flash.write(0x0e00_2aaa, 0x55);
            flash.write(0x0e00_5555, 0xa0);
            flash.write(address, value);
        }

        let path = test_save_path("from-state-flash");
        let _ = std::fs::remove_file(&path);
        let mut gba = test_gba_with_flash64k(Some(&path));
        let address = 0x0e00_1234;
        let save_offset = (address & 0xffff) as usize;

        program(&mut gba, address, 0x42);
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x42);
        let state = gba.save_state().expect("save state should encode");

        program(&mut gba, address, 0x00);
        assert_eq!(std::fs::read(&path).unwrap()[save_offset], 0x00);

        let mut rom = vec![0; 0x200];
        rom[0xa0..0xac].copy_from_slice(b"FLASH TEST  ");
        rom[0xac..0xb0].copy_from_slice(b"FLSH");
        rom[0xb0..0xb2].copy_from_slice(b"01");
        rom[0xb2] = 0x96;

        let restored = GameBoyAdvance::from_saved_state(
            &state,
            vec![0; 0x4000].into_boxed_slice(),
            rom.into_boxed_slice(),
            NullAudio::new(),
        )
        .expect("saved state should reconstruct a GBA instance");

        assert!(matches!(
            &restored.sysbus.cartridge.backup,
            BackupMedia::Flash(flash) if flash.read(address) == 0x42
        ));
        assert_eq!(
            std::fs::read(&path).unwrap()[save_offset],
            0x00,
            "detached restore must not write through the serialized host path",
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn from_saved_state_restores_eeprom_snapshot_without_writing_host_save_file() {
        use crate::cartridge::{BackupMedia, EEPROM_BASE_ADDR};

        let path = test_save_path("from-state-eeprom");
        let _ = std::fs::remove_file(&path);
        let mut gba = test_gba_with_eeprom_save_path(Some(&path));
        let write_source = 0x0200_0000;
        let read_request_source = 0x0200_0200;
        let readback_destination = 0x0200_0400;
        let block = 2usize;
        let original = *b"STATE-OK";
        let changed = *b"STATE-NO";

        let write_request = eeprom_write_request(block, original);
        for (index, bit) in write_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                write_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }
        run_dma3(
            &mut gba,
            write_source,
            EEPROM_BASE_ADDR,
            write_request.len() as u16,
            1 << 6,
        );

        assert!(matches!(
            &gba.sysbus.cartridge.backup,
            BackupMedia::Eeprom(_)
        ));
        assert_eq!(&std::fs::read(&path).unwrap()[block * 8..block * 8 + 8], &original);
        let state = gba.save_state().expect("save state should encode");

        let changed_request = eeprom_write_request(block, changed);
        for (index, bit) in changed_request.iter().copied().enumerate() {
            gba.sysbus.store_16(
                write_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }
        run_dma3(
            &mut gba,
            write_source,
            EEPROM_BASE_ADDR,
            changed_request.len() as u16,
            1 << 6,
        );
        assert_eq!(&std::fs::read(&path).unwrap()[block * 8..block * 8 + 8], &changed);

        let mut rom = vec![0; 0x200];
        rom[0xa0..0xac].copy_from_slice(b"EEPROM TEST ");
        rom[0xac..0xb0].copy_from_slice(b"EPRM");
        rom[0xb0..0xb2].copy_from_slice(b"01");
        rom[0xb2] = 0x96;

        let mut restored = GameBoyAdvance::from_saved_state(
            &state,
            vec![0; 0x4000].into_boxed_slice(),
            rom.into_boxed_slice(),
            NullAudio::new(),
        )
        .expect("saved state should reconstruct a GBA instance");

        assert!(matches!(
            &restored.sysbus.cartridge.backup,
            BackupMedia::Eeprom(eeprom) if eeprom.save_snapshot()[block * 8..block * 8 + 8] == original
        ), "the detached EEPROM must receive the exact snapshot captured before the source save changed");
        assert_eq!(&std::fs::read(&path).unwrap()[block * 8..block * 8 + 8], &changed);

        let read_request = eeprom_read_request(block);
        for (index, bit) in read_request.iter().copied().enumerate() {
            restored.sysbus.store_16(
                read_request_source + index as u32 * 2,
                bit,
                MemoryAccess::NonSeq,
            );
        }
        run_dma3(
            &mut restored,
            read_request_source,
            EEPROM_BASE_ADDR,
            read_request.len() as u16,
            1 << 6,
        );
        run_dma3(
            &mut restored,
            EEPROM_BASE_ADDR,
            readback_destination,
            68,
            1 << 8,
        );

        let mut actual = [0u8; 8];
        for (byte_index, byte) in actual.iter_mut().enumerate() {
            for bit in 0..8 {
                let value = restored.sysbus.load_16(
                    readback_destination + (4 + byte_index as u32 * 8 + bit) * 2,
                    MemoryAccess::NonSeq,
                );
                *byte = (*byte << 1) | (value as u8 & 1);
            }
        }

        assert_eq!(actual, original);
        assert_eq!(
            &std::fs::read(&path).unwrap()[block * 8..block * 8 + 8],
            &changed,
            "detached restore must not write through the serialized host path",
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_save_state_without_backup_snapshot_still_decodes() {
        #[derive(Serialize)]
        struct LegacySaveState {
            scheduler: Scheduler,
            io_devs: IoDevices,
            cartridge: Cartridge,
            ewram: Box<[u8]>,
            iwram: Box<[u8]>,
            interrupt_flags: u16,
            cpu_state: arm7tdmi::SavedCpuState,
        }

        let mut gba = test_gba_with_sram(None);
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("new save state should decode");

        let legacy = LegacySaveState {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
        };
        let legacy_bytes =
            bincode::serde::encode_to_vec(&legacy, CONFIG).expect("legacy layout should encode");

        gba.restore_state(&legacy_bytes)
            .expect("legacy save state without appended snapshot should decode");
    }

    #[test]
    fn save_state_v3_migrates_shared_dma_latch_to_each_channel() {
        #[derive(Serialize)]
        struct SaveStateV3 {
            scheduler: Scheduler,
            io_devs: IoDevices,
            cartridge: Cartridge,
            ewram: Box<[u8]>,
            iwram: Box<[u8]>,
            interrupt_flags: u16,
            cpu_state: arm7tdmi::SavedCpuState,
            backup_save_snapshot: Option<Vec<u8>>,
            cpu_open_bus_latch: CpuOpenBusLatch,
            dma_bus_value: u32,
        }

        let gba = test_gba_with_sram(None);
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("current save state should decode");
        let previous = SaveStateV3 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_open_bus_latch: CpuOpenBusLatch::from_word(Some(0x8877_6655)),
            dma_bus_value: 0x1234_5678,
        };
        let previous_bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("previous save-state layout should encode");
        let migrated = decode_save_state(&previous_bytes)
            .expect("previous shared-latch save state should migrate");

        assert_eq!(migrated.dma_bus_values, [0x1234_5678; 4]);
    }

    #[test]
    fn save_state_v2_migrates_with_default_dma_bus_value() {
        #[derive(Serialize)]
        struct SaveStateV2 {
            scheduler: Scheduler,
            io_devs: IoDevices,
            cartridge: Cartridge,
            ewram: Box<[u8]>,
            iwram: Box<[u8]>,
            interrupt_flags: u16,
            cpu_state: arm7tdmi::SavedCpuState,
            backup_save_snapshot: Option<Vec<u8>>,
            cpu_open_bus_latch: CpuOpenBusLatch,
        }

        let gba = test_gba_with_sram(None);
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("current save state should decode");
        let previous = SaveStateV2 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_open_bus_latch: CpuOpenBusLatch::from_word(Some(0x8877_6655)),
        };
        let previous_bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("previous save-state layout should encode");
        let migrated = decode_save_state(&previous_bytes)
            .expect("previous save-state layout should migrate");

        assert_eq!(
            migrated.cpu_open_bus_latch,
            CpuOpenBusLatch::from_word(Some(0x8877_6655))
        );
        assert_eq!(migrated.dma_bus_values, [0; 4]);
    }

    #[test]
    fn save_state_v0_migrates_without_cpu_data_latch() {
        #[derive(Serialize)]
        struct SaveStateV0 {
            scheduler: Scheduler,
            io_devs: IoDevices,
            cartridge: Cartridge,
            ewram: Box<[u8]>,
            iwram: Box<[u8]>,
            interrupt_flags: u16,
            cpu_state: arm7tdmi::SavedCpuState,
            backup_save_snapshot: Option<Vec<u8>>,
        }

        let mut gba = test_gba_with_sram(None);
        gba.sysbus.set_cpu_open_bus_latch(CpuOpenBusLatch::from_word(Some(0x8877_6655)));
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("current save state should decode");
        let previous = SaveStateV0 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
        };
        let previous_bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("previous save-state layout should encode");
        let migrated = decode_save_state(&previous_bytes)
            .expect("previous save-state layout should migrate");

        assert_eq!(migrated.cpu_open_bus_latch, CpuOpenBusLatch::default());
        assert_eq!(migrated.dma_bus_values, [0; 4]);
        assert_eq!(migrated.backup_save_snapshot, decoded.backup_save_snapshot);
    }

    #[test]
    fn save_state_v1_migrates_the_previous_single_word_latch() {
        #[derive(Serialize)]
        struct SaveStateV1 {
            scheduler: Scheduler,
            io_devs: IoDevices,
            cartridge: Cartridge,
            ewram: Box<[u8]>,
            iwram: Box<[u8]>,
            interrupt_flags: u16,
            cpu_state: arm7tdmi::SavedCpuState,
            backup_save_snapshot: Option<Vec<u8>>,
            cpu_data_bus_latch: Option<u32>,
        }

        let gba = test_gba_with_sram(None);
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("current save state should decode");
        let previous = SaveStateV1 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_data_bus_latch: Some(0x8877_6655),
        };
        let previous_bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("single-word save-state layout should encode");
        let migrated = decode_save_state(&previous_bytes)
            .expect("single-word save-state layout should migrate");

        assert_eq!(
            migrated.cpu_open_bus_latch,
            CpuOpenBusLatch::from_word(Some(0x8877_6655))
        );
        assert_eq!(migrated.dma_bus_values, [0; 4]);
    }

    #[test]
    fn cpu_open_bus_lanes_survive_current_save_state_roundtrip() {
        let mut gba = test_gba();
        gba.sysbus.set_cpu_open_bus_latch(CpuOpenBusLatch::from_word(Some(0x8877_6655)));
        gba.sysbus.set_iwram_open_bus_value(0xa1b2_c3d4);
        gba.sysbus.set_dma_bus_values([0x1234_5678, 0x2345_6789, 0x3456_789a, 0x4567_89ab]);
        gba.sysbus.set_dma_open_bus_state(0xfeed_c0de, Some(0x0800_1234));
        let bytes = gba.save_state().expect("save state should encode");

        gba.sysbus.set_cpu_open_bus_latch(CpuOpenBusLatch::default());
        gba.sysbus.set_iwram_open_bus_value(0);
        gba.sysbus.set_dma_bus_values([0; 4]);
        gba.sysbus.set_dma_open_bus_state(0, None);
        gba.restore_state(&bytes)
            .expect("save state should restore");
        assert_eq!(gba.sysbus.cpu_open_bus_latch(), CpuOpenBusLatch::from_word(Some(0x8877_6655)));
        assert_eq!(gba.sysbus.iwram_open_bus_value(), 0xa1b2_c3d4);
        assert_eq!(gba.sysbus.dma_bus_values(), [0x1234_5678, 0x2345_6789, 0x3456_789a, 0x4567_89ab]);
        assert_eq!(gba.sysbus.dma_shared_bus_value(), 0xfeed_c0de);
        assert_eq!(gba.sysbus.dma_start_pc(), Some(0x0800_1234));
    }

    #[test]
    fn previous_save_state_v5_migrates_with_default_iwram_open_bus() {
        #[derive(Serialize)]
        struct SaveStateV5 {
            scheduler: Scheduler,
            io_devs: IoDevices,
            cartridge: Cartridge,
            ewram: Box<[u8]>,
            iwram: Box<[u8]>,
            interrupt_flags: u16,
            cpu_state: arm7tdmi::SavedCpuState,
            backup_save_snapshot: Option<Vec<u8>>,
            cpu_open_bus_latch: CpuOpenBusLatch,
            dma_bus_values: [u32; 4],
            dma_shared_bus_value: u32,
            dma_start_pc: Option<u32>,
        }

        let gba = test_gba_with_sram(None);
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("current save state should decode");
        let previous = SaveStateV5 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_open_bus_latch: decoded.cpu_open_bus_latch,
            dma_bus_values: decoded.dma_bus_values,
            dma_shared_bus_value: 0xfeed_c0de,
            dma_start_pc: Some(0x0800_1234),
        };
        let bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("previous save-state layout should encode");
        let migrated = decode_save_state(&bytes)
            .expect("previous current save-state layout should migrate");

        assert_eq!(migrated.iwram_open_bus, 0);
        assert_eq!(migrated.dma_shared_bus_value, 0xfeed_c0de);
        assert_eq!(migrated.dma_start_pc, Some(0x0800_1234));
    }

    #[test]
    fn previous_current_save_state_layout_migrates_with_default_shared_dma_state() {
        #[derive(Serialize)]
        struct SaveStateV4 {
            scheduler: Scheduler,
            io_devs: IoDevices,
            cartridge: Cartridge,
            ewram: Box<[u8]>,
            iwram: Box<[u8]>,
            interrupt_flags: u16,
            cpu_state: arm7tdmi::SavedCpuState,
            backup_save_snapshot: Option<Vec<u8>>,
            cpu_open_bus_latch: CpuOpenBusLatch,
            dma_bus_values: [u32; 4],
        }

        let gba = test_gba_with_sram(None);
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("current save state should decode");
        let previous = SaveStateV4 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_open_bus_latch: decoded.cpu_open_bus_latch,
            dma_bus_values: decoded.dma_bus_values,
        };
        let bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("previous current save-state layout should encode");
        let migrated = decode_save_state(&bytes)
            .expect("previous current save-state layout should migrate");

        assert_eq!(migrated.dma_bus_values, decoded.dma_bus_values);
        assert_eq!(migrated.dma_shared_bus_value, 0);
        assert_eq!(migrated.dma_start_pc, None);
    }

    #[test]
    fn previous_multiplayer_save_state_v9_migrates_player_status_defaults() {
        let gba = test_gba_with_sram(None);
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("current save state should decode");
        let legacy_serial = SerialControllerV9 {
            data32: 0x1234_5678,
            data8: 0x9a,
            multi_send: 0xbcde,
            multi_data: [0x1111, 0x2222, 0x3333, 0x4444],
            control: 0x6080,
            rcnt: 0,
            transfer_active: true,
        };
        let previous = SaveStateV9 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_open_bus_latch: decoded.cpu_open_bus_latch,
            iwram_open_bus: decoded.iwram_open_bus,
            dma_bus_values: decoded.dma_bus_values,
            dma_shared_bus_value: decoded.dma_shared_bus_value,
            dma_start_pc: decoded.dma_start_pc,
            extended_waitcnt: decoded.extended_waitcnt,
            green_swap: decoded.green_swap,
            serial: legacy_serial,
        };
        let bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("previous save-state layout should encode");
        let migrated = decode_save_state(&bytes)
            .expect("previous save-state layout should migrate");

        let expected = SerialController::from_v9_state(
            0x1234_5678,
            0x9a,
            0xbcde,
            [0x1111, 0x2222, 0x3333, 0x4444],
            0x6080,
            0,
            true,
        );
        assert_eq!(migrated.serial.snapshot(), expected.snapshot());
    }

    #[test]
    fn previous_multiplayer_save_state_layout_migrates_receive_slots() {
        let gba = test_gba_with_sram(None);
        let current = gba.save_state().expect("save state should encode");
        let decoded = decode_save_state(&current).expect("current save state should decode");
        let legacy_serial = SerialControllerV8 {
            data32: 0x1234_5678,
            data8: 0x9a,
            multi_send: 0xbcde,
            control: 0x6081,
            rcnt: 0,
            transfer_active: false,
        };
        let previous = SaveStateV8 {
            scheduler: decoded.scheduler.clone(),
            io_devs: decoded.io_devs.clone(),
            cartridge: decoded.cartridge.clone(),
            ewram: decoded.ewram.clone(),
            iwram: decoded.iwram.clone(),
            interrupt_flags: decoded.interrupt_flags,
            cpu_state: decoded.cpu_state.clone(),
            backup_save_snapshot: decoded.backup_save_snapshot.clone(),
            cpu_open_bus_latch: decoded.cpu_open_bus_latch,
            iwram_open_bus: decoded.iwram_open_bus,
            dma_bus_values: decoded.dma_bus_values,
            dma_shared_bus_value: decoded.dma_shared_bus_value,
            dma_start_pc: decoded.dma_start_pc,
            extended_waitcnt: decoded.extended_waitcnt,
            green_swap: decoded.green_swap,
            serial: legacy_serial,
        };
        let bytes = bincode::serde::encode_to_vec(&previous, CONFIG)
            .expect("previous multiplayer save-state layout should encode");
        let migrated = decode_save_state(&bytes)
            .expect("previous multiplayer save-state layout should migrate");

        let expected = SerialController::from_legacy_state(
            0x1234_5678,
            0x9a,
            0xbcde,
            0x6081,
            0,
            false,
        );
        assert_eq!(migrated.serial.snapshot(), expected.snapshot());
    }

    #[test]
    fn save_state_decoder_rejects_trailing_bytes() {
        let gba = test_gba_with_sram(None);
        let mut bytes = gba.save_state().expect("save state should encode");
        bytes.push(0xa5);

        assert!(matches!(
            decode_save_state(&bytes),
            Err(bincode::error::DecodeError::Other(
                "trailing bytes in save state"
            ))
        ));
    }

    #[test]
    fn dma_unmapped_io_reads_the_cpu_prefetch_not_the_dma_latch() {
        let mut gba = test_gba();
        let prior_dma_value = 0xdead_beef;
        let prefetch_opcode = 0xe353_0000;

        gba.sysbus.store_32(0x0200_0000, prior_dma_value, MemoryAccess::NonSeq);
        assert_eq!(
            gba.sysbus.dma_load_32(0, 0x0200_0000, MemoryAccess::NonSeq),
            prior_dma_value
        );

        gba.sysbus.store_32(0x0300_0000, 0xe1a0_0000, MemoryAccess::NonSeq);
        gba.sysbus.store_32(0x0300_0004, prefetch_opcode, MemoryAccess::NonSeq);
        gba.cpu.pc = 0x0300_0000;
        gba.cpu.reload_pipeline32();

        assert_eq!(gba.cpu.get_prefetched_opcode(), prefetch_opcode);
        assert_eq!(
            gba.sysbus.dma_load_32(0, 0x0400_0ff0, MemoryAccess::NonSeq),
            prefetch_opcode
        );
        // This I/O-hole read comes from the CPU prefetch path and must not
        // overwrite the channel's retained DMA source latch.
        assert_eq!(gba.sysbus.dma_bus_value(0), prior_dma_value);
    }

    #[test]
    fn dma_reads_from_documented_unused_io_gaps_preserve_channel_latch() {
        let mut gba = test_gba();
        let prior_dma_value = 0xdead_beef;
        let prefetch_opcode = 0xe353_0000;

        gba.sysbus.store_32(0x0200_0000, prior_dma_value, MemoryAccess::NonSeq);
        assert_eq!(
            gba.sysbus.dma_load_32(0, 0x0200_0000, MemoryAccess::NonSeq),
            prior_dma_value
        );

        gba.sysbus.store_32(0x0300_0000, 0xe1a0_0000, MemoryAccess::NonSeq);
        gba.sysbus.store_32(0x0300_0004, prefetch_opcode, MemoryAccess::NonSeq);
        gba.cpu.pc = 0x0300_0000;
        gba.cpu.reload_pipeline32();
        assert_eq!(gba.cpu.get_prefetched_opcode(), prefetch_opcode);

        // Each documented unused I/O block must use CPU prefetch without
        // replacing the requesting DMA channel's retained source-data latch.
        for addr in [
            0x0400_008c, 0x0400_00a8, 0x0400_00e0, 0x0400_0110,
            0x0400_012c, 0x0400_0138, 0x0400_0144, 0x0400_015c,
            0x0400_0180, 0x0400_020c, 0x0400_0304,
        ] {
            assert_eq!(
                gba.sysbus.dma_load_32(0, addr, MemoryAccess::NonSeq),
                prefetch_opcode,
                "DMA word read from unused I/O {addr:#010x}"
            );
            assert_eq!(
                gba.sysbus.dma_load_16(0, addr, MemoryAccess::NonSeq),
                prefetch_opcode as u16,
                "DMA low halfword read from unused I/O {addr:#010x}"
            );
            assert_eq!(
                gba.sysbus.dma_load_16(0, addr + 2, MemoryAccess::NonSeq),
                (prefetch_opcode >> 16) as u16,
                "DMA high halfword read from unused I/O {:#010x}",
                addr + 2
            );
            assert_eq!(gba.sysbus.dma_bus_value(0), prior_dma_value);
        }

        for addr in [0x0400_004e, 0x0400_0056, 0x0400_0302] {
            let expected = (prefetch_opcode >> ((addr & 2) * 8)) as u16;
            assert_eq!(
                gba.sysbus.dma_load_16(0, addr, MemoryAccess::NonSeq),
                expected,
                "DMA halfword read from unused I/O {addr:#010x}"
            );
            assert_eq!(gba.sysbus.dma_bus_value(0), prior_dma_value);
        }

        for addr in [0x0400_0136, 0x0400_0142, 0x0400_015a, 0x0400_0206] {
            assert_eq!(
                gba.sysbus.dma_load_16(0, addr, MemoryAccess::NonSeq),
                0,
                "DMA halfword read from zero-return I/O {addr:#010x}"
            );
            assert_eq!(gba.sysbus.dma_bus_value(0), 0);
        }
    }

    #[test]
    fn dma_transfer_from_unmapped_io_uses_cpu_prefetch_opcode() {
        let mut gba = test_gba();
        let source = 0x0400_0ff0;
        let destination = 0x0200_0000;
        let prefetch_opcode = 0xe353_0000;

        // Put a known ARM opcode in the CPU pipeline. Hades' dma-latch test
        // expects this value when DMA reads from an unmapped I/O address.
        gba.sysbus.store_32(0x0300_0000, 0xe1a0_0000, MemoryAccess::NonSeq);
        gba.sysbus.store_32(0x0300_0004, prefetch_opcode, MemoryAccess::NonSeq);
        gba.cpu.pc = 0x0300_0000;
        gba.cpu.reload_pipeline32();
        assert_eq!(gba.cpu.get_prefetched_opcode(), prefetch_opcode);

        // Execute an actual immediate DMA0 transfer rather than calling the
        // bus helper directly, so the DMA controller, scheduler and destination
        // write path are covered together.
        gba.io_devs.dmac.write_16(0, 0, source as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 2, (source >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 4, destination as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 6, (destination >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 8, 1, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 10, 0x8400, &mut gba.scheduler);

        gba.scheduler.update(3);
        assert!(!gba.handle_events());
        assert!(gba.io_devs.dmac.is_active());

        gba.single_step();

        assert_eq!(
            gba.sysbus.load_32(destination, MemoryAccess::NonSeq),
            prefetch_opcode
        );
    }

    #[test]
    fn dma_channels_keep_independent_open_bus_latches() {
        let mut gba = test_gba();
        let dma0_source = 0x0200_0000;
        let dma1_source = 0x0200_0004;
        let dma0_value = 0x1bad_f00d;
        let dma1_value = 0x2bad_cafe;

        gba.sysbus.store_32(dma0_source, dma0_value, MemoryAccess::NonSeq);
        gba.sysbus.store_32(dma1_source, dma1_value, MemoryAccess::NonSeq);

        assert_eq!(
            gba.sysbus.dma_load_32(1, dma1_source, MemoryAccess::NonSeq),
            dma1_value
        );
        assert_eq!(
            gba.sysbus.dma_load_32(0, dma0_source, MemoryAccess::NonSeq),
            dma0_value
        );

        // An unavailable BIOS source reuses the requesting channel's latch,
        // not the value most recently driven by another DMA channel.
        assert_eq!(
            gba.sysbus.dma_load_32(1, 0x0000_0000, MemoryAccess::NonSeq),
            dma1_value
        );
        assert_eq!(
            gba.sysbus.dma_load_32(0, 0x0000_0000, MemoryAccess::NonSeq),
            dma0_value
        );
        assert_eq!(gba.sysbus.dma_bus_value(0), dma0_value);
        assert_eq!(gba.sysbus.dma_bus_value(1), dma1_value);
        assert_eq!(gba.sysbus.dma_bus_value(2), 0);
        assert_eq!(gba.sysbus.dma_bus_value(3), 0);
    }

    #[test]
    fn dma_controller_preserves_independent_channel_latches_end_to_end() {
        let mut gba = test_gba();
        let values = [
            0x1bad_f00d,
            0x2bad_cafe,
            0x3bad_beef,
            0x4bad_fade,
        ];
        let source_base = 0x0200_0000;
        let scratch_base = 0x0300_0000;
        let result_base = 0x0300_0010;

        for (channel, value) in values.iter().copied().enumerate() {
            gba.sysbus.store_32(
                source_base + channel as u32 * 4,
                value,
                MemoryAccess::NonSeq,
            );
        }

        // Drive each channel's bus latch through real DMA controller work.
        let mut run_dma = |channel: usize, source: u32, destination: u32| {
            gba.io_devs.dmac.write_16(channel, 0, source as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 2, (source >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 4, destination as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 6, (destination >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 8, 1, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 10, 0x8400, &mut gba.scheduler);

            gba.scheduler.update(3);
            assert!(!gba.handle_events());
            assert!(gba.io_devs.dmac.is_active());
            gba.single_step();
        };

        // Initialize all four independent source-bus latches.
        for (channel, _) in values.iter().enumerate() {
            let source = source_base + channel as u32 * 4;
            let destination = scratch_base + channel as u32 * 4;
            run_dma(channel, source, destination);
        }

        // An unavailable BIOS source must reuse the requesting channel's
        // value, even after every other channel has transferred data.
        for (channel, _) in values.iter().enumerate() {
            let destination = result_base + channel as u32 * 4;
            run_dma(channel, 0x0000_0000, destination);
        }

        // Inspect results only after the final closure call so the DMA helper
        // no longer holds its mutable borrow of the GBA instance.
        for (channel, expected) in values.iter().copied().enumerate() {
            let destination = result_base + channel as u32 * 4;
            assert_eq!(
                gba.sysbus.load_32(destination, MemoryAccess::NonSeq),
                expected,
                "DMA{channel} reused another channel's open-bus value"
            );
            assert_eq!(gba.sysbus.dma_bus_value(channel), expected);
        }
    }

    #[test]
    fn immediate_dma_executes_a_real_bus_transfer_and_raises_completion_irq() {
        let mut gba = test_gba();
        let source = 0x0200_0000;
        let destination = 0x0300_0000;
        let expected = 0xa55a;

        gba.sysbus.store_16(source, expected, MemoryAccess::NonSeq);
        gba.io_devs.dmac.write_16(0, 0, source as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 2, (source >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 4, destination as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 6, (destination >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 8, 1, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 10, 0xc000, &mut gba.scheduler);

        gba.scheduler.update(3);
        assert!(!gba.handle_events());
        assert!(gba.io_devs.dmac.is_active());

        gba.single_step();

        assert_eq!(
            gba.sysbus.load_16(destination, MemoryAccess::NonSeq),
            expected
        );
        // A 16-bit DMA source read drives both halves of the DMA data bus.
        assert_eq!(gba.sysbus.dma_bus_value(0), 0xa55a_a55a);

        let save_state = gba.save_state().expect("save state should encode");
        gba.sysbus.set_dma_bus_value(0, 0);
        gba.restore_state(&save_state)
            .expect("save state should restore");
        assert_eq!(gba.sysbus.dma_bus_value(0), 0xa55a_a55a);

        assert!(!gba.io_devs.dmac.is_active());
        assert_eq!(gba.io_devs.dmac.channels[0].ctrl.0 & (1 << 15), 0);
        assert_ne!(gba.interrupt_flags.get().value() & (1 << 8), 0);
    }

    #[test]
    fn immediate_dma_executes_every_unit_with_sequential_bus_timing() {
        let mut gba = test_gba();
        let source = 0x0200_0000;
        let destination = 0x0300_0000;
        let expected = [0x1234, 0x5678, 0x9abc];

        for (index, value) in expected.iter().copied().enumerate() {
            gba.sysbus.store_16(
                source + (index as u32) * 2,
                value,
                MemoryAccess::NonSeq,
            );
        }

        gba.io_devs.dmac.write_16(0, 0, source as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 2, (source >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 4, destination as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 6, (destination >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 8, expected.len() as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 10, 0xc000, &mut gba.scheduler);

        gba.scheduler.update(3);
        assert!(!gba.handle_events());
        assert!(gba.io_devs.dmac.is_active());
        assert_eq!(gba.sysbus.dma_start_pc(), Some(gba.cpu.pc));

        let transfer_start = gba.scheduler.timestamp();
        for unit in 0..expected.len() {
            gba.single_step();
            assert_eq!(
                gba.io_devs.dmac.is_active(),
                unit + 1 < expected.len(),
                "DMA active state after unit {}",
                unit + 1
            );
        }

        // Each halfword uses one EWRAM access (3 cycles) and one IWRAM
        // access (1 cycle), including the sequential accesses in this burst.
        assert_eq!(gba.scheduler.timestamp() - transfer_start, 12);
        // A 16-bit DMA transfer drives both halves of the shared 32-bit bus.
        assert_eq!(gba.sysbus.dma_shared_bus_value(), 0x9abc_9abc);

        for (index, value) in expected.iter().copied().enumerate() {
            assert_eq!(
                gba.sysbus.load_16(
                    destination + (index as u32) * 2,
                    MemoryAccess::NonSeq,
                ),
                value
            );
        }
        assert_ne!(gba.interrupt_flags.get().value() & (1 << 8), 0);
    }


    #[test]
    fn hblank_event_triggers_dma_through_the_gpu_scheduler_and_bus() {
        let mut gba = test_gba();
        let source = 0x0200_0000;
        let destination = 0x0300_0000;
        let expected = 0x6a3c;

        gba.sysbus.store_16(source, expected, MemoryAccess::NonSeq);
        gba.sysbus.store_16(destination, 0xdead, MemoryAccess::NonSeq);

        // DMA1: one halfword, HBlank timing, completion IRQ enabled.
        gba.io_devs.dmac.write_16(1, 0, source as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 2, (source >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 4, destination as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 6, (destination >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 8, 1, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 10, 0xe000, &mut gba.scheduler);

        // The initial HDraw event ends after 960 + 46 cycles and raises HBlank.
        gba.scheduler.update(1006);
        assert!(!gba.handle_events());
        assert!(gba.io_devs.gpu.dispstat.hblank_flag);
        assert!(gba.io_devs.dmac.is_active());

        gba.single_step();

        assert_eq!(
            gba.sysbus.load_16(destination, MemoryAccess::NonSeq),
            expected
        );
        assert!(!gba.io_devs.dmac.is_active());
        assert_ne!(gba.interrupt_flags.get().value() & (1 << 9), 0);
    }

    #[test]
    fn vblank_event_triggers_dma_through_the_gpu_scheduler_and_bus() {
        let mut gba = test_gba();
        let source = 0x0200_0000;
        let destination = 0x0300_0000;
        let expected = 0xb47e;

        gba.sysbus.store_16(source, expected, MemoryAccess::NonSeq);
        gba.sysbus.store_16(destination, 0xdead, MemoryAccess::NonSeq);

        // DMA1: one halfword, VBlank timing, completion IRQ enabled.
        gba.io_devs.dmac.write_16(1, 0, source as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 2, (source >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 4, destination as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 6, (destination >> 16) as u16, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 8, 1, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(1, 10, 0xd000, &mut gba.scheduler);

        // 160 complete scanlines reach the first VBlank transition.
        gba.scheduler.update(160 * 1232);
        assert!(!gba.handle_events());
        assert!(gba.io_devs.gpu.dispstat.vblank_flag);
        assert!(gba.io_devs.dmac.is_active());

        gba.single_step();

        assert_eq!(
            gba.sysbus.load_16(destination, MemoryAccess::NonSeq),
            expected
        );
        assert!(!gba.io_devs.dmac.is_active());
        assert_ne!(gba.interrupt_flags.get().value() & (1 << 9), 0);
    }

    #[test]
    fn simultaneous_immediate_dma_channels_execute_in_hardware_priority_order() {
        let mut gba = test_gba();
        let source_a = 0x0200_0000;
        let source_b = 0x0200_0010;
        let destination_a = 0x0300_0000;
        let destination_b = 0x0300_0010;
        let sentinel = 0xdead;

        gba.sysbus.store_16(source_a, 0x1234, MemoryAccess::NonSeq);
        gba.sysbus.store_16(source_a + 2, 0x4321, MemoryAccess::NonSeq);
        gba.sysbus.store_16(source_b, 0x5678, MemoryAccess::NonSeq);
        gba.sysbus.store_16(destination_a, sentinel, MemoryAccess::NonSeq);
        gba.sysbus.store_16(destination_a + 2, sentinel, MemoryAccess::NonSeq);
        gba.sysbus.store_16(destination_b, sentinel, MemoryAccess::NonSeq);

        assert_eq!(gba.sysbus.load_16(source_a + 2, MemoryAccess::NonSeq), 0x4321);
        assert_eq!(gba.sysbus.load_16(destination_a + 2, MemoryAccess::NonSeq), sentinel);

        for (channel, source, destination) in [
            (0, source_a, destination_a),
            (1, source_b, destination_b),
        ] {
            gba.io_devs.dmac.write_16(channel, 0, source as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 2, (source >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 4, destination as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 6, (destination >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(
                channel,
                8,
                if channel == 0 { 2 } else { 1 },
                &mut gba.scheduler,
            );
            gba.io_devs.dmac.write_16(channel, 10, 0x8000, &mut gba.scheduler);
        }

        gba.scheduler.update(3);
        assert!(!gba.handle_events());
        assert!(gba.io_devs.dmac.is_active());

        // DMA0 has priority over DMA1 when both activation events coincide.
        // The CPU must remain stalled while either DMA request is pending.
        let cpu_pc_before_dma = gba.cpu.pc;
        gba.single_step();
        assert_eq!(gba.cpu.pc, cpu_pc_before_dma);
        assert_eq!(
            gba.sysbus.load_16(destination_a, MemoryAccess::NonSeq),
            0x1234
        );
        assert_eq!(
            gba.sysbus.load_16(destination_a + 2, MemoryAccess::NonSeq),
            sentinel
        );
        assert_eq!(
            gba.sysbus.load_16(destination_b, MemoryAccess::NonSeq),
            sentinel
        );
        assert!(gba.io_devs.dmac.is_active());

        // The active DMA0 burst remains atomic with respect to DMA1 priority.
        gba.single_step();
        assert_eq!(gba.cpu.pc, cpu_pc_before_dma);
        assert_eq!(
            gba.sysbus.load_16(destination_a + 2, MemoryAccess::NonSeq),
            0x4321
        );
        assert_eq!(
            gba.sysbus.load_16(destination_b, MemoryAccess::NonSeq),
            sentinel
        );
        assert!(gba.io_devs.dmac.is_active());

        gba.single_step();
        assert_eq!(gba.cpu.pc, cpu_pc_before_dma);
        assert_eq!(
            gba.sysbus.load_16(destination_b, MemoryAccess::NonSeq),
            0x5678
        );
        assert!(!gba.io_devs.dmac.is_active());
    }


    #[test]
    fn direct_sound_fifos_use_independent_timer_sources_through_real_dma() {
        use crate::iodev::consts::{
            REG_FIFO_A, REG_FIFO_B, REG_SOUNDCNT_H, REG_SOUNDCNT_X, REG_TM0CNT_L,
            REG_TM1CNT_L,
        };

        let mut gba = test_gba();
        let source_a = 0x0200_0000;
        let source_b = 0x0200_0020;

        gba.io_devs.sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        // FIFO A uses Timer 1 (bit 10); FIFO B remains on Timer 0.
        gba.io_devs.sound.handle_write(REG_SOUNDCNT_H, 1 << 10);
        for sample in 0..17 {
            gba.io_devs.sound.write_fifo(0, sample);
            gba.io_devs.sound.write_fifo(1, sample);
        }

        for index in 0..4 {
            gba.sysbus.store_32(
                source_a + index * 4,
                0xa100_0000 | index,
                MemoryAccess::NonSeq,
            );
            gba.sysbus.store_32(
                source_b + index * 4,
                0xb200_0000 | index,
                MemoryAccess::NonSeq,
            );
        }

        for (channel, source, destination) in [
            (1, source_a, REG_FIFO_A),
            (2, source_b, REG_FIFO_B),
        ] {
            gba.io_devs.dmac.write_16(channel, 0, source as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 2, (source >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 4, destination as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 6, (destination >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(
                channel,
                10,
                (1 << 15) | (1 << 9) | (3 << 12),
                &mut gba.scheduler,
            );
        }

        // Timer 0 must clock only FIFO B. Stop it immediately after its
        // overflow so its periodic event cannot interfere with Timer 1 below.
        gba.io_devs.timers.handle_write(REG_TM0CNT_L, 0xffff, &mut gba.scheduler);
        gba.io_devs.timers.write_timer_ctl(0, 1 << 7, &mut gba.scheduler);
        gba.scheduler.update(1);
        assert!(!gba.handle_events());
        gba.io_devs.timers.write_timer_ctl(0, 0, &mut gba.scheduler);

        assert_eq!(gba.io_devs.sound.fifo_sample_count(0), 17);
        assert_eq!(gba.io_devs.sound.fifo_sample_count(1), 16);
        assert!(gba.io_devs.dmac.is_active());

        // The only requested transfer is DMA2 -> FIFO B.
        for _ in 0..4 {
            gba.single_step();
        }
        assert_eq!(gba.io_devs.sound.fifo_sample_count(0), 17);
        assert_eq!(gba.io_devs.sound.fifo_sample_count(1), 32);
        assert!(!gba.io_devs.dmac.is_active());

        // Timer 1 now clocks only FIFO A; FIFO B must remain untouched.
        gba.io_devs.timers.handle_write(REG_TM1CNT_L, 0xffff, &mut gba.scheduler);
        gba.io_devs.timers.write_timer_ctl(1, 1 << 7, &mut gba.scheduler);
        gba.scheduler.update(1);
        assert!(!gba.handle_events());
        // Stop Timer 1 after the one overflow that queues FIFO A's DMA burst.
        gba.io_devs.timers.write_timer_ctl(1, 0, &mut gba.scheduler);

        assert_eq!(gba.io_devs.sound.fifo_sample_count(0), 16);
        assert_eq!(gba.io_devs.sound.fifo_sample_count(1), 32);
        assert!(gba.io_devs.dmac.is_active());

        // DMA1 -> FIFO A now completes independently of the earlier DMA2 burst.
        for _ in 0..4 {
            gba.single_step();
        }
        assert_eq!(gba.io_devs.sound.fifo_sample_count(0), 32);
        assert_eq!(gba.io_devs.sound.fifo_sample_count(1), 32);
        assert!(!gba.io_devs.dmac.is_active());
    }

    #[test]
    fn timer_overflow_refills_both_direct_sound_fifos_through_real_dma_bursts() {
        use crate::iodev::consts::{REG_FIFO_A, REG_FIFO_B, REG_SOUNDCNT_X, REG_TM0CNT_L};

        let mut gba = test_gba();
        let source_a = 0x0200_0000;
        let source_b = 0x0200_0020;

        // Enable Direct Sound and leave both FIFOs one sample above the DMA
        // request threshold. Timer 0 clocks both channels by default.
        gba.io_devs.sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
        for sample in 0..17 {
            gba.io_devs.sound.write_fifo(0, sample);
            gba.io_devs.sound.write_fifo(1, sample);
        }

        for index in 0..4 {
            gba.sysbus.store_32(
                source_a + index * 4,
                0xa000_0000 | index,
                MemoryAccess::NonSeq,
            );
            gba.sysbus.store_32(
                source_b + index * 4,
                0xb000_0000 | index,
                MemoryAccess::NonSeq,
            );
        }

        // DMA1 -> FIFO A and DMA2 -> FIFO B, four 32-bit words per
        // special-timing request. FIFO mode forces word transfers.
        for (channel, source, destination) in [
            (1, source_a, REG_FIFO_A),
            (2, source_b, REG_FIFO_B),
        ] {
            gba.io_devs.dmac.write_16(channel, 0, source as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 2, (source >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 4, destination as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(channel, 6, (destination >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(
                channel,
                10,
                (1 << 15) | (1 << 9) | (3 << 12),
                &mut gba.scheduler,
            );
        }

        // Overflow Timer 0 after one cycle. The timer event consumes one
        // sample from each FIFO and must queue both special DMA channels.
        gba.io_devs.timers.handle_write(REG_TM0CNT_L, 0xffff, &mut gba.scheduler);
        gba.io_devs.timers.write_timer_ctl(0, 1 << 7, &mut gba.scheduler);
        gba.scheduler.update(1);
        assert!(!gba.handle_events());
        // Freeze Timer 0 after its single overflow: this test isolates the
        // two queued DMA bursts rather than intentionally draining the FIFOs
        // again while the transfers are in progress.
        gba.io_devs.timers.write_timer_ctl(0, 0, &mut gba.scheduler);

        assert_eq!(gba.io_devs.sound.fifo_sample_count(0), 16);
        assert_eq!(gba.io_devs.sound.fifo_sample_count(1), 16);
        assert!(gba.io_devs.dmac.is_active());

        // DMA1 has priority and completes its four-word FIFO burst before
        // DMA2. Each step is a real SysBus transfer.
        for _ in 0..4 {
            gba.single_step();
        }
        assert_eq!(gba.sysbus.dma_shared_bus_value(), 0xa000_0003);
        assert_eq!(gba.io_devs.sound.fifo_sample_count(0), 32);
        assert_eq!(gba.io_devs.sound.fifo_sample_count(1), 16);
        assert!(gba.io_devs.dmac.is_active());

        for _ in 0..4 {
            gba.single_step();
        }
        assert_eq!(gba.io_devs.sound.fifo_sample_count(0), 32);
        assert_eq!(gba.io_devs.sound.fifo_sample_count(1), 32);
        assert!(!gba.io_devs.dmac.is_active());
    }


    #[test]
    fn immediate_dma_start_pc_is_captured_at_control_write_before_start_delay() {
        let mut gba = test_gba();
        gba.io_devs.dmac.write_16(0, 0, 0x0000, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 2, 0x0200, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 4, 0x0010, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 6, 0x0200, &mut gba.scheduler);
        gba.io_devs.dmac.write_16(0, 8, 1, &mut gba.scheduler);

        let write_pc = 0x0800_0100;
        gba.cpu.pc = write_pc;
        gba.sysbus
            .store_16(0x0400_00ba, 1 << 15, MemoryAccess::NonSeq);
        assert_eq!(gba.sysbus.dma_start_pc(), Some(write_pc));

        let activation_deadline = gba.scheduler.peek_next_timestamp().unwrap();
        let now = gba.scheduler.timestamp();
        assert_eq!(activation_deadline - now, 3);

        // A later PC at event dispatch must not overwrite the write-time PC.
        gba.cpu.pc = write_pc + 4;
        gba.scheduler.update(activation_deadline - now);
        assert!(!gba.handle_events());
        assert!(gba.io_devs.dmac.is_active());
        assert_eq!(gba.sysbus.dma_start_pc(), Some(write_pc));
    }

    #[test]
    fn timer_fifo_dma_executes_real_arm_nops_before_invalid_io_load() {
        use crate::iodev::consts::{REG_FIFO_A, REG_SOUNDCNT_X, REG_TM0CNT_L};

        const IWRAM_BASE: u32 = 0x0300_0000;
        const INVALID_IO: u32 = 0x0400_0ff0;
        const SOURCE: u32 = 0x0200_0000;
        const SOURCE_WORD: u32 = 0xfeed_c0de;
        const ARM_NOP: u32 = 0xe1a0_0000;
        const MOV_R0_R3: u32 = 0xe1a0_0003;
        const MOV_R0_80: u32 = 0xe3a0_0080;
        const STRH_R0_R1: u32 = 0xe1c1_00b0;
        const STRH_R0_R1_PLUS_2: u32 = 0xe1c1_00b2;
        const LDR_R0_FROM_R2: u32 = 0xe592_0000;

        for nop_count in [4usize, 5] {
            let mut gba = test_gba();
            gba.io_devs.sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
            for sample in 0..17 {
                gba.io_devs.sound.write_fifo(0, sample);
            }
            gba.sysbus.store_32(SOURCE, SOURCE_WORD, MemoryAccess::NonSeq);

            // Configure the same Timer0 -> FIFO A DMA request as Hades #4.
            gba.io_devs.dmac.write_16(1, 0, SOURCE as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(1, 2, (SOURCE >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(1, 4, REG_FIFO_A as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(1, 6, (REG_FIFO_A >> 16) as u16, &mut gba.scheduler);
            gba.io_devs.dmac.write_16(
                1,
                10,
                (1 << 15) | (1 << 9) | (3 << 12),
                &mut gba.scheduler,
            );

            // Reproduce the Hades inline-assembly setup as instructions too:
            // literal loads for TM0CNT and the invalid I/O address, MOV reload,
            // STRH reload, MOV #0x80, STRH enable, NOPs, then the invalid LDR.
            let literal_offset = 20 + (nop_count as u32 * 4);
            gba.sysbus.store_32(
                IWRAM_BASE,
                0xe59f_1000 | literal_offset, // ldr r1, [pc, #literal_offset]
                MemoryAccess::NonSeq,
            );
            gba.sysbus.store_32(
                IWRAM_BASE + 4,
                0xe59f_2000 | literal_offset, // ldr r2, [pc, #literal_offset]
                MemoryAccess::NonSeq,
            );
            gba.sysbus.store_32(IWRAM_BASE + 8, MOV_R0_R3, MemoryAccess::NonSeq);
            gba.sysbus.store_32(IWRAM_BASE + 12, STRH_R0_R1, MemoryAccess::NonSeq);
            gba.sysbus.store_32(IWRAM_BASE + 16, MOV_R0_80, MemoryAccess::NonSeq);
            gba.sysbus.store_32(
                IWRAM_BASE + 20,
                STRH_R0_R1_PLUS_2,
                MemoryAccess::NonSeq,
            );
            for index in 0..nop_count {
                gba.sysbus.store_32(
                    IWRAM_BASE + 24 + (index as u32 * 4),
                    ARM_NOP,
                    MemoryAccess::NonSeq,
                );
            }
            let load_pc = IWRAM_BASE + 24 + (nop_count as u32 * 4);
            gba.sysbus.store_32(load_pc, LDR_R0_FROM_R2, MemoryAccess::NonSeq);
            gba.sysbus.store_32(load_pc + 4, 0x0400_0100, MemoryAccess::NonSeq);
            gba.sysbus.store_32(load_pc + 8, INVALID_IO, MemoryAccess::NonSeq);
            gba.cpu.set_reg(0, 0x1357_9bdf);
            gba.cpu.set_reg(2, 0);
            gba.cpu.set_reg(3, 0xffff);
            gba.cpu.pc = IWRAM_BASE;
            gba.cpu.reload_pipeline32();

            // Only the timer reload value is pre-seeded; the CPU itself writes
            // the reload register and enables the timer through real STRH ops.
            gba.io_devs
                .timers
                .handle_write(REG_TM0CNT_L, 0xffff, &mut gba.scheduler);

            let mut captured_pc = None;
            let mut first_dma_bus_value = None;
            let mut invalid_load_pc = None;
            let mut invalid_load_result = None;
            for _ in 0..128 {
                if gba.cpu.get_next_pc() == load_pc && !gba.io_devs.dmac.is_active() {
                    invalid_load_pc = Some(gba.cpu.pc);
                    gba.single_step();
                    invalid_load_result = Some(gba.cpu.get_reg(0));
                    break;
                }

                let next_event = gba.scheduler.peek_next_timestamp().unwrap();
                gba.single_step();
                if gba.scheduler.timestamp() >= next_event {
                    gba.handle_events();
                }

                if captured_pc.is_none() {
                    captured_pc = gba.sysbus.dma_start_pc();
                    if captured_pc.is_some() {
                        // Isolate the first timer-triggered FIFO request so the
                        // continuously reloading timer cannot starve the CPU
                        // while this fixture executes the remaining NOPs.
                        gba.io_devs
                            .timers
                            .write_timer_ctl(0, 0, &mut gba.scheduler);
                    }
                }
                if first_dma_bus_value.is_none()
                    && gba.sysbus.dma_shared_bus_value() == SOURCE_WORD
                {
                    first_dma_bus_value = Some(gba.sysbus.dma_shared_bus_value());
                }
            }

            assert!(
                captured_pc.is_some(),
                "Timer0 FIFO request never captured a DMA start PC (NOP count {nop_count})"
            );
            assert_eq!(
                first_dma_bus_value,
                Some(SOURCE_WORD),
                "FIFO DMA never transferred its source word (NOP count {nop_count})"
            );
            assert!(
                invalid_load_result.is_some(),
                "CPU did not execute the invalid I/O load after {nop_count} NOPs"
            );

            // The first timer callback is reached after the first real NOP
            // in this model. The unused I/O address now follows the CPU
            // prefetch open-bus path; DMA residue visibility remains unproven.
            assert!(
                captured_pc.unwrap() >= IWRAM_BASE + 24
                    && captured_pc.unwrap() <= load_pc + 8,
                "unexpected timer/FIFO dispatch PC {captured_pc:?} for {nop_count} NOPs"
            );
            assert_eq!(
                invalid_load_pc,
                Some(load_pc + 8),
                "invalid-load pipeline PC mismatch for {nop_count} NOPs"
            );
            // This instruction stream has a nonzero prefetched word at the
            // invalid read. Do not mistake this for proof that DMA residue is
            // visible to the CPU; the expected hardware DMA value is still open.
            assert_ne!(
                invalid_load_result,
                Some(0),
                "unused I/O read incorrectly used the generic zero fallback for {nop_count} NOPs"
            );
            assert_eq!(gba.cpu.get_next_pc(), load_pc + 4);
        }
    }

    #[test]
    fn timer_fifo_dma_start_pc_tracks_dispatch_pc_after_four_or_five_instruction_advance() {
        use crate::iodev::consts::{REG_FIFO_A, REG_SOUNDCNT_X, REG_TM0CNT_L};

        for instruction_count in [4u32, 5] {
            let mut gba = test_gba();
            let source = 0x0200_0000;
            let source_word = 0xfeed_c0de;

            gba.io_devs.sound.handle_write(REG_SOUNDCNT_X, 1 << 7);
            for sample in 0..17 {
                gba.io_devs.sound.write_fifo(0, sample);
            }
            gba.sysbus
                .store_32(source, source_word, MemoryAccess::NonSeq);

            // DMA1 special timing, repeat, fixed FIFO destination, 32-bit burst.
            gba.io_devs.dmac.write_16(
                1,
                0,
                source as u16,
                &mut gba.scheduler,
            );
            gba.io_devs.dmac.write_16(
                1,
                2,
                (source >> 16) as u16,
                &mut gba.scheduler,
            );
            gba.io_devs.dmac.write_16(
                1,
                4,
                REG_FIFO_A as u16,
                &mut gba.scheduler,
            );
            gba.io_devs.dmac.write_16(
                1,
                6,
                (REG_FIFO_A >> 16) as u16,
                &mut gba.scheduler,
            );
            gba.io_devs.dmac.write_16(
                1,
                10,
                (1 << 15) | (1 << 9) | (3 << 12),
                &mut gba.scheduler,
            );

            // Timer0 overflows one cycle after being enabled. Advance to its
            // exact deadline, then model the PC reached after four/five ARM
            // instruction slots. This isolates capture timing from CPU fetch
            // timing; it does not claim to execute the Hades NOP sequence.
            gba.io_devs
                .timers
                .handle_write(REG_TM0CNT_L, 0xffff, &mut gba.scheduler);
            gba.io_devs
                .timers
                .write_timer_ctl(0, 1 << 7, &mut gba.scheduler);
            let event_deadline = gba.scheduler.peek_next_timestamp().unwrap();
            let timestamp_before_dispatch = gba.scheduler.timestamp();
            assert!(event_deadline > timestamp_before_dispatch);
            gba.scheduler
                .update(event_deadline - timestamp_before_dispatch);

            let dispatch_pc = 0x0800_0100 + instruction_count * 4;
            gba.cpu.pc = dispatch_pc;
            let dispatch_timestamp = gba.scheduler.timestamp();
            assert!(!gba.handle_events());

            assert_eq!(dispatch_timestamp, event_deadline);
            assert!(gba.io_devs.dmac.is_active());
            assert_eq!(gba.sysbus.dma_start_pc(), Some(dispatch_pc));

            let first_transfer_start = gba.scheduler.timestamp();
            gba.single_step();
            let first_transfer_end = gba.scheduler.timestamp();
            assert!(first_transfer_end > first_transfer_start);
            assert_eq!(gba.sysbus.dma_shared_bus_value(), source_word);
        }
    }

    #[cfg(feature = "debugger")]
    #[test]
    fn debugger_key_poll_raises_keypad_irq_once_per_condition_edge() {
        let mut gba = test_gba();
        let irq_mask = 1 << Interrupt::Keypad as u16;
        gba.io_devs.keycnt = (1 << 14) | 1;
        gba.io_devs.intc.interrupt_enable.0 |= irq_mask;
        gba.io_devs.keyinput = keypad::KEYINPUT_ALL_RELEASED & !1;

        gba.key_poll();
        assert_ne!(gba.io_devs.intc.interrupt_flags.get().value() & irq_mask, 0);

        gba.io_devs.intc.clear(irq_mask);
        gba.key_poll();
        assert_eq!(gba.io_devs.intc.interrupt_flags.get().value() & irq_mask, 0);
    }

    #[test]
    fn waking_from_stop_restores_the_run_limit_event() {
        let mut gba = test_gba();
        let previous_keyinput = keypad::KEYINPUT_ALL_RELEASED;
        let end_time = gba.scheduler.timestamp() + 100;

        gba.io_devs.keyinput = previous_keyinput & !1;
        gba.io_devs.keycnt = (1 << 14) | 1;
        gba.io_devs.intc.interrupt_enable.0 |= 1 << Interrupt::Keypad as u16;
        gba.io_devs.haltcnt = HaltState::Stop(previous_keyinput);
        gba.scheduler
            .schedule_at(EventType::RunLimitReached, end_time);
        let pending_events = gba.scheduler.num_pending_events();

        assert!(gba.resume_from_stop(previous_keyinput, end_time));
        assert_eq!(gba.io_devs.haltcnt, HaltState::Running);
        assert_eq!(gba.scheduler.num_pending_events(), pending_events);
    }

    #[test]
    fn ewram_and_iwram_mirrors_preserve_byte_halfword_and_word_accesses() {
        let mut gba = test_gba();
        let access = MemoryAccess::NonSeq;

        // EWRAM is 256 KiB and mirrors throughout its 16 MiB address region.
        gba.sysbus.store_8(0x0203_ffff, 0xa5, access);
        assert_eq!(gba.sysbus.load_8(0x0207_ffff, access), 0xa5);

        gba.sysbus.store_16(0x0203_fffe, 0xbeef, access);
        assert_eq!(gba.sysbus.load_16(0x0207_fffe, access), 0xbeef);

        gba.sysbus.store_32(0x0203_fffc, 0x1234_5678, access);
        assert_eq!(gba.sysbus.load_32(0x0207_fffc, access), 0x1234_5678);

        // The last aligned word in the 16 MiB EWRAM page aliases the final
        // word of the physical 256 KiB RAM.
        gba.sysbus.store_32(0x0203_fffc, 0xcafe_babe, access);
        assert_eq!(gba.sysbus.load_32(0x02ff_fffc, access), 0xcafe_babe);

        // IWRAM is 32 KiB and follows the same page-wide mirror rule.
        gba.sysbus.store_8(0x0300_7fff, 0x5a, access);
        assert_eq!(gba.sysbus.load_8(0x0300_ffff, access), 0x5a);

        gba.sysbus.store_16(0x0300_7ffe, 0xface, access);
        assert_eq!(gba.sysbus.load_16(0x0300_fffe, access), 0xface);

        gba.sysbus.store_32(0x0300_7ffc, 0x8765_4321, access);
        assert_eq!(gba.sysbus.load_32(0x0300_fffc, access), 0x8765_4321);

        gba.sysbus.store_32(0x0300_7ffc, 0x0bad_f00d, access);
        assert_eq!(gba.sysbus.load_32(0x03ff_fffc, access), 0x0bad_f00d);
    }

    #[test]
    fn uart_fifo_empty_irq_fires_when_last_queued_byte_moves_to_shift_register() {
        let mut gba = test_gba();
        // UART mode, FIFO enabled, TX enabled, serial IRQ enabled.
        // FIFO mode is enabled by a follow-up SIOCNT write after entering UART.
        gba.sysbus.store_16(0x0400_0128, 0x7400, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7500, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x0011, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x0022, MemoryAccess::NonSeq);

        let irq_mask = 1 << Interrupt::SerialCommunication as u16;
        assert_eq!(gba.interrupt_flags.get().value() & irq_mask, 0);

        // Removing the first byte leaves one queued byte, so the FIFO-empty
        // interrupt must not fire yet. The shift register remains occupied.
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x11));
        assert_eq!(gba.interrupt_flags.get().value() & irq_mask, 0);
        assert_eq!(gba.take_uart_transmit_byte(), None);

        assert!(!gba.complete_uart_transmit_byte());
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x22));

        // FIFO-empty is signalled as the final queued byte enters the shift
        // register, not when its stop bit later completes transmission.
        assert_ne!(gba.interrupt_flags.get().value() & irq_mask, 0);
        assert!(!gba.complete_uart_transmit_byte());
    }

    #[test]
    fn uart_cts_backpressure_preserves_fifo_and_only_gates_new_frames() {
        let mut gba = test_gba();
        // Enter UART mode, enable TX and CTS, then enable the four-byte FIFO.
        gba.sysbus.store_16(0x0400_0128, 0x7404, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7504, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x0011, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x0022, MemoryAccess::NonSeq);

        let irq_mask = 1 << Interrupt::SerialCommunication as u16;
        assert_eq!(gba.take_uart_transmit_byte(), None, "inactive CTS must hold the FIFO");
        assert_eq!(gba.interrupt_flags.get().value() & irq_mask, 0);

        gba.set_uart_cts_ready(true);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x11));

        // CTS changing during a frame must not cancel the in-flight byte.
        gba.set_uart_cts_ready(false);
        assert!(!gba.complete_uart_transmit_byte());

        // The second byte remains queued until CTS is asserted again.
        assert_eq!(gba.take_uart_transmit_byte(), None);
        assert_eq!(gba.interrupt_flags.get().value() & irq_mask, 0);
        gba.set_uart_cts_ready(true);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x22));
        assert_ne!(gba.interrupt_flags.get().value() & irq_mask, 0);
        assert!(!gba.complete_uart_transmit_byte());
    }


    #[test]
    fn stale_uart_generation_cannot_complete_a_newer_frame() {
        let mut gba = test_gba();
        // UART mode, TX enabled, FIFO enabled.
        gba.sysbus.store_16(0x0400_0128, 0x7500, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7500, MemoryAccess::NonSeq);
        for value in [0x11u16, 0x22, 0x33] {
            gba.sysbus.store_16(0x0400_012a, value, MemoryAccess::NonSeq);
        }

        let (_, first_generation) = gba.take_uart_transmit_frame_with_generation().expect("first frame");
        assert_eq!(gba.take_uart_transmit_byte(), None);
        gba.complete_uart_transmit_byte_for_generation(first_generation);

        let (_, second_generation) = gba.take_uart_transmit_frame_with_generation().expect("second frame");
        assert_ne!(first_generation, second_generation);
        assert!(!gba.complete_uart_transmit_byte_for_generation(first_generation));
        assert_eq!(gba.take_uart_transmit_byte(), None, "stale callback must not release frame two");

        gba.complete_uart_transmit_byte_for_generation(second_generation);
        assert_eq!(gba.take_uart_transmit_byte(), Some(0x33));
    }
    #[test]
    fn oversized_save_state_is_rejected_before_deserialization() {
        let bytes = vec![0; MAX_SAVE_STATE_SIZE + 1];

        assert!(matches!(
            decode_save_state(&bytes),
            Err(bincode::error::DecodeError::Other(
                "save state exceeds the maximum supported size"
            ))
        ));
    }

    #[test]
    fn uart_baud_change_preserves_in_flight_deadline_and_resets_next_frame_phase() {
        let mut gba = test_gba();
        // UART mode, TX enabled, FIFO enabled, initially 9,600 baud.
        gba.sysbus.store_16(0x0400_0128, 0x7d80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_0128, 0x7d80, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x11, MemoryAccess::NonSeq);
        gba.sysbus.store_16(0x0400_012a, 0x22, MemoryAccess::NonSeq);

        let first = gba.take_uart_transmit_frame().expect("first UART frame");
        let first_deadline = gba
            .scheduler
            .cycles_until_event(EventType::UartTransmitComplete)
            .expect("first frame completion must be scheduled");

        // A register bus write itself consumes a CPU cycle. Compare the
        // remaining deadline after that access, not against the old relative
        // countdown, to prove the in-flight absolute deadline did not move.
        let timestamp_before_control_write = gba.scheduler.timestamp();
        gba.sysbus.store_16(0x0400_0128, 0x7d81, MemoryAccess::NonSeq);
        let elapsed_during_control_write =
            gba.scheduler.timestamp() - timestamp_before_control_write;
        assert_eq!(
            gba.scheduler.cycles_until_event(EventType::UartTransmitComplete),
            Some(first_deadline.saturating_sub(elapsed_during_control_write))
        );
        assert_eq!(gba.uart_baud_rate(), Some(38_400));

        gba.complete_uart_transmit_byte();
        let second = gba.take_uart_transmit_frame().expect("second UART frame");
        let expected_second_cycles =
            (16_777_216u64 * second.bit_count() as u64) / 38_400;
        assert_eq!(
            gba.scheduler.cycles_until_event(EventType::UartTransmitComplete),
            Some(expected_second_cycles as usize),
            "the new baud rate must start with a clean fractional phase"
        );
        assert_eq!(first.bit_count(), second.bit_count());
    }

}
