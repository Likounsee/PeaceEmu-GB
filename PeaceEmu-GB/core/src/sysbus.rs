use serde::{Deserialize, Serialize};

use super::arm7tdmi::memory::{
    Addr, BusIO, DebugRead, MemoryAccess, MemoryAccessWidth, MemoryInterface,
};
use super::bios::Bios;
use super::cartridge::Cartridge;
use super::dma::DmaNotifer;
use super::iodev::{IoDevices, WaitControl};
use super::mgba_debug::DebugPort;
use super::sched::*;
use arm7tdmi::{self, Arm7tdmiCore};
use rustboyadvance_utils::{Shared, WeakPointer};

pub mod consts {
    pub const WORK_RAM_SIZE: usize = 256 * 1024;
    pub const INTERNAL_RAM_SIZE: usize = 32 * 1024;

    pub const BIOS_ADDR: u32 = 0x0000_0000;
    pub const EWRAM_ADDR: u32 = 0x0200_0000;
    pub const IWRAM_ADDR: u32 = 0x0300_0000;
    pub const IOMEM_ADDR: u32 = 0x0400_0000;
    pub const PALRAM_ADDR: u32 = 0x0500_0000;
    pub const VRAM_ADDR: u32 = 0x0600_0000;
    pub const OAM_ADDR: u32 = 0x0700_0000;
    pub const CART_BASE: u32 = 0x0800_0000;
    pub const GAMEPAK_WS0_LO: u32 = CART_BASE;
    pub const GAMEPAK_WS0_HI: u32 = 0x0900_0000;
    pub const GAMEPAK_WS1_LO: u32 = 0x0A00_0000;
    pub const GAMEPAK_WS1_HI: u32 = 0x0B00_0000;
    pub const GAMEPAK_WS2_LO: u32 = 0x0C00_0000;
    pub const GAMEPAK_WS2_HI: u32 = 0x0D00_0000;
    pub const SRAM_LO: u32 = 0x0E00_0000;
    pub const SRAM_HI: u32 = 0x0F00_0000;

    pub const PAGE_BIOS: usize = (BIOS_ADDR >> 24) as usize;
    pub const PAGE_EWRAM: usize = (EWRAM_ADDR >> 24) as usize;
    pub const PAGE_IWRAM: usize = (IWRAM_ADDR >> 24) as usize;
    pub const PAGE_IOMEM: usize = (IOMEM_ADDR >> 24) as usize;
    pub const PAGE_PALRAM: usize = (PALRAM_ADDR >> 24) as usize;
    pub const PAGE_VRAM: usize = (VRAM_ADDR >> 24) as usize;
    pub const PAGE_OAM: usize = (OAM_ADDR >> 24) as usize;
    pub const PAGE_GAMEPAK_WS0: usize = (GAMEPAK_WS0_LO >> 24) as usize;
    pub const PAGE_GAMEPAK_WS1: usize = (GAMEPAK_WS1_LO >> 24) as usize;
    pub const PAGE_GAMEPAK_WS2: usize = (GAMEPAK_WS2_LO >> 24) as usize;
    pub const PAGE_SRAM_LO: usize = (SRAM_LO >> 24) as usize;
    pub const PAGE_SRAM_HI: usize = (SRAM_HI >> 24) as usize;
}

use consts::*;

#[inline]
fn is_sram_address(addr: Addr) -> bool {
    matches!((addr >> 24) as usize, PAGE_SRAM_LO | PAGE_SRAM_HI)
}

#[inline]
fn is_gamepak_rom_address(addr: Addr) -> bool {
    let page = (addr >> 24) as usize;
    (PAGE_GAMEPAK_WS0..=PAGE_GAMEPAK_WS0 + 1).contains(&page)
        || (PAGE_GAMEPAK_WS1..=PAGE_GAMEPAK_WS1 + 1).contains(&page)
        || (PAGE_GAMEPAK_WS2..=PAGE_GAMEPAK_WS2 + 1).contains(&page)
}

#[inline]
fn dma_channel_can_read_gamepak(channel_id: usize) -> bool {
    channel_id != 0
}

/// I/O halfwords explicitly marked unused in the GBA register map.
/// Keep this shared by CPU and DMA decoding so both bus masters observe
/// the same unmapped/open-bus regions.
#[inline]
fn io_register_is_unused(offset: Addr) -> bool {
    matches!(
        offset & 0x00ff_ffff,
        0x004e..=0x004f
            | 0x0056..=0x005f
            | 0x008c..=0x008f
            | 0x00a8..=0x00af
            | 0x00e0..=0x00ff
            | 0x0110..=0x011f
            | 0x012c..=0x012f
            | 0x0138..=0x013f
            | 0x0144..=0x014f
            | 0x015c..=0x01ff
            | 0x020a..=0x02ff
            | 0x0302..=0x03ff
    )
}

/// Check whether an address is backed by an internal GBA memory region
/// that DMA can read. EWRAM, IWRAM and video-memory regions are mirrored
/// throughout their 16 MiB page; I/O is only decoded in its 1 KiB block,
/// plus the undocumented 4-byte register mirrored every 64 KiB.
#[inline]
fn is_dma_internal_source_address(addr: Addr) -> bool {
    let page = (addr >> 24) as usize;
    match page {
        PAGE_EWRAM | PAGE_IWRAM | PAGE_PALRAM | PAGE_VRAM | PAGE_OAM => true,
        PAGE_IOMEM => {
            let offset = addr & 0x00ff_ffff;
            (offset <= 0x03ff && !io_register_is_unused(offset))
                || (0x0800..=0x0803).contains(&(offset & 0xffff))
        }
        _ => false,
    }
}

/// DMA cannot read BIOS, SRAM, or unmapped address space. These reads
/// retain the shared DMA data latch rather than consulting the CPU's
/// instruction-prefetch open-bus path.
#[inline]
fn dma_source_uses_open_bus(channel_id: usize, addr: Addr) -> bool {
    let internal_memory = is_dma_internal_source_address(addr);
    let accessible_gamepak_rom =
        is_gamepak_rom_address(addr) && dma_channel_can_read_gamepak(channel_id);

    !(internal_memory || accessible_gamepak_rom)
}

/// Unmapped I/O reads on the DMA source bus expose the CPU's prefetched
/// instruction value. Other inaccessible DMA sources reuse that channel's latch.
#[inline]
fn dma_source_uses_cpu_prefetch(addr: Addr) -> bool {
    (addr >> 24) as usize == PAGE_IOMEM && !is_dma_internal_source_address(addr)
}

/// The GBA's ordinary I/O register aperture is exactly 1 KiB. The extended
/// WRAM wait-state register is mirrored every 64 KiB at offsets ending in
/// 0x0800..=0x0803; mGBA's debug port is separately decoded at 0x04FF_F600..=0x04FF_F781.
#[inline]
fn io_read_access_is_mapped(offset: Addr, width: MemoryAccessWidth) -> bool {
    // CPU halfword accesses are aligned down; byte accesses select the
    // containing halfword. Word accesses are aligned to four bytes and use
    // their lower halfword to decide whether the word is mapped.
    let register = match width {
        MemoryAccessWidth::MemoryAccess8 | MemoryAccessWidth::MemoryAccess16 => offset & !1,
        MemoryAccessWidth::MemoryAccess32 => offset & !3,
    };

    !io_register_is_unused(register)
        && (register <= 0x03fe
            || matches!(register & 0xffff, 0x0800 | 0x0802)
            || DebugPort::is_debug_access(IOMEM_ADDR + register))
}

#[inline]
fn dma_open_bus_halfword(value: u32, addr: Addr) -> u16 {
    (value >> ((addr & 2) * 8)) as u16
}

#[inline]
fn dma_io_read_is_open_bus_16(addr: Addr) -> bool {
    matches!(dma_io_register_read(addr), Some(DmaIoRegisterRead::OpenBus))
}

#[inline]
fn dma_io_read_is_open_bus_32(addr: Addr) -> bool {
    let addr = addr & !3;
    dma_io_read_is_open_bus_16(addr) && dma_io_read_is_open_bus_16(addr + 2)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DmaIoRegisterRead {
    OpenBus,
    Zero,
    Control { channel_id: usize },
}

/// SAD/DAD are write-only (open bus), CNT_L reads as zero, and CNT_H
/// remains readable when accessed as a DMA source.
#[inline]
fn dma_control_read_mask(channel_id: usize) -> u16 {
    if channel_id == 3 {
        0xffe0
    } else {
        0xf7e0
    }
}

/// I/O halfwords documented as write-only in the GBA register map.
/// Reads from these registers must expose the CPU open bus, not the
/// emulator's internal device state.
#[inline]
fn io_register_is_write_only(addr: Addr) -> bool {
    matches!(
        addr & 0xffff,
        0x0010..=0x003f
    ) || matches!(
        addr & 0xffff,
        0x0040..=0x0046
            | 0x0054
            | 0x00a0..=0x00a7
            | 0x0301
    )
}

/// 32-bit I/O fragments whose lower halfword is write-only. A readable
/// lower halfword followed by an unused or write-only upper halfword is not
/// an open-bus word; the upper half contributes zero instead.
#[inline]
fn io_word_is_write_only(addr: Addr) -> bool {
    matches!(
        addr & 0xffff & !3,
        0x0010..=0x003c
            | 0x0040
            | 0x0044
            | 0x0054
            | 0x00a0
            | 0x00a4
    )
}


fn dma_io_register_read(addr: Addr) -> Option<DmaIoRegisterRead> {
    const DMA_REG_BASE: Addr = 0x0400_00b0;
    const DMA_REG_END: Addr = 0x0400_00df;

    let addr = addr & !1;
    if !(DMA_REG_BASE..=DMA_REG_END).contains(&addr) {
        return None;
    }

    let offset = addr - DMA_REG_BASE;
    let channel_id = (offset / 12) as usize;
    Some(match offset % 12 {
        0 | 2 | 4 | 6 => DmaIoRegisterRead::OpenBus,
        8 => DmaIoRegisterRead::Zero,
        10 => DmaIoRegisterRead::Control { channel_id },
        _ => DmaIoRegisterRead::Zero,
    })
}
#[inline]
fn dma_channel_can_write_gamepak(channel_id: usize) -> bool {
    channel_id == 3
}

/// Check whether a DMA master can access palette RAM, VRAM, or OAM
/// in the current display phase. Other address regions are unaffected.
#[inline]
fn dma_video_access_allowed(
    addr: Addr,
    vblank: bool,
    hblank: bool,
    force_blank: bool,
    hblank_interval_free: bool,
) -> bool {
    let page = (addr >> 24) as usize;
    match page {
        PAGE_PALRAM | PAGE_VRAM => force_blank || vblank || hblank,
        PAGE_OAM => force_blank || vblank || (hblank && hblank_interval_free),
        _ => true,
    }
}

/// Reconstruct the Thumb open-bus word from the two instructions currently
/// represented by the CPU pipeline.
///
/// r15 is the next-fetch PC (the executing instruction is at r15 - 4).
/// The BIOS/OAM aligned case needs [$+6], which this two-slot pipeline does
/// not expose; the returned value there is intentionally only a fallback.
/// IWRAM's OldLO/OldHI can also be overwritten by a preceding data load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CpuOpenBusLatch {
    old_lo: Option<u16>,
    old_hi: Option<u16>,
}

impl CpuOpenBusLatch {
    #[inline]
    pub(crate) fn from_word(value: Option<u32>) -> Self {
        match value {
            Some(value) => Self {
                old_lo: Some(value as u16),
                old_hi: Some((value >> 16) as u16),
            },
            None => Self::default(),
        }
    }

    #[inline]
    pub(crate) fn from_lanes(old_lo: Option<u16>, old_hi: Option<u16>) -> Self {
        Self { old_lo, old_hi }
    }

    #[inline]
    fn update_word(&mut self, value: u32) {
        self.old_lo = Some(value as u16);
        self.old_hi = Some((value >> 16) as u16);
    }

    #[inline]
    fn update_halfword(&mut self, addr: Addr, value: u16) {
        if addr & 2 == 0 {
            self.old_lo = Some(value);
        } else {
            self.old_hi = Some(value);
        }
    }

    #[inline]
    fn old_lo_or(&self, fallback: u16) -> u16 {
        self.old_lo.unwrap_or(fallback)
    }

    #[inline]
    fn old_hi_or(&self, fallback: u16) -> u16 {
        self.old_hi.unwrap_or(fallback)
    }
}

#[inline]
fn thumb_open_bus_value(
    page: usize,
    r15: Addr,
    decoded: u16,
    prefetched: u16,
    latch: CpuOpenBusLatch,
) -> u32 {
    let mut value = prefetched as u32;
    match page {
        PAGE_BIOS | PAGE_OAM => {
            // Non-aligned BIOS/OAM matches [$+2] in LSW and [$+4] in MSW.
            // For aligned instructions GBATEK requires [$+4]/[$+6]; [$+6]
            // is not available in the current CPU pipeline representation.
            value <<= 16;
            value |= decoded as u32;
        }
        PAGE_IWRAM => {
            // LDR data can replace OldLO/OldHI; otherwise both are [$+2].
            let old_lo = latch.old_lo_or(decoded);
            let old_hi = latch.old_hi_or(decoded);
            if r15 & 3 == 0 {
                value |= (old_hi as u32) << 16;
            } else {
                value <<= 16;
                value |= old_lo as u32;
            }
        }
        _ => value |= value << 16,
    }
    value
}

/// mGBA's reference model qualifies the shared DMA bus by the PC advancing
/// exactly one instruction after DMA activation. Keep this predicate isolated
/// from `read_invalid` until the hardware timing boundary is validated.
#[cfg(test)]
#[inline]
fn dma_open_bus_pc_window_matches(start_pc: Addr, current_pc: Addr, thumb: bool) -> bool {
    current_pc.wrapping_sub(start_pc) == if thumb { 2 } else { 4 }
}

#[inline]
fn sram_access_cycles(byte_cycles: usize, width: MemoryAccessWidth) -> usize {
    byte_cycles
        * match width {
            MemoryAccessWidth::MemoryAccess8 => 1,
            MemoryAccessWidth::MemoryAccess16 => 2,
            MemoryAccessWidth::MemoryAccess32 => 4,
        }
}

#[inline]
fn ewram_is_enabled(extended_waitcnt: u32) -> bool {
    extended_waitcnt & (1 << 5) != 0
}

#[inline]
fn pc_uses_iwram_open_bus(pc: Addr, extended_waitcnt: u32) -> bool {
    match (pc >> 24) as usize {
        PAGE_IWRAM => true,
        PAGE_EWRAM => !ewram_is_enabled(extended_waitcnt),
        _ => false,
    }
}

/// Read a cycle-table entry without assuming deserialized save-state data has
/// retained the expected table length. Missing entries use the open-bus
/// default of one cycle rather than invoking undefined behaviour.
#[inline(always)]
fn cycle_table_value(table: &[usize], page: usize) -> usize {
    table.get(page).copied().unwrap_or(1)
}

// Only the first 15 entries are actually used, the rest are dummy entries for open-bus
const CYCLE_LUT_SIZE: usize = 0x100;

#[derive(Serialize, Deserialize, Clone)]
struct CycleLookupTables {
    n_cycles32: Box<[usize]>,
    s_cycles32: Box<[usize]>,
    n_cycles16: Box<[usize]>,
    s_cycles16: Box<[usize]>,
}

impl Default for CycleLookupTables {
    fn default() -> CycleLookupTables {
        CycleLookupTables {
            n_cycles32: vec![1; CYCLE_LUT_SIZE].into_boxed_slice(),
            s_cycles32: vec![1; CYCLE_LUT_SIZE].into_boxed_slice(),
            n_cycles16: vec![1; CYCLE_LUT_SIZE].into_boxed_slice(),
            s_cycles16: vec![1; CYCLE_LUT_SIZE].into_boxed_slice(),
        }
    }
}

impl CycleLookupTables {
    pub fn init(&mut self) {
        self.n_cycles32[PAGE_EWRAM] = 6;
        self.s_cycles32[PAGE_EWRAM] = 6;
        self.n_cycles16[PAGE_EWRAM] = 3;
        self.s_cycles16[PAGE_EWRAM] = 3;

        self.n_cycles32[PAGE_OAM] = 2;
        self.s_cycles32[PAGE_OAM] = 2;
        self.n_cycles16[PAGE_OAM] = 1;
        self.s_cycles16[PAGE_OAM] = 1;

        self.n_cycles32[PAGE_VRAM] = 2;
        self.s_cycles32[PAGE_VRAM] = 2;
        self.n_cycles16[PAGE_VRAM] = 1;
        self.s_cycles16[PAGE_VRAM] = 1;

        self.n_cycles32[PAGE_PALRAM] = 2;
        self.s_cycles32[PAGE_PALRAM] = 2;
        self.n_cycles16[PAGE_PALRAM] = 1;
        self.s_cycles16[PAGE_PALRAM] = 1;
    }

    pub fn update_extended_waitcnt(&mut self, value: u32) {
        // With bit 5 clear, the EWRAM window mirrors the 32 KiB IWRAM.
        // It therefore uses the IWRAM's one-cycle access timing.
        if !ewram_is_enabled(value) {
            self.n_cycles16[PAGE_EWRAM] = 1;
            self.s_cycles16[PAGE_EWRAM] = 1;
            self.n_cycles32[PAGE_EWRAM] = 1;
            self.s_cycles32[PAGE_EWRAM] = 1;
            return;
        }

        let wait_states = 15 - ((value >> 24) & 0x0f) as usize;
        // Encoding 0xF locks the hardware bus. The scheduler cannot model a
        // permanent lock yet, so preserve the last finite EWRAM timing.
        if wait_states == 0 {
            return;
        }

        let halfword_cycles = wait_states + 1;
        self.n_cycles16[PAGE_EWRAM] = halfword_cycles;
        self.s_cycles16[PAGE_EWRAM] = halfword_cycles;
        self.n_cycles32[PAGE_EWRAM] = halfword_cycles * 2;
        self.s_cycles32[PAGE_EWRAM] = halfword_cycles * 2;
    }

    pub fn update_gamepak_waitstates(&mut self, waitcnt: WaitControl) {
        static S_GAMEPAK_NSEQ_CYCLES: [usize; 4] = [4, 3, 2, 8];
        static S_GAMEPAK_WS0_SEQ_CYCLES: [usize; 2] = [2, 1];
        static S_GAMEPAK_WS1_SEQ_CYCLES: [usize; 2] = [4, 1];
        static S_GAMEPAK_WS2_SEQ_CYCLES: [usize; 2] = [8, 1];

        let ws0_first_access = waitcnt.ws0_first_access() as usize;
        let ws1_first_access = waitcnt.ws1_first_access() as usize;
        let ws2_first_access = waitcnt.ws2_first_access() as usize;
        let ws0_second_access = waitcnt.ws0_second_access() as usize;
        let ws1_second_access = waitcnt.ws1_second_access() as usize;
        let ws2_second_access = waitcnt.ws2_second_access() as usize;

        // update SRAM access
        let sram_wait_cycles = 1 + S_GAMEPAK_NSEQ_CYCLES[waitcnt.sram_wait_control() as usize];
        for page in [PAGE_SRAM_LO, PAGE_SRAM_HI] {
            self.n_cycles32[page] = sram_wait_cycles;
            self.s_cycles32[page] = sram_wait_cycles;
            self.n_cycles16[page] = sram_wait_cycles;
            self.s_cycles16[page] = sram_wait_cycles;
        }

        // update both pages of each waitstate
        for i in 0..2 {
            self.n_cycles16[PAGE_GAMEPAK_WS0 + i] = 1 + S_GAMEPAK_NSEQ_CYCLES[ws0_first_access];
            self.s_cycles16[PAGE_GAMEPAK_WS0 + i] = 1 + S_GAMEPAK_WS0_SEQ_CYCLES[ws0_second_access];

            self.n_cycles16[PAGE_GAMEPAK_WS1 + i] = 1 + S_GAMEPAK_NSEQ_CYCLES[ws1_first_access];
            self.s_cycles16[PAGE_GAMEPAK_WS1 + i] = 1 + S_GAMEPAK_WS1_SEQ_CYCLES[ws1_second_access];

            self.n_cycles16[PAGE_GAMEPAK_WS2 + i] = 1 + S_GAMEPAK_NSEQ_CYCLES[ws2_first_access];
            self.s_cycles16[PAGE_GAMEPAK_WS2 + i] = 1 + S_GAMEPAK_WS2_SEQ_CYCLES[ws2_second_access];

            // ROM 32bit accesses are split into two 16bit accesses 1N+1S
            self.n_cycles32[PAGE_GAMEPAK_WS0 + i] =
                self.n_cycles16[PAGE_GAMEPAK_WS0 + i] + self.s_cycles16[PAGE_GAMEPAK_WS0 + i];
            self.n_cycles32[PAGE_GAMEPAK_WS1 + i] =
                self.n_cycles16[PAGE_GAMEPAK_WS1 + i] + self.s_cycles16[PAGE_GAMEPAK_WS1 + i];
            self.n_cycles32[PAGE_GAMEPAK_WS2 + i] =
                self.n_cycles16[PAGE_GAMEPAK_WS2 + i] + self.s_cycles16[PAGE_GAMEPAK_WS2 + i];

            self.s_cycles32[PAGE_GAMEPAK_WS0 + i] = 2 * self.s_cycles16[PAGE_GAMEPAK_WS0 + i];
            self.s_cycles32[PAGE_GAMEPAK_WS1 + i] = 2 * self.s_cycles16[PAGE_GAMEPAK_WS1 + i];
            self.s_cycles32[PAGE_GAMEPAK_WS2 + i] = 2 * self.s_cycles16[PAGE_GAMEPAK_WS2 + i];
        }
    }
}

#[derive(Clone)]
pub struct SysBus {
    pub io: Shared<IoDevices>,
    scheduler: Shared<Scheduler>,
    arm_core: WeakPointer<Arm7tdmiCore<SysBus>>,

    pub(crate) bios: Bios,
    pub(crate) ewram: Box<[u8]>,
    pub(crate) iwram: Box<[u8]>,
    pub cartridge: Cartridge,

    cycle_luts: CycleLookupTables,

    // Per-channel source latches used by DMA reads from inaccessible memory.
    // These are distinct from the shared bus residue visible to CPU open-bus reads after DMA.
    dma_bus_values: [u32; 4],
    // Shared bus residue updated by each completed DMA transfer unit.
    dma_shared_bus_value: u32,
    // CPU PC captured when a DMA request becomes active: immediately at an
    // immediate-start CNT_H write, or at dispatch for timed requests.
    dma_start_pc: Option<Addr>,
    // Two independently updated halfword lanes used by the CPU pipeline model.
    cpu_open_bus_latch: CpuOpenBusLatch,
    // IWRAM's data-bus residue is independent: byte/halfword accesses only
    // replace the addressed lanes, while every IWRAM access exposes all 32 bits.
    iwram_open_bus: u32,

    pub trace_access: bool,
}

pub type SysBusPtr = WeakPointer<SysBus>;

impl SchedulerConnect for SysBus {
    fn connect_scheduler(&mut self, scheduler: SharedScheduler) {
        self.scheduler = scheduler.clone();
        self.io.connect_scheduler(scheduler.clone());
    }
}

impl SysBus {
    /// DMA source reads that are electrically unavailable return the previous
    /// DMA bus value instead of reading the backing cartridge/backup device.
    #[inline]
    fn dma_read_io_16(&self, channel_id: usize, addr: Addr) -> Option<u16> {
        let addr = addr & !1;
        match dma_io_register_read(addr)? {
            // The I/O bus is 32-bit: a halfword access selects the lane
            // addressed by A1 rather than always exposing the low half.
            DmaIoRegisterRead::OpenBus => {
                Some(dma_open_bus_halfword(self.dma_bus_value(channel_id), addr))
            },
            DmaIoRegisterRead::Zero => Some(0),
            DmaIoRegisterRead::Control { channel_id } => {
                Some(self.io.dmac.read_16(channel_id, 10) & dma_control_read_mask(channel_id))
            }
        }
    }

    #[inline]
    fn dma_read_io_32(&self, channel_id: usize, addr: Addr) -> Option<u32> {
        let addr = addr & !3;
        let low = self.dma_read_io_16(channel_id, addr)?;
        let high = self.dma_read_io_16(channel_id, addr + 2)?;
        Some((low as u32) | ((high as u32) << 16))
    }

    #[inline]
    pub(crate) fn dma_load_16(
        &mut self,
        channel_id: usize,
        addr: Addr,
        access: MemoryAccess,
    ) -> u16 {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess16);
        let gpu = &self.io.gpu;
        if dma_source_uses_cpu_prefetch(addr) {
            return self.read_invalid(addr) as u16;
        }
        if dma_source_uses_open_bus(channel_id, addr)
            || !dma_video_access_allowed(
                addr,
                gpu.dispstat.vblank_flag,
                gpu.dispstat.hblank_flag,
                gpu.dispcnt.force_blank,
                gpu.dispcnt.hblank_interval_free,
            )
        {
            return dma_open_bus_halfword(self.dma_bus_value(channel_id), addr);
        }

        if let Some(value) = self.dma_read_io_16(channel_id, addr) {
            // Write-only DMA address registers expose the existing bus value;
            // reading them must not collapse the other half of the 32-bit latch.
            if !dma_io_read_is_open_bus_16(addr) {
                self.set_dma_bus_value(channel_id, (value as u32) | ((value as u32) << 16));
            }
            return value;
        }

        let value = self.read_16(addr);
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess16, value as u32);
        self.set_dma_bus_value(channel_id, (value as u32) | ((value as u32) << 16));
        value
    }

    #[inline]
    pub(crate) fn dma_load_32(
        &mut self,
        channel_id: usize,
        addr: Addr,
        access: MemoryAccess,
    ) -> u32 {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess32);
        let gpu = &self.io.gpu;
        if dma_source_uses_cpu_prefetch(addr) {
            return self.read_invalid(addr);
        }
        if dma_source_uses_open_bus(channel_id, addr)
            || !dma_video_access_allowed(
                addr,
                gpu.dispstat.vblank_flag,
                gpu.dispstat.hblank_flag,
                gpu.dispcnt.force_blank,
                gpu.dispcnt.hblank_interval_free,
            )
        {
            return self.dma_bus_value(channel_id);
        }

        if let Some(value) = self.dma_read_io_32(channel_id, addr) {
            // A 32-bit read composed entirely of write-only fragments is
            // electrically open bus and therefore leaves the latch untouched.
            if !dma_io_read_is_open_bus_32(addr) {
                self.set_dma_bus_value(channel_id, value);
            }
            return value;
        }

        let value = self.read_32(addr);
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess32, value);
        self.set_dma_bus_value(channel_id, value);
        value
    }

    /// Perform a DMA write while applying restrictions specific to the DMA bus.
    ///
    /// Game Pak SRAM is not a valid DMA destination. Keep the normal bus timing,
    /// but suppress the write so DMA cannot modify SRAM/Flash backup media.
    #[inline]
    pub(crate) fn dma_store_16(&mut self, channel_id: usize, addr: Addr, value: u16, access: MemoryAccess) {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess16);
        self.dma_shared_bus_value = (value as u32) | ((value as u32) << 16);
        let gpu = &self.io.gpu;
        let video_access_allowed = dma_video_access_allowed(
            addr,
            gpu.dispstat.vblank_flag,
            gpu.dispstat.hblank_flag,
            gpu.dispcnt.force_blank,
            gpu.dispcnt.hblank_interval_free,
        );
        if !is_sram_address(addr)
            && (dma_channel_can_write_gamepak(channel_id) || !is_gamepak_rom_address(addr))
            && video_access_allowed
        {
            self.write_16(addr, value);
            self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess16, value as u32);
        }
    }

    #[inline]
    pub(crate) fn dma_store_32(&mut self, channel_id: usize, addr: Addr, value: u32, access: MemoryAccess) {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess32);
        self.dma_shared_bus_value = value;
        let gpu = &self.io.gpu;
        let video_access_allowed = dma_video_access_allowed(
            addr,
            gpu.dispstat.vblank_flag,
            gpu.dispstat.hblank_flag,
            gpu.dispcnt.force_blank,
            gpu.dispcnt.hblank_interval_free,
        );
        if !is_sram_address(addr)
            && (dma_channel_can_write_gamepak(channel_id) || !is_gamepak_rom_address(addr))
            && video_access_allowed
        {
            self.write_32(addr, value);
            self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess32, value);
        }
    }

    pub fn new_with_memories(
        scheduler: Shared<Scheduler>,
        io: Shared<IoDevices>,
        cartridge: Cartridge,
        bios_rom: Box<[u8]>,
        ewram: Box<[u8]>,
        iwram: Box<[u8]>,
    ) -> SysBus {
        let mut luts = CycleLookupTables::default();
        luts.init();
        luts.update_gamepak_waitstates(io.waitcnt);
        luts.update_extended_waitcnt(io.extended_waitcnt);

        SysBus {
            io,
            scheduler,
            arm_core: WeakPointer::default(),
            cartridge,

            bios: Bios::new(bios_rom),
            ewram,
            iwram,
            cycle_luts: luts,
            dma_bus_values: [0; 4],
            dma_shared_bus_value: 0,
            dma_start_pc: None,
            cpu_open_bus_latch: CpuOpenBusLatch::default(),
            iwram_open_bus: 0,
            trace_access: false,
        }
    }

    pub fn new(
        scheduler: Shared<Scheduler>,
        io: Shared<IoDevices>,
        bios_rom: Box<[u8]>,
        cartridge: Cartridge,
    ) -> SysBus {
        let ewram = vec![0; WORK_RAM_SIZE].into_boxed_slice();
        let iwram = vec![0; INTERNAL_RAM_SIZE].into_boxed_slice();
        SysBus::new_with_memories(scheduler, io, cartridge, bios_rom, ewram, iwram)
    }

    pub fn set_ewram(&mut self, buffer: Box<[u8]>) {
        self.ewram = buffer;
    }

    pub fn set_iwram(&mut self, buffer: Box<[u8]>) {
        self.iwram = buffer;
    }

    /// Move the physical EWRAM allocation out after the AGB compatibility handoff.
    /// The bus is no longer executed after this operation.
    pub(crate) fn take_ewram(&mut self) -> Box<[u8]> {
        let len = self.ewram.len();
        std::mem::replace(&mut self.ewram, vec![0; len].into_boxed_slice())
    }

    /// Move the physical IWRAM allocation out after the AGB compatibility handoff.
    /// The bus is no longer executed after this operation.
    pub(crate) fn take_iwram(&mut self) -> Box<[u8]> {
        let len = self.iwram.len();
        std::mem::replace(&mut self.iwram, vec![0; len].into_boxed_slice())
    }

    #[inline]
    pub(crate) fn cpu_open_bus_latch(&self) -> CpuOpenBusLatch {
        self.cpu_open_bus_latch
    }

    #[inline]
    pub(crate) fn set_cpu_open_bus_latch(&mut self, latch: CpuOpenBusLatch) {
        self.cpu_open_bus_latch = latch;
    }

    #[inline]
    fn dma_control_channel_for_access(addr: Addr, width: MemoryAccessWidth) -> Option<usize> {
        if addr & 0xff00_0000 != IOMEM_ADDR {
            return None;
        }

        let access_start = addr & 0x00ff_ffff;
        let access_bytes = match width {
            MemoryAccessWidth::MemoryAccess8 => 1,
            MemoryAccessWidth::MemoryAccess16 => 2,
            MemoryAccessWidth::MemoryAccess32 => 4,
        };
        let access_end = access_start + access_bytes - 1;

        (0usize..4).find(|channel| {
            let control_start = 0xba + *channel as u32 * 12;
            access_start <= control_start + 1 && access_end >= control_start
        })
    }

    #[inline]
    fn capture_immediate_dma_start_pc(&mut self, channel: usize, previous_control: u16) {
        let current_control = self.io.dmac.read_16(channel, 10);
        let was_disabled = previous_control & (1 << 15) == 0;
        let is_enabled = current_control & (1 << 15) != 0;
        let starts_immediately = current_control & (3 << 12) == 0;

        if was_disabled && is_enabled && starts_immediately {
            self.dma_start_pc = Some(self.arm_core.pc);
        }
    }

    #[inline]
    fn update_iwram_open_bus(&mut self, addr: Addr, width: MemoryAccessWidth, value: u32) {
        let is_iwram_bus = addr & 0xff00_0000 == IWRAM_ADDR
            || (addr & 0xff00_0000 == EWRAM_ADDR
                && !ewram_is_enabled(self.io.extended_waitcnt));
        if !is_iwram_bus {
            return;
        }

        match width {
            MemoryAccessWidth::MemoryAccess8 => {
                let shift = (addr & 3) * 8;
                self.iwram_open_bus =
                    (self.iwram_open_bus & !(0xff << shift)) | ((value & 0xff) << shift);
            }
            MemoryAccessWidth::MemoryAccess16 => {
                let shift = (addr & 2) * 8;
                self.iwram_open_bus =
                    (self.iwram_open_bus & !(0xffff << shift)) | ((value & 0xffff) << shift);
            }
            MemoryAccessWidth::MemoryAccess32 => self.iwram_open_bus = value,
        }
    }

    #[inline]
    pub(crate) fn iwram_open_bus_value(&self) -> u32 {
        self.iwram_open_bus
    }

    #[inline]
    pub(crate) fn set_iwram_open_bus_value(&mut self, value: u32) {
        self.iwram_open_bus = value;
    }

    #[inline]
    pub(crate) fn dma_bus_value(&self, channel_id: usize) -> u32 {
        self.dma_bus_values.get(channel_id).copied().unwrap_or(0)
    }

    #[inline]
    pub(crate) fn set_dma_bus_value(&mut self, channel_id: usize, value: u32) {
        if let Some(latch) = self.dma_bus_values.get_mut(channel_id) {
            *latch = value;
        }
    }

    #[inline]
    pub(crate) fn dma_bus_values(&self) -> [u32; 4] {
        self.dma_bus_values
    }

    #[inline]
    pub(crate) fn set_dma_bus_values(&mut self, values: [u32; 4]) {
        self.dma_bus_values = values;
    }

    #[inline]
    pub(crate) fn dma_shared_bus_value(&self) -> u32 {
        self.dma_shared_bus_value
    }

    #[inline]
    pub(crate) fn set_dma_start_pc(&mut self, pc: Addr) {
        self.dma_start_pc = Some(pc);
    }

    #[inline]
    pub(crate) fn dma_start_pc(&self) -> Option<Addr> {
        self.dma_start_pc
    }

    #[inline]
    pub(crate) fn set_dma_open_bus_state(&mut self, bus_value: u32, start_pc: Option<Addr>) {
        self.dma_shared_bus_value = bus_value;
        self.dma_start_pc = start_pc;
    }

    pub fn get_ewram(&self) -> &[u8] {
        &self.ewram
    }

    pub fn get_iwram(&self) -> &[u8] {
        &self.iwram
    }

    pub fn set_io_devices(&mut self, io_devs: Shared<IoDevices>) {
        self.io = io_devs;
    }

    /// must be called whenever this object is instanciated
    pub fn init(&mut self, arm_core: WeakPointer<Arm7tdmiCore<SysBus>>) {
        self.arm_core = arm_core.clone();
        self.bios.connect_arm_core(arm_core);
        let ptr = SysBusPtr::new(self as *mut SysBus);
        // HACK
        self.io.set_sysbus_ptr(ptr);
    }

    /// Whether the ARM instruction currently being executed is fetched from
    /// the protected GBA BIOS address range. DISPCNT.3 is only writable there.
    #[inline]
    pub(crate) fn cpu_is_executing_bios(&self) -> bool {
        self.arm_core.pc >= 8 && self.arm_core.get_next_pc() < 0x4000
    }

    pub fn on_waitcnt_written(&mut self, waitcnt: WaitControl) {
        self.cycle_luts.update_gamepak_waitstates(waitcnt);
    }

    pub fn on_extended_waitcnt_written(&mut self, value: u32) {
        self.cycle_luts.update_extended_waitcnt(value);
    }
    pub fn idle_cycle(&mut self) {
        self.scheduler.update(1);
    }

    #[inline(always)]
    pub fn add_cycles(&mut self, addr: Addr, access: MemoryAccess, width: MemoryAccessWidth) {
        use MemoryAccess::*;
        use MemoryAccessWidth::*;
        let page = ((addr >> 24) & 0xF) as usize;

        let cycles = if page == PAGE_SRAM_LO || page == PAGE_SRAM_HI {
            // Game Pak SRAM has an 8-bit data bus. Wider accesses are split
            // into two or four byte transactions, each paying the SRAM wait.
            let byte_cycles = match access {
                NonSeq => cycle_table_value(&self.cycle_luts.n_cycles16, page),
                Seq => cycle_table_value(&self.cycle_luts.s_cycles16, page),
            };
            sram_access_cycles(byte_cycles, width)
        } else {
            match width {
                MemoryAccess8 | MemoryAccess16 => match access {
                    NonSeq => cycle_table_value(&self.cycle_luts.n_cycles16, page),
                    Seq => cycle_table_value(&self.cycle_luts.s_cycles16, page),
                },
                MemoryAccess32 => match access {
                    NonSeq => cycle_table_value(&self.cycle_luts.n_cycles32, page),
                    Seq => cycle_table_value(&self.cycle_luts.s_cycles32, page),
                },
            }
        };

        self.scheduler.update(cycles);
    }

    /// Helper for "open-bus" accesses
    /// http://problemkaputt.de/gbatek.htm#gbaunpredictablethings
    /// Reading from Unused Memory (00004000-01FFFFFF,10000000-FFFFFFFF)
    /// `addr` is considered to be an address of
    fn read_invalid(&mut self, addr: Addr) -> u32 {
        warn!("invalid read @{:08x}", addr);
        let value = match self.arm_core.cpsr.state() {
            arm7tdmi::CpuState::ARM => self.arm_core.get_prefetched_opcode(),
            arm7tdmi::CpuState::THUMB => {
                // For THUMB code the result consists of two 16bit fragments and depends on the address area
                // and alignment where the opcode was stored.

                let decoded = self.arm_core.get_decoded_opcode() as u16; // [$+2]
                let prefetched = self.arm_core.get_prefetched_opcode() as u16; // [$+4]
                let pc_page = (self.arm_core.pc >> 24) as usize;
                let iwram_mapped = pc_uses_iwram_open_bus(
                    self.arm_core.pc,
                    self.io.extended_waitcnt,
                );
                thumb_open_bus_value(
                    if iwram_mapped { PAGE_IWRAM } else { pc_page },
                    self.arm_core.pc,
                    decoded,
                    prefetched,
                    if iwram_mapped {
                        CpuOpenBusLatch::from_word(Some(self.iwram_open_bus))
                    } else {
                        self.cpu_open_bus_latch
                    },
                )
            }
        };
        value >> ((addr & 3) << 3)
    }
}

/// EWRAM and IWRAM offsets are masked to their physical capacities, implementing
/// the hardware mirrors while keeping every backing-slice access in bounds.
impl BusIO for SysBus {
    #[inline]
    fn read_32(&mut self, addr: Addr) -> u32 {
        match addr & 0xff000000 {
            BIOS_ADDR => {
                if addr <= 0x3ffc {
                    self.bios.read_32(addr)
                } else {
                    self.read_invalid(addr)
                }
            }
            EWRAM_ADDR => {
                if ewram_is_enabled(self.io.extended_waitcnt) {
                    self.ewram.read_32(addr & 0x3_fffc)
                } else {
                    self.iwram.read_32(addr & 0x7ffc)
                }
            },
            IWRAM_ADDR => self.iwram.read_32(addr & 0x7ffc),
            IOMEM_ADDR => {
                let io_offset = addr & 0x00ff_ffff;
                if io_offset & 0x00ff_fffc == 0x0000_0150
                    && let Some(value) = self.io.joybus_read_receive_word()
                {
                    value
                } else if io_read_access_is_mapped(io_offset, MemoryAccessWidth::MemoryAccess32) {
                    if io_word_is_write_only(addr) {
                        self.read_invalid(addr)
                    } else {
                        match dma_io_register_read(addr) {
                            // GBATEK specifies that a 32-bit I/O read uses open bus
                            // when its lower halfword is write-only. If the lower
                            // halfword is readable (including CNT_L, which reads
                            // as zero), the 32-bit read returns zero.
                            Some(DmaIoRegisterRead::OpenBus) => self.read_invalid(addr),
                            Some(DmaIoRegisterRead::Zero | DmaIoRegisterRead::Control { .. }) => 0,
                            None => {
                let word_offset = io_offset & !3;
                let low = self.io.read_16(word_offset);
                let high_offset = word_offset + 2;
                let high = if io_read_access_is_mapped(
                    high_offset,
                    MemoryAccessWidth::MemoryAccess16,
                ) && !io_register_is_write_only(IOMEM_ADDR + high_offset)
                {
                    self.io.read_16(high_offset)
                } else {
                    0
                };
                (low as u32) | ((high as u32) << 16)
            },
                        }
                    }
                } else {
                    self.read_invalid(addr)
                }
            }
            PALRAM_ADDR | VRAM_ADDR | OAM_ADDR => self.io.gpu.read_32(addr),
            GAMEPAK_WS0_LO | GAMEPAK_WS0_HI | GAMEPAK_WS1_LO | GAMEPAK_WS1_HI | GAMEPAK_WS2_LO => {
                self.cartridge.read_32(addr)
            }
            GAMEPAK_WS2_HI => self.cartridge.read_32(addr),
            SRAM_LO | SRAM_HI => self.cartridge.read_32(addr),
            _ => self.read_invalid(addr),
        }
    }

    #[inline]
    fn read_16(&mut self, addr: Addr) -> u16 {
        match addr & 0xff000000 {
            BIOS_ADDR => {
                if addr <= 0x3ffe {
                    self.bios.read_16(addr)
                } else {
                    self.read_invalid(addr) as u16
                }
            }
            EWRAM_ADDR => {
                if ewram_is_enabled(self.io.extended_waitcnt) {
                    self.ewram.read_16(addr & 0x3_fffe)
                } else {
                    self.iwram.read_16(addr & 0x7ffe)
                }
            },
            IWRAM_ADDR => self.iwram.read_16(addr & 0x7ffe),
            IOMEM_ADDR => {
                let io_offset = addr & 0x00ff_ffff;
                if io_read_access_is_mapped(io_offset, MemoryAccessWidth::MemoryAccess16) {
                    if io_register_is_write_only(addr) {
                        self.read_invalid(addr) as u16
                    } else {
                        match dma_io_register_read(addr) {
                            Some(DmaIoRegisterRead::OpenBus) => self.read_invalid(addr) as u16,
                            Some(DmaIoRegisterRead::Zero) => 0,
                            Some(DmaIoRegisterRead::Control { channel_id }) => {
                                self.io.read_16(io_offset) & dma_control_read_mask(channel_id)
                            }
                            None => self.io.read_16(io_offset),
                        }
                    }
                } else {
                    self.read_invalid(addr) as u16
                }
            }
            PALRAM_ADDR | VRAM_ADDR | OAM_ADDR => self.io.gpu.read_16(addr),
            GAMEPAK_WS0_LO | GAMEPAK_WS0_HI | GAMEPAK_WS1_LO | GAMEPAK_WS1_HI | GAMEPAK_WS2_LO => {
                self.cartridge.read_16(addr)
            }
            GAMEPAK_WS2_HI => self.cartridge.read_16(addr),
            SRAM_LO | SRAM_HI => self.cartridge.read_16(addr),
            _ => self.read_invalid(addr) as u16,
        }
    }

    #[inline]
    fn read_8(&mut self, addr: Addr) -> u8 {
        match addr & 0xff000000 {
            BIOS_ADDR => {
                if addr <= 0x3fff {
                    self.bios.read_8(addr)
                } else {
                    self.read_invalid(addr) as u8
                }
            }
            EWRAM_ADDR => {
                if ewram_is_enabled(self.io.extended_waitcnt) {
                    self.ewram.read_8(addr & 0x3_ffff)
                } else {
                    self.iwram.read_8(addr & 0x7fff)
                }
            },
            IWRAM_ADDR => self.iwram.read_8(addr & 0x7fff),
            IOMEM_ADDR => {
                let io_offset = addr & 0x00ff_ffff;
                if io_read_access_is_mapped(io_offset, MemoryAccessWidth::MemoryAccess8) {
                    if io_register_is_write_only(addr) {
                        self.read_invalid(addr) as u8
                    } else {
                        match dma_io_register_read(addr) {
                            Some(DmaIoRegisterRead::OpenBus) => self.read_invalid(addr) as u8,
                            Some(DmaIoRegisterRead::Zero) => 0,
                            Some(DmaIoRegisterRead::Control { channel_id }) => {
                                let control = self.io.read_16(io_offset & !1)
                                    & dma_control_read_mask(channel_id);
                                (control >> ((addr & 1) * 8)) as u8
                            }
                            None => self.io.read_8(io_offset),
                        }
                    }
                } else {
                    self.read_invalid(addr) as u8
                }
            }
            PALRAM_ADDR | VRAM_ADDR | OAM_ADDR => self.io.gpu.read_8(addr),
            GAMEPAK_WS0_LO | GAMEPAK_WS0_HI | GAMEPAK_WS1_LO | GAMEPAK_WS1_HI | GAMEPAK_WS2_LO => {
                self.cartridge.read_8(addr)
            }
            GAMEPAK_WS2_HI => self.cartridge.read_8(addr),
            SRAM_LO | SRAM_HI => self.cartridge.read_8(addr),
            _ => self.read_invalid(addr) as u8,
        }
    }

    #[inline]
    fn write_32(&mut self, addr: Addr, value: u32) {
        match addr & 0xff000000 {
            BIOS_ADDR => {}
            EWRAM_ADDR => {
                if ewram_is_enabled(self.io.extended_waitcnt) {
                    self.ewram.write_32(addr & 0x3_fffc, value)
                } else {
                    self.iwram.write_32(addr & 0x7ffc, value)
                }
            },
            IWRAM_ADDR => self.iwram.write_32(addr & 0x7ffc, value),
            IOMEM_ADDR => {
                let addr = addr & 0x00ff_ffff;
                if addr & 0x00ff_fffc == 0x0000_0154
                    && self.io.joybus_write_transmit_word(value)
                {
                    // JOY_TRANS's bit-1 status side effect is word-write-only.
                } else {
                    self.io.write_32(addr, value)
                }
            }
            PALRAM_ADDR | VRAM_ADDR | OAM_ADDR => self.io.gpu.write_32(addr, value),
            GAMEPAK_WS0_LO => self.cartridge.write_32(addr, value),
            GAMEPAK_WS2_HI => self.cartridge.write_32(addr, value),
            SRAM_LO | SRAM_HI => self.cartridge.write_32(addr, value),
            _ => {
                // warn!("trying to write invalid address {:#x}", addr);
                // TODO open bus
            }
        }
    }

    #[inline]
    fn write_16(&mut self, addr: Addr, value: u16) {
        match addr & 0xff000000 {
            BIOS_ADDR => {}
            EWRAM_ADDR => {
                if ewram_is_enabled(self.io.extended_waitcnt) {
                    self.ewram.write_16(addr & 0x3_fffe, value)
                } else {
                    self.iwram.write_16(addr & 0x7ffe, value)
                }
            },
            IWRAM_ADDR => self.iwram.write_16(addr & 0x7ffe, value),
            IOMEM_ADDR => {
                let addr = addr & 0x00ff_ffff;
                self.io.write_16(addr, value)
            }
            PALRAM_ADDR | VRAM_ADDR | OAM_ADDR => self.io.gpu.write_16(addr, value),
            GAMEPAK_WS0_LO => self.cartridge.write_16(addr, value),
            GAMEPAK_WS2_HI => self.cartridge.write_16(addr, value),
            SRAM_LO | SRAM_HI => self.cartridge.write_16(addr, value),
            _ => {
                // warn!("trying to write invalid address {:#x}", addr);
                // TODO open bus
            }
        }
    }

    #[inline]
    fn write_8(&mut self, addr: Addr, value: u8) {
        match addr & 0xff000000 {
            BIOS_ADDR => {}
            EWRAM_ADDR => {
                if ewram_is_enabled(self.io.extended_waitcnt) {
                    self.ewram.write_8(addr & 0x3_ffff, value)
                } else {
                    self.iwram.write_8(addr & 0x7fff, value)
                }
            },
            IWRAM_ADDR => self.iwram.write_8(addr & 0x7fff, value),
            IOMEM_ADDR => {
                let addr = addr & 0x00ff_ffff;
                self.io.write_8(addr, value)
            }
            PALRAM_ADDR | VRAM_ADDR | OAM_ADDR => self.io.gpu.write_8(addr, value),
            GAMEPAK_WS0_LO => self.cartridge.write_8(addr, value),
            GAMEPAK_WS2_HI => self.cartridge.write_8(addr, value),
            SRAM_LO | SRAM_HI => self.cartridge.write_8(addr, value),
            _ => {
                // warn!("trying to write invalid address {:#x}", addr);
                // TODO open bus
            }
        }
    }
}

impl DebugRead for SysBus {
    fn debug_read_8(&mut self, addr: Addr) -> u8 {
        match addr & 0xff000000 {
            BIOS_ADDR => self.bios.debug_read_8(addr),
            EWRAM_ADDR => self.ewram.debug_read_8(addr & 0x3_ffff),
            IWRAM_ADDR => self.iwram.debug_read_8(addr & 0x7fff),
            IOMEM_ADDR => {
                let addr = addr & 0x00ff_ffff;
                self.io.debug_read_8(addr)
            }
            PALRAM_ADDR | VRAM_ADDR | OAM_ADDR => self.io.gpu.debug_read_8(addr),
            GAMEPAK_WS0_LO | GAMEPAK_WS0_HI | GAMEPAK_WS1_LO | GAMEPAK_WS1_HI | GAMEPAK_WS2_LO => {
                self.cartridge.debug_read_8(addr)
            }
            GAMEPAK_WS2_HI => self.cartridge.debug_read_8(addr),
            SRAM_LO | SRAM_HI => self.cartridge.debug_read_8(addr),
            _ => {
                // TODO open-bus
                0
            }
        }
    }
}

impl MemoryInterface for SysBus {
    #[inline]
    fn load_8(&mut self, addr: u32, access: MemoryAccess) -> u8 {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess8);
        let value = self.read_8(addr);
        self.cpu_open_bus_latch.update_word(value as u32);
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess8, value as u32);
        value
    }

    /// Instruction fetches currently share the physical read path and timing
    /// with data accesses, but remain distinct entry points so the CPU-side
    /// fetch pipeline can be observed without synthesizing additional reads.
    #[inline]
    fn fetch_16(&mut self, addr: u32, access: MemoryAccess) -> u16 {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess16);
        let value = self.read_16(addr);
        self.cpu_open_bus_latch.update_halfword(addr, value);
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess16, value as u32);
        value
    }

    #[inline]
    fn fetch_32(&mut self, addr: u32, access: MemoryAccess) -> u32 {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess32);
        let value = self.read_32(addr);
        self.cpu_open_bus_latch.update_word(value);
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess32, value);
        value
    }

    #[inline]
    fn update_open_bus_latch(&mut self, value: u32) {
        self.cpu_open_bus_latch.update_word(value);
    }

    #[inline]
    fn load_16(&mut self, addr: u32, access: MemoryAccess) -> u16 {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess16);
        let value = self.read_16(addr);
        self.cpu_open_bus_latch.update_word(value as u32);
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess16, value as u32);
        value
    }

    #[inline]
    fn load_32(&mut self, addr: u32, access: MemoryAccess) -> u32 {
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess32);
        let value = self.read_32(addr);
        self.cpu_open_bus_latch.update_word(value);
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess32, value);
        value
    }

    #[inline]
    fn store_8(&mut self, addr: u32, value: u8, access: MemoryAccess) {
        let dma_channel = Self::dma_control_channel_for_access(addr, MemoryAccessWidth::MemoryAccess8);
        let previous_dma_control = dma_channel.map(|channel| self.io.dmac.read_16(channel, 10));
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess8);
        self.write_8(addr, value);
        if let (Some(channel), Some(previous_control)) = (dma_channel, previous_dma_control) {
            self.capture_immediate_dma_start_pc(channel, previous_control);
        }
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess8, value as u32);
    }

    #[inline]
    fn store_16(&mut self, addr: u32, value: u16, access: MemoryAccess) {
        let dma_channel = Self::dma_control_channel_for_access(addr, MemoryAccessWidth::MemoryAccess16);
        let previous_dma_control = dma_channel.map(|channel| self.io.dmac.read_16(channel, 10));
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess16);
        self.write_16(addr, value);
        if let (Some(channel), Some(previous_control)) = (dma_channel, previous_dma_control) {
            self.capture_immediate_dma_start_pc(channel, previous_control);
        }
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess16, value as u32);
    }

    #[inline]
    fn store_32(&mut self, addr: u32, value: u32, access: MemoryAccess) {
        let dma_channel = Self::dma_control_channel_for_access(addr, MemoryAccessWidth::MemoryAccess32);
        let previous_dma_control = dma_channel.map(|channel| self.io.dmac.read_16(channel, 10));
        self.add_cycles(addr, access, MemoryAccessWidth::MemoryAccess32);
        self.write_32(addr, value);
        if let (Some(channel), Some(previous_control)) = (dma_channel, previous_dma_control) {
            self.capture_immediate_dma_start_pc(channel, previous_control);
        }
        self.update_iwram_open_bus(addr, MemoryAccessWidth::MemoryAccess32, value);
    }

    #[inline]
    fn idle_cycle(&mut self) {
        self.scheduler.update(1)
    }
}

impl DmaNotifer for SysBus {
    fn notify(&mut self, timing: u16) {
        self.io.dmac.notify_from_gpu(timing);
    }
}


#[cfg(test)]
mod tests {
    #[test]
    fn ewram_mirror_uses_iwram_thumb_open_bus_lanes() {
        assert!(pc_uses_iwram_open_bus(IWRAM_ADDR + 0x1004, 0x0d00_0020));
        assert!(pc_uses_iwram_open_bus(EWRAM_ADDR + 0x1004, 0x0d00_0000));
        assert!(!pc_uses_iwram_open_bus(EWRAM_ADDR + 0x1004, 0x0d00_0020));
        assert!(!pc_uses_iwram_open_bus(0x0800_1004, 0x0d00_0000));
    }

    #[test]
    fn extended_waitcnt_disables_ewram_and_restores_its_waitstates() {
        let mut tables = CycleLookupTables::default();
        tables.init();

        tables.update_extended_waitcnt(0x0d00_0000);
        assert_eq!(tables.n_cycles16[PAGE_EWRAM], 1);
        assert_eq!(tables.s_cycles16[PAGE_EWRAM], 1);
        assert_eq!(tables.n_cycles32[PAGE_EWRAM], 1);
        assert_eq!(tables.s_cycles32[PAGE_EWRAM], 1);

        tables.update_extended_waitcnt(0x0d00_0020);
        assert_eq!(tables.n_cycles16[PAGE_EWRAM], 3);
        assert_eq!(tables.s_cycles16[PAGE_EWRAM], 3);
        assert_eq!(tables.n_cycles32[PAGE_EWRAM], 6);
        assert_eq!(tables.s_cycles32[PAGE_EWRAM], 6);

        tables.update_extended_waitcnt(0x0e00_0020);
        assert_eq!(tables.n_cycles16[PAGE_EWRAM], 2);
        assert_eq!(tables.n_cycles32[PAGE_EWRAM], 4);
    }

    #[test]
    fn ewram_enable_bit_controls_the_256k_memory_window() {
        assert!(!ewram_is_enabled(0x0d00_0000));
        assert!(ewram_is_enabled(0x0d00_0020));
        // Other writable/unknown bits do not enable EWRAM by themselves.
        assert!(!ewram_is_enabled(0x0d00_000f));
    }

    #[test]
    fn cycle_table_lookup_handles_short_deserialized_tables_safely() {
        let table = [2, 3, 5];

        assert_eq!(cycle_table_value(&table, 0), 2);
        assert_eq!(cycle_table_value(&table, 2), 5);
        assert_eq!(cycle_table_value(&table, 3), 1);
        assert_eq!(cycle_table_value(&table, usize::MAX), 1);
    }


    use super::*;

    #[test]
    fn blend_alpha_remains_readable_while_bldy_is_write_only() {
        assert!(!io_register_is_write_only(0x0400_0050)); // BLDCNT
        assert!(!io_register_is_write_only(0x0400_0052)); // BLDALPHA
        assert!(!io_register_is_write_only(0x0400_004c)); // MOSAIC readback
        assert!(io_register_is_write_only(0x0400_0054)); // BLDY
    }

    #[test]
    fn halt_control_byte_is_write_only_but_post_boot_flag_is_readable() {
        assert!(!io_register_is_write_only(0x0400_0300)); // POSTFLG
        assert!(io_register_is_write_only(0x0400_0301)); // HALTCNT
    }

    #[test]
    fn io_word_write_only_decode_only_matches_fully_write_only_words() {
        for addr in [
            0x0400_0010, 0x0400_003c, 0x0400_0040, 0x0400_0044,
            0x0400_0054, 0x0400_00a0, 0x0400_00a4,
        ] {
            assert!(io_word_is_write_only(addr), "expected {addr:#010x} to be write-only");
        }

        // MOSAIC is readable even though its upper halfword is unused.
        // POSTFLG/HALTCNT and BLDCNT/BLDALPHA are mixed/readable fragments.
        assert!(!io_word_is_write_only(0x0400_004c));
        assert!(!io_word_is_write_only(0x0400_0050));
        assert!(!io_word_is_write_only(0x0400_0052));
        assert!(!io_word_is_write_only(0x0400_0300));
    }

    #[test]
    fn io_read_decode_distinguishes_the_register_aperture_from_unused_memory() {
        assert!(!io_read_access_is_mapped(0x03ff, MemoryAccessWidth::MemoryAccess8));
        assert!(!io_read_access_is_mapped(0x0400, MemoryAccessWidth::MemoryAccess8));
        assert!(!io_read_access_is_mapped(0x03fe, MemoryAccessWidth::MemoryAccess16));
        assert!(!io_read_access_is_mapped(0x0400, MemoryAccessWidth::MemoryAccess16));
        assert!(!io_read_access_is_mapped(0x03fc, MemoryAccessWidth::MemoryAccess32));
        assert!(!io_read_access_is_mapped(0x0400, MemoryAccessWidth::MemoryAccess32));

        for mirror in [0x0800, 0x10800, 0xff0800] {
            assert!(io_read_access_is_mapped(mirror, MemoryAccessWidth::MemoryAccess16));
            assert!(io_read_access_is_mapped(mirror, MemoryAccessWidth::MemoryAccess32));
        }
        assert!(io_read_access_is_mapped(0x00ff_f600, MemoryAccessWidth::MemoryAccess16));
        assert!(io_read_access_is_mapped(0x00ff_f700, MemoryAccessWidth::MemoryAccess16));
        assert!(!io_read_access_is_mapped(0x0804, MemoryAccessWidth::MemoryAccess16));
        assert!(!io_read_access_is_mapped(0x10804, MemoryAccessWidth::MemoryAccess16));
        assert!(!io_read_access_is_mapped(0x0404, MemoryAccessWidth::MemoryAccess16));
        assert!(!io_read_access_is_mapped(0x0904, MemoryAccessWidth::MemoryAccess16));

        // Register-map holes are open bus for byte/halfword reads.
        for offset in [
            0x004e,                         // WINOUT/MOSAIC to blending
            0x0056, 0x005c,                 // BLDY to sound
            0x008c,                         // SOUNDBIAS to wave RAM
            0x00a8, 0x00aa, 0x00ac, 0x00ae, // sound/FIFO to DMA
            0x00e0, 0x00f0,                 // DMA to timers
            0x0110, 0x0118,                 // timers to serial
            0x012c,                         // serial to keypad
            0x0138,                         // RCNT/IR to JOYCNT
            0x0144, 0x0148,                 // gap after zero-read JOYCNT neighbor
            0x015c, 0x0180,                 // gap after zero-read JOYSTAT neighbor
            0x020a, 0x0280,                 // unused after IME
            0x0302, 0x03fc,                 // POSTFLG/HALTCNT to I/O aperture end
        ] {
            assert!(!io_read_access_is_mapped(offset, MemoryAccessWidth::MemoryAccess8), "byte {offset:#x}");
            assert!(!io_read_access_is_mapped(offset, MemoryAccessWidth::MemoryAccess16), "halfword {offset:#x}");
        }
        // Aligned words whose lower halfword is itself unused use open bus.
        for offset in [0x008c, 0x00a8, 0x00e0, 0x0110, 0x012c, 0x0138, 0x0144, 0x015c, 0x0180, 0x020c, 0x0304, 0x03fc] {
            assert!(!io_read_access_is_mapped(offset, MemoryAccessWidth::MemoryAccess32), "word {offset:#x}");
        }
        // Unaligned word reads align down to the containing word and are
        // therefore still mapped when that word's lower halfword is valid.
        for offset in [0x004e, 0x0056, 0x020a, 0x0302] {
            assert!(io_read_access_is_mapped(offset, MemoryAccessWidth::MemoryAccess32), "aligned word for {offset:#x}");
        }
        for offset in [0x00a7, 0x00de, 0x010e, 0x012a, 0x0134, 0x0140, 0x0142, 0x0158, 0x015a, 0x0204, 0x0206, 0x0208, 0x0300] {
            assert!(io_read_access_is_mapped(offset, MemoryAccessWidth::MemoryAccess16), "valid register {offset:#x}");
        }
        // A 32-bit read is decoded from its lower halfword. The upper
        // unused halfword contributes zero rather than forcing open bus.
        for offset in [0x012a, 0x0134, 0x0140, 0x0142, 0x0158, 0x015a, 0x0204, 0x0206, 0x0208, 0x0300] {
            assert!(io_read_access_is_mapped(offset, MemoryAccessWidth::MemoryAccess32), "readable lower halfword {offset:#x}");
        }
        assert!(io_read_access_is_mapped(0x0206, MemoryAccessWidth::MemoryAccess32));
        assert!(io_read_access_is_mapped(0x0302, MemoryAccessWidth::MemoryAccess32));
    }

    #[test]
    fn dma_open_bus_pc_window_matches_exactly_one_instruction() {
        let start = 0x0800_1000;
        assert!(dma_open_bus_pc_window_matches(start, start + 4, false));
        assert!(!dma_open_bus_pc_window_matches(start, start + 2, false));
        assert!(!dma_open_bus_pc_window_matches(start, start + 8, false));
        assert!(dma_open_bus_pc_window_matches(start, start + 2, true));
        assert!(!dma_open_bus_pc_window_matches(start, start + 4, true));
        assert!(!dma_open_bus_pc_window_matches(start, start + 6, true));
        assert!(dma_open_bus_pc_window_matches(0xffff_fffc, 0, false));
    }

    #[test]
    fn thumb_open_bus_reconstructs_iwram_alignment_fragments() {
        let decoded = 0x2211;
        let prefetched = 0x4433;

        // Aligned executing instruction: [$+4] in LSW, OldHI in MSW.
        assert_eq!(
            thumb_open_bus_value(PAGE_IWRAM, IWRAM_ADDR + 0x1004, decoded, prefetched, CpuOpenBusLatch::default()),
            0x2211_4433
        );

        // Non-aligned executing instruction: OldLO in LSW, [$+4] in MSW.
        assert_eq!(
            thumb_open_bus_value(PAGE_IWRAM, IWRAM_ADDR + 0x1006, decoded, prefetched, CpuOpenBusLatch::default()),
            0x4433_2211
        );
    }

    #[test]
    fn thumb_open_bus_uses_latched_data_for_iwram_oldlo_and_oldhi() {
        let decoded = 0x2211;
        let prefetched = 0x4433;
        let data = 0x8877_6655;

        assert_eq!(
            thumb_open_bus_value(
                PAGE_IWRAM,
                IWRAM_ADDR + 0x1004,
                decoded,
                prefetched,
                CpuOpenBusLatch::from_word(Some(data)),
            ),
            0x8877_4433
        );
        assert_eq!(
            thumb_open_bus_value(
                PAGE_IWRAM,
                IWRAM_ADDR + 0x1006,
                decoded,
                prefetched,
                CpuOpenBusLatch::from_word(Some(data)),
            ),
            0x4433_6655
        );
    }

    #[test]
    fn thumb_open_bus_fetch_updates_only_the_addressed_halfword_lane() {
        let decoded = 0x2211;
        let prefetched = 0x4433;

        let mut aligned = CpuOpenBusLatch::from_word(Some(0x8877_6655));
        aligned.update_halfword(IWRAM_ADDR + 0x1004, prefetched);
        assert_eq!(
            thumb_open_bus_value(
                PAGE_IWRAM,
                IWRAM_ADDR + 0x1004,
                decoded,
                prefetched,
                aligned,
            ),
            0x8877_4433
        );

        let mut non_aligned = CpuOpenBusLatch::from_word(Some(0x8877_6655));
        non_aligned.update_halfword(IWRAM_ADDR + 0x1006, prefetched);
        assert_eq!(
            thumb_open_bus_value(
                PAGE_IWRAM,
                IWRAM_ADDR + 0x1006,
                decoded,
                prefetched,
                non_aligned,
            ),
            0x4433_6655
        );
    }

    #[test]
    fn thumb_open_bus_uses_prefetch_pair_for_main_memory_regions() {
        let decoded = 0x2211;
        let prefetched = 0x4433;
        let expected = 0x4433_4433;

        for page in [PAGE_EWRAM, PAGE_PALRAM, PAGE_VRAM, PAGE_GAMEPAK_WS0] {
            assert_eq!(
                thumb_open_bus_value(page, (page as u32) << 24, decoded, prefetched, CpuOpenBusLatch::default()),
                expected,
                "page={page:#x}"
            );
        }
    }

    #[test]
    fn thumb_open_bus_bios_oam_fallback_preserves_available_non_aligned_fragments() {
        let decoded = 0x2211;
        let prefetched = 0x4433;
        let expected = 0x4433_2211;

        for page in [PAGE_BIOS, PAGE_OAM] {
            // r15 points four bytes beyond the executing instruction.
            assert_eq!(
                thumb_open_bus_value(page, ((page as u32) << 24) + 0x1006, decoded, prefetched, CpuOpenBusLatch::default()),
                expected,
                "page={page:#x}"
            );
        }
    }

    #[test]
    fn dma_register_readback_matches_hardware_access_modes() {
        use DmaIoRegisterRead::{Control, OpenBus, Zero};

        for channel_id in 0..4 {
            let base = 0x0400_00b0 + channel_id as u32 * 12;
            assert_eq!(dma_io_register_read(base), Some(OpenBus));
            assert_eq!(dma_io_register_read(base + 1), Some(OpenBus));
            assert_eq!(dma_io_register_read(base + 2), Some(OpenBus));
            assert_eq!(dma_io_register_read(base + 4), Some(OpenBus));
            assert_eq!(dma_io_register_read(base + 6), Some(OpenBus));
            assert_eq!(dma_io_register_read(base + 8), Some(Zero));
            assert_eq!(
                dma_io_register_read(base + 10),
                Some(Control { channel_id })
            );
        }
    }

    #[test]
    fn dma_control_read_masks_reserved_bits_per_channel() {
        assert_eq!(dma_control_read_mask(0), 0xf7e0);
        assert_eq!(dma_control_read_mask(1), 0xf7e0);
        assert_eq!(dma_control_read_mask(2), 0xf7e0);
        assert_eq!(dma_control_read_mask(3), 0xffe0);
        assert_eq!(dma_control_read_mask(0) & 0x000f, 0);
        assert_eq!(dma_control_read_mask(0) & 0x0800, 0);
        assert_ne!(dma_control_read_mask(3) & 0x0800, 0);
    }

    #[test]
    fn dma_register_read_decoder_rejects_addresses_outside_block() {
        assert_eq!(dma_io_register_read(0x0400_00af), None);
        assert_eq!(dma_io_register_read(0x0400_00e0), None);
        assert_eq!(dma_io_register_read(0x0400_0100), None);
    }

    #[test]
    fn dma_video_access_requires_blank_periods() {
        for page in [PAGE_PALRAM, PAGE_VRAM] {
            let addr = (page as u32) << 24;
            assert!(!dma_video_access_allowed(addr, false, false, false, false));
            assert!(dma_video_access_allowed(addr, true, false, false, false));
            assert!(dma_video_access_allowed(addr, false, true, false, false));
            assert!(dma_video_access_allowed(addr, false, false, true, false));
        }
    }

    #[test]
    fn dma_oam_access_obeys_hblank_interval_free() {
        let addr = OAM_ADDR;
        assert!(!dma_video_access_allowed(addr, false, false, false, true));
        assert!(!dma_video_access_allowed(addr, false, true, false, false));
        assert!(dma_video_access_allowed(addr, false, true, false, true));
        assert!(dma_video_access_allowed(addr, true, false, false, false));
        assert!(dma_video_access_allowed(addr, false, false, true, false));
    }

    #[test]
    fn dma_video_access_policy_does_not_restrict_non_video_memory() {
        for addr in [0x0200_0000, 0x0300_0000, 0x0400_0000, 0x0800_0000] {
            for (vblank, hblank, force_blank, hblank_interval_free) in [
                (false, false, false, false),
                (true, false, false, false),
                (false, true, false, false),
                (false, false, true, false),
                (false, true, true, true),
            ] {
                assert!(dma_video_access_allowed(
                    addr,
                    vblank,
                    hblank,
                    force_blank,
                    hblank_interval_free,
                ));
            }
        }
    }

    #[test]
    fn unmapped_io_dma_sources_use_cpu_prefetch_open_bus() {
        assert!(dma_source_uses_cpu_prefetch(0x0400_0ff0));
        assert!(dma_source_uses_cpu_prefetch(0x0400_0400));
        assert!(!dma_source_uses_cpu_prefetch(0x0400_0000));
        assert!(!dma_source_uses_cpu_prefetch(0x0400_0800));
        assert!(!dma_source_uses_cpu_prefetch(0x0000_0000));
        assert!(!dma_source_uses_cpu_prefetch(0x1000_0000));
    }

    #[test]
    fn dma_unmapped_and_bios_sources_reuse_the_dma_data_latch() {
        for addr in [
            0x0000_0000, // BIOS
            0x0000_3fff, // BIOS end
            0x0000_4000, // unused low memory
            0x0100_0000, // unused page
            0x0e00_0000, // SRAM
            0x0f00_0000, // SRAM mirror
            0x1000_0000, // unused high memory
            0xffff_ffff,
        ] {
            assert!(dma_source_uses_open_bus(3, addr), "addr={addr:#010x}");
        }
    }

    #[test]
    fn dma_valid_internal_memory_and_io_sources_do_not_use_open_bus() {
        for addr in [
            0x0200_0000,
            0x0300_0000,
            0x0400_0000,
            0x0500_0000,
            0x0600_0000,
            0x0700_0000,
        ] {
            assert!(!dma_source_uses_open_bus(0, addr), "addr={addr:#010x}");
        }
    }

    #[test]
    fn dma_internal_source_decoder_respects_mirrors_and_unmapped_io() {
        for addr in [
            0x0204_0000, // EWRAM mirror
            0x02ff_ffff,
            0x0300_8000, // IWRAM mirror
            0x03ff_ffff,
            0x0500_0400, // palette mirror
            0x0601_8000, // VRAM mirror region
            0x0700_0400, // OAM mirror
            0x0400_0000, // mapped I/O
            0x0400_0300, // final implemented register pair
            0x0400_0800, // undocumented mirrored I/O register
            0x0400_0142, // documented zero-read slot
            0x0400_015a, // documented zero-read slot
            0x0400_0206, // documented zero-read slot
            0x0401_0800,
            0x04ff_0803,
        ] {
            assert!(is_dma_internal_source_address(addr), "addr={addr:#010x}");
            assert!(!dma_source_uses_open_bus(3, addr), "addr={addr:#010x}");
        }

        for addr in [
            0x0200_0000 - 1,
            0x0400_004e, // unused after MOSAIC
            0x0400_0056, // unused after BLDY
            0x0400_008c, // unused before wave RAM
            0x0400_00a8, // unused after sound FIFO
            0x0400_00e0, // unused after DMA
            0x0400_0110, // unused between timers and serial
            0x0400_012c, // unused after serial
            0x0400_0138, // unused after RCNT/IR
            0x0400_0144, // unused after zero-read JOYCNT neighbor
            0x0400_015c, // unused after zero-read JOYSTAT neighbor
            0x0400_020a, // unused after IME
            0x0400_0302, // unused after POSTFLG/HALTCNT
            0x0400_0400, // outside the I/O aperture
            0x0400_0804, // outside the special mirrored register
            0x0401_0000, // unmapped I/O mirror page
        ] {
            assert!(!is_dma_internal_source_address(addr), "addr={addr:#010x}");
            if (addr >> 24) as usize == PAGE_IOMEM {
                assert!(dma_source_uses_open_bus(3, addr), "addr={addr:#010x}");
                assert!(dma_source_uses_cpu_prefetch(addr), "addr={addr:#010x}");
            }
        }
    }

    #[test]
    fn dma_write_only_register_reads_do_not_mutate_the_other_latch_lane() {
        for addr in [0x0400_00b0, 0x0400_00b2, 0x0400_00b4, 0x0400_00b6] {
            assert!(dma_io_read_is_open_bus_16(addr));
        }
        assert!(dma_io_read_is_open_bus_32(0x0400_00b0));
        assert!(dma_io_read_is_open_bus_32(0x0400_00b4));
        assert!(!dma_io_read_is_open_bus_16(0x0400_00b8)); // CNT_L reads zero
        assert!(!dma_io_read_is_open_bus_32(0x0400_00b8)); // CNT_L + CNT_H
    }

    #[test]
    fn dma_io_open_bus_reads_select_the_addressed_halfword_lane() {
        let latch = 0x1234_5678;
        assert_eq!(dma_open_bus_halfword(latch, 0x0400_00b0), 0x5678);
        assert_eq!(dma_open_bus_halfword(latch, 0x0400_00b2), 0x1234);
        assert_eq!(dma_open_bus_halfword(latch, 0x0400_00b3), 0x1234);
        // DMA source addresses are halfword-aligned before the bus read;
        // A1 still selects which half of the 32-bit open-bus latch is visible.
        assert_eq!(dma_open_bus_halfword(latch, 0x0000_0000), 0x5678);
        assert_eq!(dma_open_bus_halfword(latch, 0x0000_0002), 0x1234);
    }

    #[test]
    fn dma_gamepak_open_bus_policy_respects_channel_access() {
        assert!(dma_source_uses_open_bus(0, 0x0800_0000));
        for channel_id in 1..=3 {
            assert!(!dma_source_uses_open_bus(channel_id, 0x0800_0000));
        }
    }

    #[test]
    fn dma_gamepak_read_access_is_available_to_channels_one_to_three() {
        assert!(!dma_channel_can_read_gamepak(0));
        assert!(dma_channel_can_read_gamepak(1));
        assert!(dma_channel_can_read_gamepak(2));
        assert!(dma_channel_can_read_gamepak(3));
    }

    #[test]
    fn only_dma3_can_write_to_gamepak() {
        assert!(!dma_channel_can_write_gamepak(0));
        assert!(!dma_channel_can_write_gamepak(1));
        assert!(!dma_channel_can_write_gamepak(2));
        assert!(dma_channel_can_write_gamepak(3));
    }

    #[test]
    fn dma_gamepak_source_detection_covers_rom_waitstates_only() {
        for page in [
            PAGE_GAMEPAK_WS0,
            PAGE_GAMEPAK_WS0 + 1,
            PAGE_GAMEPAK_WS1,
            PAGE_GAMEPAK_WS1 + 1,
            PAGE_GAMEPAK_WS2,
            PAGE_GAMEPAK_WS2 + 1,
        ] {
            assert!(is_gamepak_rom_address((page as u32) << 24));
        }
        assert!(!is_gamepak_rom_address(SRAM_LO));
        assert!(!is_gamepak_rom_address(0x0200_0000));
    }

    #[test]
    fn dma_sram_destination_detection_covers_both_mirrors() {
        assert!(is_sram_address(0x0e00_0000));
        assert!(is_sram_address(0x0e00_7fff));
        assert!(is_sram_address(0x0f00_0000));
        assert!(is_sram_address(0x0f00_7fff));
        assert!(!is_sram_address(0x0dff_ffff));
        assert!(!is_sram_address(0x0800_0000));
        assert!(!is_sram_address(0x0200_0000));
    }

    #[test]
    fn sram_waitstates_are_applied_to_both_mirrored_pages() {
        let mut tables = CycleLookupTables::default();
        tables.init();
        tables.update_gamepak_waitstates(WaitControl(0));

        let expected_byte_cycles = 1 + 4; // WAITCNT SRAM setting 0
        for page in [PAGE_SRAM_LO, PAGE_SRAM_HI] {
            assert_eq!(tables.n_cycles16[page], expected_byte_cycles);
            assert_eq!(tables.s_cycles16[page], expected_byte_cycles);
        }
    }

    #[test]
    fn sram_access_width_scales_with_its_eight_bit_bus() {
        let byte_cycles = 5; // WAITCNT SRAM setting 0
        assert_eq!(
            sram_access_cycles(byte_cycles, MemoryAccessWidth::MemoryAccess8),
            5
        );
        assert_eq!(
            sram_access_cycles(byte_cycles, MemoryAccessWidth::MemoryAccess16),
            10
        );
        assert_eq!(
            sram_access_cycles(byte_cycles, MemoryAccessWidth::MemoryAccess32),
            20
        );
    }

    #[test]
    fn gamepak_waitstate_tables_keep_halfword_and_word_widths_distinct() {
        let mut tables = CycleLookupTables::default();
        tables.init();
        tables.update_gamepak_waitstates(WaitControl(0));

        assert_eq!(
            tables.n_cycles32[PAGE_GAMEPAK_WS0],
            tables.n_cycles16[PAGE_GAMEPAK_WS0] + tables.s_cycles16[PAGE_GAMEPAK_WS0]
        );
        assert_eq!(
            tables.s_cycles32[PAGE_GAMEPAK_WS0],
            2 * tables.s_cycles16[PAGE_GAMEPAK_WS0]
        );
    }
}
