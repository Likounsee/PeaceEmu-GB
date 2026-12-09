use crate::{Cartridge, HardwareMode, Timer, Joypad, JoypadButton, SerialPort, Apu};
use serde::{Deserialize, Serialize};

/// Region selected by the Game Boy's 16-bit address decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryRegion { CartridgeRom, VideoRam, CartridgeRam, WorkRam, EchoRam, Oam, Unusable, Io, HighRam, InterruptEnable }

/// Physical GBA RAM allocations as viewed by the CGB compatibility subsystem.
/// The boxes are moved from the stopped GBA bus; they are not copied.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GbaLegacyRam {
    ewram: Box<[u8]>,
    iwram: Box<[u8]>,
}

impl GbaLegacyRam {
    fn new(ewram: Box<[u8]>, iwram: Box<[u8]>) -> Result<Self, crate::CartridgeError> {
        if ewram.len() != 0x40000 || iwram.len() != 0x8000 {
            return Err(crate::CartridgeError::InvalidGbaLegacyRamSize {
                ewram_actual: ewram.len(),
                iwram_actual: iwram.len(),
            });
        }
        Ok(Self { ewram, iwram })
    }

    /// CGB WRAM bytes occupy the low byte of each EWRAM halfword, starting at
    /// GBA address 0x02010000. The upper halfword byte is electrically unused.
    #[inline]
    fn read_wram(&self, index: usize) -> u8 {
        self.ewram[0x10000 + index * 2]
    }

    #[inline]
    fn write_wram(&mut self, index: usize, value: u8) {
        self.ewram[0x10000 + index * 2] = value;
    }

    /// CGB VRAM byte lanes are interleaved in each 32-bit IWRAM word:
    /// A=bank0:$8000, B=bank0:$9000, C=bank1:$8000, D=bank1:$9000.
    #[inline]
    fn read_vram(&self, index: usize) -> u8 {
        let bank = index / 0x2000;
        let in_bank = index % 0x2000;
        let page = in_bank / 0x1000;
        let offset = in_bank % 0x1000;
        self.iwram[offset * 4 + bank * 2 + page]
    }

    #[inline]
    fn write_vram(&mut self, index: usize, value: u8) {
        let bank = index / 0x2000;
        let in_bank = index % 0x2000;
        let page = in_bank / 0x1000;
        let offset = in_bank % 0x1000;
        self.iwram[offset * 4 + bank * 2 + page] = value;
    }
}

/// Central CPU-visible DMG/CGB memory decoder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryBus {
    mode: HardwareMode,
    cartridge: Cartridge,
    // Empty in GBA compatibility mode: the physical GBA RAM allocations below
    // are the backing stores for CGB WRAM and VRAM.
    vram: Box<[u8]>,
    wram: Box<[u8]>,
    oam: Box<[u8]>,
    hram: Box<[u8]>,
    io: Box<[u8]>,
    interrupt_enable: u8,
    vram_bank: u8,
    wram_bank: u8,
    timer: Timer,
    double_speed: bool,
    speed_switch_prepared: bool,
    joypad: Joypad,
    serial: SerialPort,
    dma_cycles_remaining: u16,
    ppu_mode: u8,
    apu: Apu,
    boot_rom: Option<Box<[u8]>>,
    boot_rom_mapped: bool,
    hdma_source: u16,
    hdma_destination: u16,
    hdma_remaining_blocks: u16,
    hdma_active: bool,
    hdma_hblank: bool,
    hdma_cycles_remaining: u16,
    bg_palette_ram: Box<[u8]>,
    obj_palette_ram: Box<[u8]>,
    bg_palette_index: u8,
    obj_palette_index: u8,
    // Appended with a default so pre-legacy GB save states keep decoding.
    #[serde(default)]
    gba_legacy_ram: Option<GbaLegacyRam>,
}
fn fill_compatibility_palette(ram: &mut [u8]) {
    // Neutral four-shade fallback when the CGB boot ROM is skipped.
    // A user-supplied CGB boot ROM replaces these entries with its game palette.
    const SHADES: [u16; 4] = [0x7FFF, 0x56B5, 0x294A, 0x0000];
    for palette in 0..8 {
        for (shade, value) in SHADES.into_iter().enumerate() {
            let offset = palette * 8 + shade * 2;
            ram[offset] = value as u8;
            ram[offset + 1] = (value >> 8) as u8;
        }
    }
}

impl MemoryBus {
    fn new_inner(
        mode: HardwareMode,
        cartridge: Cartridge,
        gba_legacy_ram: Option<GbaLegacyRam>,
    ) -> Self {
        let mut io = Box::new([0xFF; 0x80]);
        let cgb_hardware = mode.has_cgb_hardware();
        let (line, dot) = mode.post_boot_ppu_position();
        let visible_ly = if line == 153 && dot >= 4 { 0 } else { line };
        io[0x0F] = 1; // IF reads $E1 after the boot ROM handoff.
        io[0x40] = 0x91;
        io[0x41] = if cgb_hardware { 0x81 } else { 0x85 };
        io[0x42] = 0;
        io[0x43] = 0;
        io[0x44] = visible_ly;
        io[0x45] = 0;
        io[0x46] = if cgb_hardware { 0x00 } else { 0xFF };
        io[0x47] = 0xFC;
        io[0x48] = if cgb_hardware { 0x00 } else { 0xFF };
        io[0x49] = if cgb_hardware { 0x00 } else { 0xFF };
        io[0x4A] = 0;
        io[0x4B] = 0;
        // CGB-revision CPU-only registers remain visible in DMG compatibility.
        if cgb_hardware {
            io[0x72] = 0;
            io[0x73] = 0;
            io[0x75] = 0;
        }
        let mut bg_palette_ram = Box::new([0xFF; 64]);
        let mut obj_palette_ram = Box::new([0xFF; 64]);
        if mode.uses_compatibility_palette_ram() {
            fill_compatibility_palette(&mut bg_palette_ram[..]);
            fill_compatibility_palette(&mut obj_palette_ram[..]);
        }
        Self {
            mode,
            cartridge,
            vram: if gba_legacy_ram.is_some() { Vec::new().into_boxed_slice() } else { Box::new([0; 0x4000]) },
            wram: if gba_legacy_ram.is_some() { Vec::new().into_boxed_slice() } else { Box::new([0; 0x8000]) },
            gba_legacy_ram,
            oam: Box::new([0; 0xA0]),
            hram: Box::new([0; 0x7F]),
            io,
            interrupt_enable: 0,
            vram_bank: 0,
            wram_bank: 1,
            timer: Timer::with_divider(mode.post_boot_divider()),
            double_speed: false,
            speed_switch_prepared: false,
            joypad: Joypad::post_boot_for_mode(mode),
            serial: SerialPort::new(),
            dma_cycles_remaining: 0,
            ppu_mode: 1,
            apu: Apu::post_boot(),
            bg_palette_ram,
            obj_palette_ram,
            bg_palette_index: if mode.color_features_enabled() { 0x88 } else { 0 },
            obj_palette_index: if mode.color_features_enabled() { 0x90 } else { 0 },
            boot_rom: None,
            boot_rom_mapped: false,
            hdma_source: 0,
            hdma_destination: 0x8000,
            hdma_remaining_blocks: 0,
            hdma_active: false,
            hdma_hblank: false,
            hdma_cycles_remaining: Self::HDMA_DOT_DOMAIN_BIT,
        }
    }

    /// Construct a standalone GB/CGB memory bus with owned native RAM.
    pub fn new(mode: HardwareMode, cartridge: Cartridge) -> Self {
        Self::new_inner(mode, cartridge, None)
    }

    /// Build a CGB compatibility bus over the exact RAM allocations used by the
    /// preceding GBA BIOS. This moves the buffers and never snapshots/copies them.
    pub(crate) fn new_with_gba_legacy_ram(
        mode: HardwareMode,
        cartridge: Cartridge,
        ewram: Box<[u8]>,
        iwram: Box<[u8]>,
    ) -> Result<Self, crate::CartridgeError> {
        if !mode.is_gba_compatibility() {
            return Err(crate::CartridgeError::GbaLegacyRamRequiresCompatibilityMode);
        }
        let legacy_ram = GbaLegacyRam::new(ewram, iwram)?;
        Ok(Self::new_inner(mode, cartridge, Some(legacy_ram)))
    }

    #[inline]
    fn read_wram_index(&self, index: usize) -> u8 {
        self.gba_legacy_ram.as_ref().map_or_else(
            || self.wram[index],
            |ram| ram.read_wram(index),
        )
    }

    #[inline]
    fn write_wram_index(&mut self, index: usize, value: u8) {
        if let Some(ram) = self.gba_legacy_ram.as_mut() {
            ram.write_wram(index, value);
        } else {
            self.wram[index] = value;
        }
    }

    #[inline]
    fn read_vram_index(&self, index: usize) -> u8 {
        self.gba_legacy_ram.as_ref().map_or_else(
            || self.vram[index],
            |ram| ram.read_vram(index),
        )
    }

    #[inline]
    fn write_vram_index(&mut self, index: usize, value: u8) {
        if let Some(ram) = self.gba_legacy_ram.as_mut() {
            ram.write_vram(index, value);
        } else {
            self.vram[index] = value;
        }
    }

    #[inline]
    fn cgb_registers_accessible(&self) -> bool {
        self.mode.color_features_enabled()
            || (self.mode.has_cgb_hardware() && self.boot_rom_mapped)
    }
    #[inline]
    fn speed_switch_available(&self) -> bool {
        self.mode.supports_cgb_speed_switch()
            || (self.mode.uses_compatibility_palette_ram() && self.boot_rom_mapped)
    }
    #[inline]
    pub(crate) fn ppu_color_features_enabled(&self) -> bool {
        self.cgb_registers_accessible()
    }

    /// Install a DMG (256-byte) or CGB (2304-byte) boot ROM and reset boot-time IO state.
    pub fn set_boot_rom(&mut self,bytes:Vec<u8>)->Result<(),crate::CartridgeError> {
        let expected=if self.mode.has_cgb_hardware(){0x900}else{0x100};
        if bytes.len()!=expected {return Err(crate::CartridgeError::InvalidBootRomSize{expected,actual:bytes.len()});}
        self.boot_rom=Some(bytes.into_boxed_slice());self.boot_rom_mapped=true;
        self.io.fill(0);self.interrupt_enable=0;self.timer.reset();self.apu=Apu::new();self.bg_palette_ram.fill(0);self.obj_palette_ram.fill(0);self.bg_palette_index=0;self.obj_palette_index=0;
        self.joypad=Joypad::new();self.serial=SerialPort::new();self.vram_bank=0;self.wram_bank=1;
        self.double_speed=false;self.speed_switch_prepared=false;self.ppu_mode=0;
        self.hdma_source=0;self.hdma_destination=0x8000;self.hdma_remaining_blocks=0;self.hdma_active=false;self.hdma_hblank=false;self.hdma_cycles_remaining=Self::HDMA_DOT_DOMAIN_BIT;
        Ok(())
    }
    #[inline] fn read_boot_rom(&self,address:u16)->Option<u8> {
        if !self.boot_rom_mapped {return None;}
        let rom=self.boot_rom.as_ref()?;
        let index=if address<=0x00FF {Some(usize::from(address))}
            else if self.mode.has_cgb_hardware()&&(0x0200..=0x08FF).contains(&address){Some(usize::from(address))}
            else {None};
        index.and_then(|i|rom.get(i).copied())
    }
    /// CPU-visible read path, including OAM DMA bus ownership.
    // The serialized counter stores remaining CPU T-cycles. Its high bit carries
    // the half-dot phase for standalone T-cycle ticking in CGB double speed.
    const OAM_DMA_PHASE_BIT: u16 = 0x8000;
    const OAM_DMA_TOTAL_T_CYCLES: u16 = 640;
    const HDMA_DOT_DOMAIN_BIT: u16 = 0x8000;
    const HDMA_CANCEL_AFTER_BLOCK_BIT: u16 = 0x4000;
    const HDMA_LEGACY_STALL_BIT: u16 = 0x2000;
    const HDMA_TRANSFER_MASK: u16 = !(Self::HDMA_DOT_DOMAIN_BIT | Self::HDMA_CANCEL_AFTER_BLOCK_BIT | Self::HDMA_LEGACY_STALL_BIT);

    #[inline]
    fn oam_dma_t_cycles_remaining(&self) -> u16 {
        self.dma_cycles_remaining & !Self::OAM_DMA_PHASE_BIT
    }

    #[inline]
    fn oam_dma_t_phase(&self) -> bool {
        self.dma_cycles_remaining & Self::OAM_DMA_PHASE_BIT != 0
    }

    #[inline]
    fn set_oam_dma_t_cycles_remaining(&mut self, t_cycles: u16) {
        self.dma_cycles_remaining = t_cycles | if self.oam_dma_t_phase() {
            Self::OAM_DMA_PHASE_BIT
        } else {
            0
        };
    }

    #[inline]
    fn set_oam_dma_t_phase(&mut self, phase: bool) {
        self.dma_cycles_remaining = self.oam_dma_t_cycles_remaining()
            | if phase { Self::OAM_DMA_PHASE_BIT } else { 0 };
    }

    /// Advance OAM DMA by one CPU T-cycle. Four T-cycles commit one byte:
    /// 640 LCD dots at normal speed and 320 dots at CGB double speed.
    pub(crate) fn tick_oam_dma_t_cycle(&mut self) {
        let remaining = self.oam_dma_t_cycles_remaining();
        if remaining == 0 {
            return;
        }

        let elapsed = Self::OAM_DMA_TOTAL_T_CYCLES - remaining;
        let next_elapsed = elapsed + 1;
        if next_elapsed % 4 == 0 {
            let index = usize::from(next_elapsed / 4 - 1);
            let source = (u16::from(self.io[0x46]) << 8).wrapping_add(index as u16);
            let value = self.read(source);
            self.oam[index] = value;
        }
        self.set_oam_dma_t_cycles_remaining(remaining - 1);
    }

    fn hdma_dots_remaining(&self) -> u16 {
        self.hdma_cycles_remaining & Self::HDMA_TRANSFER_MASK
    }

    #[inline]
    fn hdma_legacy_stall(&self) -> bool {
        self.hdma_cycles_remaining & Self::HDMA_LEGACY_STALL_BIT != 0
    }

    #[inline]
    fn hdma_cancel_after_block(&self) -> bool {
        self.hdma_cycles_remaining & Self::HDMA_CANCEL_AFTER_BLOCK_BIT != 0
    }

    #[inline]
    fn set_hdma_dots_remaining(&mut self, dots: u16) {
        self.hdma_cycles_remaining = Self::HDMA_DOT_DOMAIN_BIT
            | dots
            | (self.hdma_cycles_remaining
                & (Self::HDMA_LEGACY_STALL_BIT | Self::HDMA_CANCEL_AFTER_BLOCK_BIT));
    }

    /// Migrate legacy OAM/HDMA counters while retaining the serialized layout.
    pub(crate) fn migrate_legacy_dma_counters(&mut self, save_state_version: u16) {
        let oam_remaining = self.oam_dma_t_cycles_remaining();
        if save_state_version < 5
            && !self.oam_dma_t_phase()
            && oam_remaining > Self::OAM_DMA_TOTAL_T_CYCLES
            && oam_remaining <= 1280
        {
            let elapsed_old_t_cycles = 1280 - oam_remaining;
            let copied_bytes = elapsed_old_t_cycles / 8;
            let phase_t_cycles = (elapsed_old_t_cycles % 8).min(3);
            let elapsed_new_t_cycles = copied_bytes * 4 + phase_t_cycles;
            self.dma_cycles_remaining = Self::OAM_DMA_TOTAL_T_CYCLES - elapsed_new_t_cycles;
        } else if save_state_version == 5 && self.double_speed && oam_remaining != 0 {
            let elapsed_dots = 640 - oam_remaining;
            let copied_bytes = elapsed_dots / 4;
            let phase_t_cycles = ((elapsed_dots % 4) * 2
                + u16::from(self.oam_dma_t_phase())).min(3);
            let elapsed_t_cycles = copied_bytes * 4 + phase_t_cycles;
            self.dma_cycles_remaining = (Self::OAM_DMA_TOTAL_T_CYCLES - elapsed_t_cycles)
                | (self.dma_cycles_remaining & Self::OAM_DMA_PHASE_BIT);
        }

        // Old payloads have no dot-domain marker. Their HDMA counter was
        // measured in CPU T-cycles, and their active block was copied at once.
        // Convert once, then retain only the old in-flight stall for HBlank DMA.
        if self.hdma_cycles_remaining & Self::HDMA_DOT_DOMAIN_BIT == 0 {
            let old_remaining = self.hdma_cycles_remaining;
            if old_remaining <= 8192 {
                let dots = if self.double_speed {
                    old_remaining.div_ceil(2)
                } else {
                    old_remaining
                };
                let legacy_stall = if self.hdma_active && self.hdma_hblank && dots != 0 {
                    Self::HDMA_LEGACY_STALL_BIT
                } else {
                    0
                };
                self.hdma_cycles_remaining = Self::HDMA_DOT_DOMAIN_BIT | dots | legacy_stall;
            }
        }
    }

    /// CGB has independent cartridge and WRAM buses. During OAM DMA the CPU
    /// may use the opposite bus; DMG and unclassified source pages remain
    /// restricted to HRAM until the transfer releases the bus.
    #[inline]
    fn oam_dma_cpu_accessible(&self,address:u16)->bool {
        if self.oam_dma_t_cycles_remaining()==0 || (0xFF80..=0xFFFE).contains(&address) {
            return true;
        }
        if !self.mode.has_cgb_hardware() {
            return false;
        }
        match self.io[0x46] {
            0x00..=0x7F | 0xA0..=0xBF => {
                matches!(Self::region(address),MemoryRegion::WorkRam|MemoryRegion::EchoRam)
            }
            0xC0..=0xDF => {
                matches!(Self::region(address),MemoryRegion::CartridgeRom|MemoryRegion::CartridgeRam)
            }
            _ => false,
        }
    }

    /// CPU-visible read path, including model-specific OAM DMA bus ownership.
    #[inline] pub(crate) fn cpu_read(&self,address:u16)->u8 {
        if !self.oam_dma_cpu_accessible(address) { return 0xFF; }
        if self.io[0x40]&0x80!=0 && ((0x8000..=0x9FFF).contains(&address)&&self.ppu_mode==3 || (0xFE00..=0xFE9F).contains(&address)&&(self.ppu_mode==2||self.ppu_mode==3)) { return 0xFF; }
        if self.cgb_registers_accessible() && self.ppu_mode==3 && matches!(address,0xFF69|0xFF6B) { return 0xFF; }
        self.read(address)
    }
    /// CPU-visible write path, including model-specific OAM DMA bus ownership.
    #[inline] pub(crate) fn cpu_write(&mut self,address:u16,value:u8) {
        if address!=0xFF46 && !self.oam_dma_cpu_accessible(address) { return; }
        if self.io[0x40]&0x80!=0 && ((0x8000..=0x9FFF).contains(&address)&&self.ppu_mode==3 || (0xFE00..=0xFE9F).contains(&address)&&(self.ppu_mode==2||self.ppu_mode==3)) { return; }
        if self.cgb_registers_accessible() && self.ppu_mode==3 && matches!(address,0xFF69|0xFF6B) { return; }
        self.write(address,value);
    }
    /// CGB General DMA halts the CPU; OAM DMA applies source-bus-specific locks.
    /// DMG still requires HRAM execution while OAM DMA owns the external bus.
    #[inline] pub(crate) fn cpu_stalled(&self)->bool {self.hdma_dots_remaining()!=0}

    #[cfg(test)]
    pub(crate) fn hdma_cycles_remaining(&self) -> u16 {
        self.hdma_dots_remaining()
    }

    #[cfg(test)]
    pub(crate) fn dma_cycles_remaining(&self) -> u16 {
        self.oam_dma_t_cycles_remaining()
    }
    pub(crate) fn is_valid(&self)->bool {
        let hdma_mid_block = self.hdma_dots_remaining() != 0 && !self.hdma_legacy_stall();
        (match &self.gba_legacy_ram {
            Some(ram) => self.mode.is_gba_compatibility()
                && self.vram.is_empty() && self.wram.is_empty()
                && ram.ewram.len() == 0x40000 && ram.iwram.len() == 0x8000,
            None => self.vram.len() == 0x4000 && self.wram.len() == 0x8000,
        }) && self.oam.len()==0xA0&&self.hram.len()==0x7F&&self.io.len()==0x80
        &&self.bg_palette_ram.len()==64&&self.obj_palette_ram.len()==64&&self.vram_bank<=1&&(1..=7).contains(&self.wram_bank)
        &&self.ppu_mode<=3&&self.ppu_mode==(self.io[0x41]&3)&&self.oam_dma_t_cycles_remaining()<=Self::OAM_DMA_TOTAL_T_CYCLES&&self.hdma_remaining_blocks<=128&&(self.hdma_cycles_remaining & Self::HDMA_DOT_DOMAIN_BIT)!=0&&self.hdma_dots_remaining()<=4096
        &&(hdma_mid_block||self.hdma_source&0x0F==0)&&(0x8000..=0x9FFF).contains(&self.hdma_destination)&&(hdma_mid_block||self.hdma_destination&0x0F==0)
        &&self.bg_palette_index&0x40==0&&self.obj_palette_index&0x40==0
        &&self.boot_rom.as_ref().is_none_or(|rom|rom.len()==if self.mode.has_cgb_hardware(){0x900}else{0x100})
        &&(!self.boot_rom_mapped||self.boot_rom.is_some())&&self.cartridge.is_valid()&&self.apu.is_valid()
    }
    #[inline] pub fn mode(&self) -> HardwareMode { self.mode }
    #[inline] pub fn region(address: u16) -> MemoryRegion {
        match address {
            0x0000..=0x7FFF => MemoryRegion::CartridgeRom,
            0x8000..=0x9FFF => MemoryRegion::VideoRam,
            0xA000..=0xBFFF => MemoryRegion::CartridgeRam,
            0xC000..=0xDFFF => MemoryRegion::WorkRam,
            0xE000..=0xFDFF => MemoryRegion::EchoRam,
            0xFE00..=0xFE9F => MemoryRegion::Oam,
            0xFEA0..=0xFEFF => MemoryRegion::Unusable,
            0xFF00..=0xFF7F => MemoryRegion::Io,
            0xFF80..=0xFFFE => MemoryRegion::HighRam,
            0xFFFF => MemoryRegion::InterruptEnable,
        }
    }
    #[inline] pub fn read(&self, address: u16) -> u8 {
        match address {
            0x0000..=0x7FFF => self.read_boot_rom(address).unwrap_or_else(|| self.cartridge.read(address)),
            0xA000..=0xBFFF => self.cartridge.read(address),
            0x8000..=0x9FFF => {
                let bank = if self.cgb_registers_accessible() { self.vram_bank & 1 } else { 0 };
                self.read_vram_index(usize::from(bank) * 0x2000 + usize::from(address - 0x8000))
            }
            0xC000..=0xCFFF => self.read_wram_index(usize::from(address - 0xC000)),
            0xD000..=0xDFFF => {
                let bank = if self.cgb_registers_accessible() { self.wram_bank.max(1) & 7 } else { 1 };
                self.read_wram_index(usize::from(bank) * 0x1000 + usize::from(address - 0xD000))
            }
            0xE000..=0xEFFF => self.read(address - 0x2000),
            0xF000..=0xFDFF => self.read(address - 0x2000),
            0xFE00..=0xFE9F => self.oam[usize::from(address - 0xFE00)],
            0xFEA0..=0xFEFF => 0xFF,
            0xFF00 => self.joypad.read(),
            0xFF01 => self.serial.read_sb(),
            0xFF02 => self.serial.read_sc(self.cgb_registers_accessible()),
            0xFF04..=0xFF07 => self.timer.read(address),
            0xFF0F => self.io[0x0F] | 0xE0,
            0xFF50 => if self.boot_rom_mapped {0xFE}else{0xFF},
            0xFF68 if self.cgb_registers_accessible() => 0x40 | self.bg_palette_index,
            0xFF69 if self.cgb_registers_accessible() => self.bg_palette_ram[usize::from(self.bg_palette_index & 0x3F)],
            0xFF6A if self.cgb_registers_accessible() => 0x40 | self.obj_palette_index,
            0xFF6B if self.cgb_registers_accessible() => self.obj_palette_ram[usize::from(self.obj_palette_index & 0x3F)],
            0xFF72 | 0xFF73 | 0xFF75 if self.mode.has_cgb_hardware() => self.io[usize::from(address - 0xFF00)],
            0xFF4D if self.speed_switch_available() => 0x7E | (u8::from(self.double_speed) << 7) | u8::from(self.speed_switch_prepared),
            0xFF4D => 0xFF,
            0xFF4F | 0xFF51..=0xFF56 | 0xFF68..=0xFF6B | 0xFF70..=0xFF75 if !self.cgb_registers_accessible() => 0xFF,
            0xFF55 if self.cgb_registers_accessible() => self.hdma_status(),
            0xFF10..=0xFF26 | 0xFF30..=0xFF3F => self.apu.read(address),
            0xFF00..=0xFF7F => match address { 0xFF4F if self.cgb_registers_accessible() => 0xFE | self.vram_bank, 0xFF70 if self.cgb_registers_accessible() => 0xF8 | self.wram_bank, _ => self.io[usize::from(address - 0xFF00)] },
            0xFF80..=0xFFFE => self.hram[usize::from(address - 0xFF80)],
            0xFFFF => self.interrupt_enable,
        }
    }
    #[inline] pub fn write(&mut self, address: u16, value: u8) {
        match address {
            0x0000..=0x7FFF | 0xA000..=0xBFFF => self.cartridge.write(address, value),
            0x8000..=0x9FFF => {
                let bank = if self.cgb_registers_accessible() { self.vram_bank & 1 } else { 0 };
                self.write_vram_index(usize::from(bank) * 0x2000 + usize::from(address - 0x8000), value);
            }
            0xC000..=0xCFFF => self.write_wram_index(usize::from(address - 0xC000), value),
            0xD000..=0xDFFF => {
                let bank = if self.cgb_registers_accessible() { self.wram_bank.max(1) & 7 } else { 1 };
                self.write_wram_index(usize::from(bank) * 0x1000 + usize::from(address - 0xD000), value);
            }
            0xE000..=0xEFFF => self.write(address - 0x2000, value),
            0xF000..=0xFDFF => self.write(address - 0x2000, value),
            0xFE00..=0xFE9F => self.oam[usize::from(address - 0xFE00)] = value,
            0xFEA0..=0xFEFF => {}
            0xFF00 => { if self.joypad.write(value) { self.request_interrupt(4); } },
            0xFF01 => self.serial.write_sb(value),
            0xFF02 => self.serial.write_sc(value,self.cgb_registers_accessible()),
            0xFF04..=0xFF07 => self.timer.write(address, value),
            0xFF0F => self.io[0x0F] = value & 0x1F,
            0xFF50 => { if self.boot_rom_mapped && value & 1 != 0 { self.boot_rom_mapped = false; } },
            0xFF68 if self.cgb_registers_accessible() => self.bg_palette_index = value & 0xBF,
            0xFF69 if self.cgb_registers_accessible() => { let index=usize::from(self.bg_palette_index&0x3F); self.bg_palette_ram[index]=value; if self.bg_palette_index&0x80!=0 { self.bg_palette_index=0x80|((self.bg_palette_index.wrapping_add(1))&0x3F); } },
            0xFF6A if self.cgb_registers_accessible() => self.obj_palette_index = value & 0xBF,
            0xFF6B if self.cgb_registers_accessible() => { let index=usize::from(self.obj_palette_index&0x3F); self.obj_palette_ram[index]=value; if self.obj_palette_index&0x80!=0 { self.obj_palette_index=0x80|((self.obj_palette_index.wrapping_add(1))&0x3F); } },
            0xFF72 | 0xFF73 | 0xFF75 if self.mode.has_cgb_hardware() => self.io[usize::from(address - 0xFF00)] = value,
            0xFF46 => {
                self.io[0x46] = value;
                // The bus lock and data movement both last 640 LCD dots,
                // independent of the CPU clock domain.
                self.set_oam_dma_t_cycles_remaining(Self::OAM_DMA_TOTAL_T_CYCLES);
            },
            0xFF4D if self.speed_switch_available() => self.speed_switch_prepared = value & 1 != 0,
            0xFF4D => {},
            0xFF4F | 0xFF51..=0xFF56 | 0xFF68..=0xFF6B | 0xFF70..=0xFF75 if !self.cgb_registers_accessible() => {},
            0xFF51 => { self.io[0x51]=value; self.hdma_source = (u16::from(value)<<8)|(self.hdma_source&0x00F0); },
            0xFF52 => { self.io[0x52]=value&0xF0; self.hdma_source = (self.hdma_source&0xFF00)|u16::from(value&0xF0); },
            0xFF53 => { self.io[0x53]=value&0x1F; self.hdma_destination = 0x8000|((u16::from(value&0x1F))<<8)|(self.hdma_destination&0x00F0); },
            0xFF54 => { self.io[0x54]=value&0xF0; self.hdma_destination = (self.hdma_destination&0xFF00)|u16::from(value&0xF0); },
            0xFF55 => self.start_hdma(value),
            0xFF41 => self.io[0x41] = (self.io[0x41] & 0x07) | (value & 0x78) | 0x80,
            0xFF44 => {},
            0xFF10..=0xFF26 | 0xFF30..=0xFF3F => self.apu.write(address,value),
            0xFF00..=0xFF7F => {
                self.io[usize::from(address - 0xFF00)] = value;
                if self.cgb_registers_accessible() {
                    match address { 0xFF4F => self.vram_bank = value & 1, 0xFF70 => self.wram_bank = (value & 7).max(1), _ => {} }
                }
            }
            0xFF80..=0xFFFE => self.hram[usize::from(address - 0xFF80)] = value,
            0xFFFF => self.interrupt_enable = value,
        }
    }
    /// Convert one CGB RGB555 palette entry to opaque RGB888.
    pub(crate) fn ppu_palette_color(&self,object:bool,palette:u8,color:u8)->u32 {
        let ram=if object {&self.obj_palette_ram}else{&self.bg_palette_ram};
        let index=usize::from(palette&7)*8+usize::from(color&3)*2;
        let raw=u16::from(ram[index])|((u16::from(ram[index+1])&0x7F)<<8);
        let red=(raw&0x1F) as u8;let green=((raw>>5)&0x1F) as u8;let blue=((raw>>10)&0x1F) as u8;
        let expand=|v:u8|(v<<3)|(v>>2);
        0xFF00_0000|(u32::from(expand(red))<<16)|(u32::from(expand(green))<<8)|u32::from(expand(blue))
    }
    #[inline] pub(crate) fn ppu_set_ly(&mut self, value: u8) { self.io[0x44] = value; }
    #[inline] pub(crate) fn ppu_set_stat(&mut self, value: u8) { self.io[0x41] = value; self.ppu_mode = value & 3; }
    #[inline] pub(crate) fn ppu_read_vram(&self, bank: u8, address: u16) -> u8 {
        let bank = if self.cgb_registers_accessible() { bank & 1 } else { 0 };
        self.read_vram_index(usize::from(bank) * 0x2000 + usize::from(address.wrapping_sub(0x8000) & 0x1FFF))
    }
    /// OAM DMA owns the OAM port while active; the PPU sees unavailable data
    /// rather than racing a DMA write on the same LCD dot.
    #[inline] pub(crate) fn ppu_read_oam(&self, index: usize) -> u8 {
        if self.oam_dma_t_cycles_remaining()!=0 { return 0xFF; }
        self.oam.get(index).copied().unwrap_or(0xFF)
    }
    #[inline] fn hdma_status(&self)->u8 {
        if self.hdma_active {(self.hdma_remaining_blocks.saturating_sub(1) as u8)&0x7F}
        else if self.hdma_remaining_blocks==0 {0xFF}
        else {0x80|((self.hdma_remaining_blocks.saturating_sub(1) as u8)&0x7F)}
    }
    fn start_hdma(&mut self,value:u8) {
        if self.hdma_active {
            if self.hdma_hblank && value & 0x80 == 0 {
                if self.hdma_dots_remaining() == 0 {
                    self.hdma_active = false;
                    self.hdma_hblank = false;
                } else {
                    // Finish the block already in flight, then stop before
                    // the next HBlank block is scheduled.
                    self.hdma_cycles_remaining |= Self::HDMA_CANCEL_AFTER_BLOCK_BIT;
                }
            }
            return;
        }
        self.hdma_remaining_blocks=u16::from(value&0x7F)+1;
        self.hdma_hblank=value&0x80!=0&&self.io[0x40]&0x80!=0;
        self.hdma_active=true;
        self.hdma_cycles_remaining=Self::HDMA_DOT_DOMAIN_BIT;
        if !self.hdma_hblank {
            self.set_hdma_dots_remaining(self.hdma_remaining_blocks * 32);
        }
    }

    fn copy_hdma_byte(&mut self, block_complete: bool) {
        let bank=if self.cgb_registers_accessible(){self.vram_bank&1}else{0};
        let value=self.read(self.hdma_source);
        let index=usize::from(bank)*0x2000
            +usize::from(self.hdma_destination.wrapping_sub(0x8000)&0x1FFF);
        self.write_vram_index(index, value);
        self.hdma_source=self.hdma_source.wrapping_add(1);
        self.hdma_destination=0x8000
            |(self.hdma_destination.wrapping_add(1).wrapping_sub(0x8000)&0x1FFF);

        if block_complete {
            self.hdma_remaining_blocks=self.hdma_remaining_blocks.saturating_sub(1);
            self.io[0x51]=(self.hdma_source>>8) as u8;
            self.io[0x52]=self.hdma_source as u8&0xF0;
            self.io[0x53]=((self.hdma_destination>>8) as u8)&0x1F;
            self.io[0x54]=self.hdma_destination as u8&0xF0;
            if self.hdma_remaining_blocks==0 {
                self.hdma_active=false;
                self.hdma_hblank=false;
            } else if self.hdma_cancel_after_block() {
                self.hdma_active=false;
                self.hdma_hblank=false;
            }
        }
    }

    /// Advance the CGB DMA engine by one LCD dot. Each byte occupies two dots;
    /// one 16-byte block therefore occupies 32 dots.
    pub(crate) fn tick_hdma_dot(&mut self) {
        let remaining=self.hdma_dots_remaining();
        if remaining==0 {return;}
        // General DMA may be requested at any LCD position, but it cannot
        // occupy VRAM while the PPU is scanning OAM or transferring pixels.
        // Keep the CPU stalled and the transfer cursor untouched until mode 0
        // or VBlank makes the VRAM bus available. HBlank DMA is already
        // scheduled by the PPU and follows its per-line block window.
        if self.hdma_active
            && !self.hdma_hblank
            && self.io[0x40] & 0x80 != 0
            && matches!(self.ppu_mode, 2 | 3)
        {
            return;
        }
        let next=remaining-1;
        let legacy_stall=self.hdma_legacy_stall();
        let cancel_after_block=self.hdma_cancel_after_block();
        if !legacy_stall && self.hdma_active && self.hdma_remaining_blocks!=0 {
            let elapsed_in_block=if next%32==0 {32}else{32-next%32};
            if elapsed_in_block%2==0 {
                self.copy_hdma_byte(elapsed_in_block==32);
            }
        }
        let flags=self.hdma_cycles_remaining & !Self::HDMA_TRANSFER_MASK;
        if next==0 {
            self.hdma_cycles_remaining=Self::HDMA_DOT_DOMAIN_BIT;
            if cancel_after_block || self.hdma_remaining_blocks==0 {
                self.hdma_active=false;
                self.hdma_hblank=false;
            }
        } else {
            self.hdma_cycles_remaining=next|flags;
        }
    }

    /// Called by the PPU on each visible-line HBlank entry for CGB HBlank DMA.
    pub(crate) fn hblank_dma_transfer(&mut self) {
        if self.hdma_active && self.hdma_hblank && self.hdma_dots_remaining()==0
            && self.hdma_remaining_blocks!=0
        {
            self.set_hdma_dots_remaining(32);
        }
    }
    /// Advance audio hardware in master-clock dots.
    pub fn tick_apu(&mut self,dots:u32) { self.apu.tick(dots); }
    /// Drain generated stereo frames into caller-owned storage.
    pub fn drain_audio_samples(&mut self,output:&mut [[i16;2]])->usize { self.apu.drain_samples(output) }
    #[inline] pub fn apu(&self)->&Apu { &self.apu }
    /// Advance CPU-clocked devices and return interrupt requests for this edge.
    ///
    /// The caller commits the returned mask only after all devices for the same
    /// T-cycle have advanced. This gives device requests one deterministic
    /// arbitration point instead of exposing timer/serial IF changes early.
    pub(crate) fn tick_devices(&mut self, t_cycles: u32) -> u8 {
        let mut requests = 0;
        if self.timer.tick(t_cycles) { requests |= 1 << 2; }
        if self.serial.tick(t_cycles,self.cgb_registers_accessible()) { requests |= 1 << 3; }
        requests
    }
    /// Atomically latch all interrupt requests generated on one device edge.
    #[inline]
    pub(crate) fn commit_interrupt_requests(&mut self, requests: u8) {
        self.io[0x0F] |= requests & 0x1F;
    }
    /// Advance CPU-clocked devices and immediately commit their interrupt requests.
    /// Standalone device tests and external callers retain the original API.
    pub fn tick(&mut self, t_cycles: u32) {
        let requests = self.tick_devices(t_cycles);
        let dots = if self.double_speed {
            let accumulated = t_cycles + u32::from(self.oam_dma_t_phase());
            self.set_oam_dma_t_phase(accumulated & 1 != 0);
            accumulated / 2
        } else {
            self.set_oam_dma_t_phase(false);
            t_cycles
        };
        let active_t_cycles = t_cycles.min(u32::from(self.oam_dma_t_cycles_remaining()));
        for _ in 0..active_t_cycles {
            self.tick_oam_dma_t_cycle();
        }
        let active_dots = dots.min(u32::from(self.hdma_dots_remaining()));
        for _ in 0..active_dots {
            self.tick_hdma_dot();
        }
        self.commit_interrupt_requests(requests);
    }
    /// Clock an externally-driven serial transfer edge (for a linked second console).
    pub fn serial_external_clock(&mut self, incoming_bit: u8) { if self.serial.external_clock(incoming_bit) { self.request_interrupt(3); } }
    #[inline] pub fn serial(&self) -> &SerialPort { &self.serial }
    #[inline] pub(crate) fn take_serial_output_byte(&mut self)->Option<u8> { self.serial.take_completed_byte() }
    /// Set a physical input; selected falling edges request the joypad interrupt.
    pub fn set_button(&mut self, button: JoypadButton, pressed: bool) {
        if self.joypad.set_button(button, pressed) { self.request_interrupt(4); }
    }
    #[inline] pub fn joypad(&self) -> &Joypad { &self.joypad }
    #[inline] pub fn double_speed(&self) -> bool { self.double_speed }
    /// STOP toggles CGB speed only when KEY1 prepare was set; returns whether it switched.
    pub fn handle_stop(&mut self) -> bool {
        if self.speed_switch_available() && self.speed_switch_prepared {
            self.double_speed = !self.double_speed;
            self.speed_switch_prepared = false;
            true
        } else { self.timer.write(0xFF04,0); false }
    }
    /// Request one of the five hardware interrupts (VBlank, STAT, timer, serial, joypad).
    pub fn request_interrupt(&mut self, bit: u8) { if bit < 5 { self.io[0x0F] |= 1 << bit; } }
    #[inline] pub fn pending_interrupts(&self) -> u8 { self.interrupt_enable & self.io[0x0F] & 0x1F }
    /// CPU interrupt sampling remains deferred for the full OAM DMA transfer.
    /// This is conservative even when CGB leaves the opposite data bus available.
    #[inline] pub(crate) fn cpu_pending_interrupts(&self)->u8 { if self.oam_dma_t_cycles_remaining()!=0 {0}else{self.pending_interrupts()} }
    /// Interrupt acknowledge is internal to the CPU/interrupt controller and bypasses bus gating.
    #[inline] pub(crate) fn acknowledge_interrupt(&mut self,bit:u8) { if bit<5 {self.io[0x0F]&=!(1<<bit);} }
    #[inline] pub fn interrupt_flags(&self) -> u8 { self.io[0x0F] | 0xE0 }
    #[inline] pub fn interrupt_enable(&self) -> u8 { self.interrupt_enable }
    pub fn cartridge(&self) -> &Cartridge { &self.cartridge }
    pub fn cartridge_mut(&mut self) -> &mut Cartridge { &mut self.cartridge }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_cart() -> Cartridge {
        let mut rom = vec![0; 0x8000];
        rom[0x143] = 0x80; rom[0x147] = 0; rom[0x148] = 0; rom[0x149] = 0;
        Cartridge::from_bytes(rom).unwrap()
    }
    #[test]
    fn general_dma_waits_for_vram_access_and_resumes_across_hblanks() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        for index in 0..32u16 {
            bus.write(0xC000+index,index as u8+1);
        }
        bus.write(0xFF40,0x80);
        bus.ppu_set_stat(0x83); // LCD enabled, mode 3.
        bus.write(0xFF51,0xC0);
        bus.write(0xFF52,0x00);
        bus.write(0xFF53,0x00);
        bus.write(0xFF54,0x00);
        bus.write(0xFF55,0x01); // Two 16-byte GDMA blocks.
        assert!(bus.cpu_stalled());

        for _ in 0..64 {
            bus.tick_hdma_dot();
        }
        assert_eq!(bus.ppu_read_vram(0,0x8000),0);
        assert_eq!(bus.hdma_cycles_remaining(),64);
        assert_eq!(bus.hdma_remaining_blocks,2);

        bus.ppu_set_stat(0x80); // HBlank: first block may now use VRAM.
        for _ in 0..32 {
            bus.tick_hdma_dot();
        }
        assert_eq!(bus.ppu_read_vram(0,0x8000),1);
        assert_eq!(bus.ppu_read_vram(0,0x800F),16);
        assert_eq!(bus.hdma_remaining_blocks,1);
        assert!(bus.cpu_stalled());

        bus.ppu_set_stat(0x83); // Next visible-line transfer period.
        for _ in 0..64 {
            bus.tick_hdma_dot();
        }
        assert_eq!(bus.hdma_cycles_remaining(),32);
        assert_eq!(bus.ppu_read_vram(0,0x8010),0);

        bus.ppu_set_stat(0x80); // Next HBlank resumes the second block.
        for _ in 0..32 {
            bus.tick_hdma_dot();
        }
        assert_eq!(bus.ppu_read_vram(0,0x8010),17);
        assert_eq!(bus.ppu_read_vram(0,0x801F),32);
        assert_eq!(bus.hdma_remaining_blocks,0);
        assert!(!bus.cpu_stalled());
    }

    #[test] fn echo_ram_mirrors_work_ram_in_both_directions() {
        let mut bus = MemoryBus::new(HardwareMode::Dmg, test_cart());
        bus.write(0xC123, 0x5A); assert_eq!(bus.read(0xE123), 0x5A);
        bus.write(0xF234, 0xA5); assert_eq!(bus.read(0xD234), 0xA5);
    }
    #[test] fn timer_registers_and_interrupt_flag_are_wired_to_the_bus() {
        let mut bus = MemoryBus::new(HardwareMode::Dmg, test_cart());
        assert_eq!(bus.read(0xFF0F) & 0x1F, 1);
        bus.write(0xFF04, 0); bus.write(0xFF06, 0x42); bus.write(0xFF05, 0xFF); bus.write(0xFF07, 0x05);
        bus.tick(16); bus.tick(4);
        assert_eq!(bus.read(0xFF05), 0x42);
        assert_ne!(bus.read(0xFF0F) & 0x04, 0);
        bus.write(0xFF0F, 0); assert_eq!(bus.read(0xFF0F), 0xE0);
    }
    #[test] fn joypad_register_and_interrupt_follow_selected_inputs() {
        let mut bus=MemoryBus::new(HardwareMode::Dmg,test_cart());
        bus.write(0xFF00,0x10);
        bus.set_button(JoypadButton::A,true);
        assert_eq!(bus.read(0xFF00)&1,0);
        assert_ne!(bus.interrupt_flags()&0x10,0);
        bus.write(0xFF0F,0);
        bus.write(0xFF00,0x20);
        bus.set_button(JoypadButton::Right,true);
        assert_eq!(bus.read(0xFF00)&1,0);
        assert_ne!(bus.interrupt_flags()&0x10,0);
    }
    #[test] fn oam_dma_copies_one_byte_per_four_cpu_t_cycles_and_keeps_hram_accessible() {
        let mut bus=MemoryBus::new(HardwareMode::Dmg,test_cart());
        for i in 0..0xA0u16 {bus.write(0xC000+i,(i as u8)^0x5A);}
        bus.write(0xFE00,0xCC);
        bus.write(0xFE9F,0xDD);
        bus.write(0xFF80,0x5A);
        bus.write(0xFF46,0xC0);
        assert_eq!(bus.read(0xFE00),0xCC,"DMA must not copy the full OAM at start");
        assert_eq!(bus.read(0xFE9F),0xDD);
        assert!(!bus.cpu_stalled(),"OAM DMA must not freeze HRAM execution");
        assert_eq!(bus.cpu_read(0xC000),0xFF);
        assert_eq!(bus.cpu_read(0xFF80),0x5A);

        bus.tick(3);
        assert_eq!(bus.read(0xFE00),0xCC,"first byte is not visible before T-cycle four");
        bus.tick(1);
        assert_eq!(bus.read(0xFE00),0x5A);
        assert_eq!(bus.read(0xFE9F),0xDD);

        bus.tick(635);
        assert_eq!(bus.dma_cycles_remaining(),1);
        assert_eq!(bus.read(0xFE9E),0x9E^0x5A);
        assert_eq!(bus.read(0xFE9F),0xDD,"last byte must wait for dot 640");
        assert_eq!(bus.cpu_read(0xC000),0xFF);

        bus.tick(1);
        assert_eq!(bus.read(0xFE9F),0x9F^0x5A);
        assert_eq!(bus.dma_cycles_remaining(),0);
        assert_eq!(bus.cpu_read(0xC000),0x5A);
    }
    #[test]
    fn cgb_oam_dma_from_wram_leaves_the_cartridge_bus_accessible() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        bus.write(0xC000,0x5A);
        bus.write(0xFF46,0xC0);
        assert_eq!(bus.cpu_read(0x0000),bus.read(0x0000));
        assert_eq!(bus.cpu_read(0xA000),bus.read(0xA000));
        assert_eq!(bus.cpu_read(0xC000),0xFF);
        bus.cpu_write(0xC000,0xA5);
        assert_eq!(bus.read(0xC000),0x5A);
        assert_eq!(bus.cpu_read(0xFF80),0);
    }

    #[test]
    fn cgb_oam_dma_from_cartridge_leaves_wram_and_echo_accessible() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        bus.write(0xC000,0x5A);
        bus.write(0xFF46,0x00);
        assert_eq!(bus.cpu_read(0x0000),0xFF);
        assert_eq!(bus.cpu_read(0xC000),0x5A);
        bus.cpu_write(0xC000,0xA5);
        assert_eq!(bus.read(0xC000),0xA5);
        assert_eq!(bus.cpu_read(0xE000),0xA5);
        bus.cpu_write(0xE001,0x3C);
        assert_eq!(bus.read(0xC001),0x3C);
    }

    #[test]
    fn dmg_oam_dma_keeps_the_full_non_hram_bus_lock() {
        let mut bus=MemoryBus::new(HardwareMode::Dmg,test_cart());
        bus.write(0xC000,0x5A);
        bus.write(0xFF46,0xC0);
        assert_eq!(bus.cpu_read(0x0000),0xFF);
        assert_eq!(bus.cpu_read(0xC000),0xFF);
        assert_eq!(bus.cpu_read(0xFF80),0);
    }

    #[test] fn oam_dma_defers_interrupt_service_until_external_bus_is_released() {
        use crate::Sm83;
        let mut bus=MemoryBus::new(HardwareMode::Dmg,test_cart());
        bus.write(0xFFFF,0x01);
        bus.write(0xFF0F,0x01);
        bus.write(0xFF80,0x00); // NOP in HRAM
        bus.write(0xFF46,0xC0);
        let mut cpu=Sm83::new();
        cpu.pc=0xFF80;
        cpu.ime=true;
        assert_eq!(cpu.step(&mut bus).unwrap(),1);
        assert_eq!(cpu.pc,0xFF81,"pending interrupt must not vector into an inaccessible ROM bus");
        assert!(cpu.ime,"interrupt remains pending while OAM DMA is active");
        assert_eq!(bus.interrupt_flags()&1,1);
        bus.tick(636);
        assert_eq!(bus.dma_cycles_remaining,0);
        assert_eq!(cpu.step(&mut bus).unwrap(),5);
        assert_eq!(cpu.pc,0x40);
        assert_eq!(bus.interrupt_flags()&1,0);
    }
    #[test] fn cpu_executes_hram_instructions_during_oam_dma() {
        use crate::Sm83;
        let mut bus=MemoryBus::new(HardwareMode::Dmg,test_cart());
        bus.write(0xFF80,0x3E); // LD A, 0x42
        bus.write(0xFF81,0x42);
        bus.write(0xFF82,0x00); // NOP
        bus.write(0xFF46,0xC0);
        let mut cpu=Sm83::new();
        cpu.pc=0xFF80;
        assert_eq!(cpu.step(&mut bus).unwrap(),2);
        assert_eq!(cpu.a,0x42);
        assert_eq!(cpu.pc,0xFF82);
        assert_eq!(bus.cpu_read(0xC000),0xFF);
        assert!(!bus.cpu_stalled());
        assert_eq!(bus.dma_cycles_remaining,632);
    }
    #[test] fn oam_dma_uses_cpu_clock_and_finishes_in_320_dots_at_cgb_double_speed() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        bus.write(0xFF4D,1);assert!(bus.handle_stop());assert!(bus.double_speed());
        bus.write(0xC000,0xA5);
        bus.write(0xFF46,0xC0);
        assert_eq!(bus.dma_cycles_remaining(),640);
        bus.tick(3);
        assert_eq!(bus.read(0xFE00),0,"the first byte needs four CPU T-cycles");
        bus.tick(1);
        assert_eq!(bus.read(0xFE00),0xA5);
        assert_eq!(bus.dma_cycles_remaining(),636);
        bus.tick(635);assert_eq!(bus.dma_cycles_remaining(),1);
        bus.tick(1);assert_eq!(bus.dma_cycles_remaining(),0);
        assert!(!bus.cpu_stalled());
    }

    #[test]
    fn legacy_double_speed_dma_counter_migrates_to_cpu_t_cycle_cadence() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        bus.write(0xFF4D,1);
        assert!(bus.handle_stop());
        bus.dma_cycles_remaining=1272; // Eight old-domain T-cycles = four LCD dots.
        bus.migrate_legacy_dma_counters(4);
        assert_eq!(bus.dma_cycles_remaining(),636);
    }
    #[test]
    fn version_five_double_speed_oam_dma_migrates_without_replaying_a_byte() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        bus.write(0xFF4D,1);
        assert!(bus.handle_stop());
        bus.write(0xC000,0x5A);
        bus.write(0xC001,0xA5);
        bus.write(0xFF46,0xC0);
        // v5 had completed four LCD dots and copied byte zero. Its counter
        // therefore records 636 remaining dots, not T-cycles.
        bus.oam[0]=0x5A;
        bus.dma_cycles_remaining=636;
        bus.migrate_legacy_dma_counters(5);
        assert_eq!(bus.dma_cycles_remaining(),636);
        assert_eq!(bus.read(0xFE00),0x5A);
        bus.tick(3);
        assert_eq!(bus.read(0xFE01),0);
        bus.tick(1);
        assert_eq!(bus.read(0xFE01),0xA5);
        assert_eq!(bus.dma_cycles_remaining(),632);
    }

    #[test]
    fn version_five_double_speed_oam_dma_migration_keeps_partial_byte_phase() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        bus.write(0xFF4D,1);
        assert!(bus.handle_stop());
        bus.write(0xC000,0x5A);
        bus.write(0xFF46,0xC0);
        // v5 had advanced two LCD dots but had not committed the first byte.
        bus.dma_cycles_remaining=638;
        bus.migrate_legacy_dma_counters(5);
        assert_eq!(bus.dma_cycles_remaining(),637);
        assert_eq!(bus.read(0xFE00),0);
        bus.tick(1);
        assert_eq!(bus.read(0xFE00),0x5A);
        assert_eq!(bus.dma_cycles_remaining(),636);
    }

    #[test] fn cpu_vram_and_oam_access_follow_ppu_modes() {
        let mut bus=MemoryBus::new(HardwareMode::Dmg,test_cart());
        bus.write(0xFF40,0x80);
        bus.write(0x8000,0x12);
        bus.ppu_set_stat(0x83);
        assert_eq!(bus.cpu_read(0x8000),0xFF);
        bus.cpu_write(0x8000,0x34);
        assert_eq!(bus.read(0x8000),0x12);
        bus.ppu_set_stat(0x82);
        bus.write(0xFE00,0x56);
        assert_eq!(bus.cpu_read(0xFE00),0xFF);
        bus.ppu_set_stat(0x80);
        assert_eq!(bus.cpu_read(0xFE00),0x56);
    }
    #[test] fn apu_registers_and_wave_ram_are_connected() {
        let mut bus=MemoryBus::new(HardwareMode::Dmg,test_cart());
        bus.write(0xFF26,0x80);
        bus.write(0xFF11,0x80);bus.write(0xFF12,0xF0);bus.write(0xFF14,0x80);
        bus.write(0xFF30,0xA5);
        assert_eq!(bus.read(0xFF30),0xA5);
        assert_ne!(bus.read(0xFF26)&1,0);
        bus.tick_apu(20_000);
        let mut samples=[[0i16;2];16];
        assert_eq!(bus.drain_audio_samples(&mut samples),16);
    }
    #[test]
    fn gba_legacy_cgb_mode_keeps_color_features_but_disables_native_key1_speed_switch() {
        let mut bus=MemoryBus::new(HardwareMode::GbaCompatibilityCgb,test_cart());
        assert_eq!(bus.read(0xFF4F),0xFE);
        bus.write(0xFF4F,1);
        assert_eq!(bus.read(0xFF4F),0xFF);
        assert_eq!(bus.read(0xFF4D),0xFF);
        bus.write(0xFF4D,1);
        assert!(!bus.handle_stop());
        assert!(!bus.double_speed());
    }

    #[test] fn cgb_registers_are_unavailable_in_monochrome_compatibility_mode() {
        let mut bus=MemoryBus::new(HardwareMode::CgbCompatibility,test_cart());
        bus.write(0xFF4F,1);bus.write(0xFF70,7);bus.write(0xFF68,0x80);
        assert_eq!(bus.read(0xFF4F),0xFF);assert_eq!(bus.read(0xFF70),0xFF);
        assert_eq!(bus.read(0xFF68),0xFF);
        bus.write(0x8000,0x12);assert_eq!(bus.read(0x8000),0x12);
    }
    #[test] fn cgb_general_dma_copies_one_byte_every_two_dots_and_stalls_cpu() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        for i in 0..16u16 {bus.write(0xC000+i,(i as u8)^0x5A);}
        bus.write(0xFF40,0); // LCD off selects general DMA.
        bus.write(0xFF51,0xC0);bus.write(0xFF52,0);bus.write(0xFF53,0);bus.write(0xFF54,0);
        bus.write(0xFF55,0);
        assert_eq!(bus.read(0x8000),0,"GDMA must not copy a block at FF55 write");
        assert!(bus.cpu_stalled());
        bus.tick(1);
        assert_eq!(bus.read(0x8000),0,"first byte needs two LCD dots");
        bus.tick(1);
        assert_eq!(bus.read(0x8000),0x5A);
        assert_eq!(bus.read(0x8001),0);
        bus.tick(30);
        for i in 0..16u16 {assert_eq!(bus.read(0x8000+i),(i as u8)^0x5A);}
        assert!(!bus.cpu_stalled());
        assert_eq!(bus.read(0xFF55),0xFF);assert_eq!(bus.read(0xFF54),0x10);
    }
    #[test]
    fn cgb_general_dma_keeps_32_dot_block_duration_at_double_speed() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        bus.write(0xFF4D,1);
        assert!(bus.handle_stop());
        bus.write(0xFF40,0); // General DMA.
        for i in 0..16u16 {bus.write(0xC000+i,(i as u8)+1);}
        bus.write(0xFF51,0xC0);bus.write(0xFF52,0);bus.write(0xFF53,0);bus.write(0xFF54,0);
        bus.write(0xFF55,0);
        assert_eq!(bus.hdma_cycles_remaining(),32);

        bus.tick(3);
        assert_eq!(bus.hdma_cycles_remaining(),31);
        assert_eq!(bus.read(0x8000),0);
        bus.tick(1);
        assert_eq!(bus.hdma_cycles_remaining(),30);
        assert_eq!(bus.read(0x8000),1);

        bus.tick(59);
        assert_eq!(bus.hdma_cycles_remaining(),1);
        assert_eq!(bus.read(0x800F),0,"the final byte must wait for LCD dot 32");
        bus.tick(1);
        assert_eq!(bus.hdma_cycles_remaining(),0);
        assert_eq!(bus.read(0x800F),16);
        assert!(!bus.cpu_stalled());
    }

    #[test] fn cgb_hblank_dma_waits_for_hblank_and_copies_progressively() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        for i in 0..16u16 {bus.write(0xC100+i,i as u8);}
        bus.write(0xFF51,0xC1);bus.write(0xFF52,0);bus.write(0xFF53,0);bus.write(0xFF54,0x20);
        bus.write(0xFF55,0x80);
        assert_eq!(bus.read(0x8020),0);assert!(!bus.cpu_stalled());
        bus.hblank_dma_transfer();
        assert_eq!(bus.read(0x8020),0,"HBlank entry schedules, but does not instantly copy, the block");
        assert!(bus.cpu_stalled());
        bus.tick(1);
        assert_eq!(bus.read(0x8020),0);
        bus.tick(1);
        assert_eq!(bus.read(0x8020),0);
        assert_eq!(bus.read(0x8021),0);
        bus.tick(30);
        for i in 0..16u16 {assert_eq!(bus.read(0x8020+i),i as u8);}
        assert!(!bus.cpu_stalled());
        assert_eq!(bus.read(0xFF55),0xFF);
    }
    #[test]
    fn legacy_double_speed_hblank_dma_migrates_as_stall_only_without_recopying() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        bus.double_speed=true;
        bus.hdma_source=0xC010;
        bus.hdma_destination=0x8010;
        bus.hdma_remaining_blocks=1;
        bus.hdma_active=true;
        bus.hdma_hblank=true;
        bus.hdma_cycles_remaining=64; // Legacy 32-dot HBlank block at double speed.
        bus.write(0x8010,0xA5); // The legacy implementation had already copied it.

        bus.migrate_legacy_dma_counters(4);
        assert_eq!(bus.hdma_cycles_remaining(),32);
        assert!(bus.cpu_stalled());
        bus.tick(64);
        assert_eq!(bus.hdma_cycles_remaining(),0);
        assert!(!bus.cpu_stalled());
        assert!(bus.hdma_active,"the next HBlank block remains scheduled");
        assert_eq!(bus.read(0x8010),0xA5,"legacy migration must not replay the completed block");
    }

    #[test] fn cgb_hblank_dma_supports_128_blocks_and_cancels_after_the_active_block() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cart());
        for i in 0..0x800u16 {bus.write(0xC000+i,(i as u8).wrapping_mul(3));}
        bus.write(0xFF51,0xC0);bus.write(0xFF52,0);bus.write(0xFF53,0);bus.write(0xFF54,0);
        bus.write(0xFF55,0xFF);
        assert_eq!(bus.read(0xFF55),0x7F);
        assert_eq!(bus.read(0x8000),0);
        bus.hblank_dma_transfer();
        bus.tick(2);
        assert_eq!(bus.read(0x8000),0);
        assert_eq!(bus.read(0x8001),0,"the second byte has not reached its two-dot slot yet");
        assert!(bus.cpu_stalled());
        bus.write(0xFF55,0); // Cancel only after the current 16-byte block completes.
        assert!(bus.cpu_stalled());
        bus.tick(30);
        for i in 0..16u16 {assert_eq!(bus.read(0x8000+i),(i as u8).wrapping_mul(3));}
        assert_eq!(bus.read(0xFF55),0xFE);
        assert!(!bus.cpu_stalled());
    }
    #[test]
    fn cgb_compatibility_palette_ram_is_writable_only_during_boot_and_remains_visible_to_ppu() {
        let mut bus = MemoryBus::new(HardwareMode::CgbCompatibility, test_cart());
        assert_eq!(bus.read(0xFF68), 0xFF);
        bus.set_boot_rom(vec![0; 0x900]).unwrap();
        assert!(bus.ppu_color_features_enabled());
        assert_eq!(bus.read(0xFF4F), 0xFE);
        bus.write(0xFF4F, 1);
        assert_eq!(bus.read(0xFF4F), 0xFF);
        bus.write(0xFF68, 0x80);
        bus.write(0xFF69, 0x1F);
        bus.write(0xFF69, 0x00);
        assert_eq!(bus.ppu_palette_color(false, 0, 0), 0xFFFF0000);
        bus.write(0xFF50, 1);
        assert!(!bus.ppu_color_features_enabled());
        assert_eq!(bus.read(0xFF68), 0xFF);
        assert_eq!(bus.read(0xFF4F), 0xFF);
        bus.write(0xFF68, 0x80);
        bus.write(0xFF69, 0x00);
        assert_eq!(bus.ppu_palette_color(false, 0, 0), 0xFFFF0000);
    }

    #[test] fn boot_rom_mapping_resets_post_boot_interrupt_flags() {
        let mut bus=MemoryBus::new(HardwareMode::Dmg,test_cart());
        assert_eq!(bus.read(0xFF0F),0xE1);
        bus.set_boot_rom(vec![0;0x100]).unwrap();
        assert_eq!(bus.read(0xFF0F),0xE0);
        assert_eq!(bus.read(0x0000),0);
    }
    #[test]
    fn cgb_revision_unused_registers_remain_visible_in_monochrome_compatibility() {
        let mut compat = MemoryBus::new(HardwareMode::CgbCompatibility, test_cart());
        assert_eq!(compat.read(0xFF72), 0);
        assert_eq!(compat.read(0xFF73), 0);
        assert_eq!(compat.read(0xFF75), 0);
        compat.write(0xFF72, 0x12);
        compat.write(0xFF73, 0x34);
        compat.write(0xFF75, 0x05);
        assert_eq!(compat.read(0xFF72), 0x12);
        assert_eq!(compat.read(0xFF73), 0x34);
        assert_eq!(compat.read(0xFF75), 0x05);

        let dmg = MemoryBus::new(HardwareMode::Dmg, test_cart());
        assert_eq!(dmg.read(0xFF72), 0xFF);
    }

    #[test] fn post_boot_timer_phase_matches_dmg_and_cgb_models() {
        let dmg=MemoryBus::new(HardwareMode::Dmg,test_cart());
        let cgb=MemoryBus::new(HardwareMode::Cgb,test_cart());
        let compat=MemoryBus::new(HardwareMode::CgbCompatibility,test_cart());
        assert_eq!(dmg.read(0xFF04),0xAB);
        assert_eq!(cgb.read(0xFF04),0x1E);
        assert_eq!(compat.read(0xFF04),0x26);
        assert_eq!(dmg.read(0xFF0F),0xE1);assert_eq!(dmg.read(0xFF00),0xCF);
        assert_eq!(cgb.read(0xFF00),0xFF);
        assert_eq!(compat.read(0xFF00),0xFF);
        assert_eq!(compat.read(0xFF48),0x00);
        assert_eq!(compat.read(0xFF49),0x00);
        let gba_dmg=MemoryBus::new(HardwareMode::GbaCompatibilityDmg,test_cart());
        let gba_cgb=MemoryBus::new(HardwareMode::GbaCompatibilityCgb,test_cart());
        assert_eq!(gba_dmg.read(0xFF04),0x26);
        assert_eq!(gba_cgb.read(0xFF04),0x1E);
        assert_eq!(gba_dmg.read(0xFF00),0xFF);
    }
    #[test] fn post_boot_apu_is_powered_and_exposes_documented_status() {
        let dmg=MemoryBus::new(HardwareMode::Dmg,test_cart());
        let cgb=MemoryBus::new(HardwareMode::Cgb,test_cart());
        assert_eq!(dmg.read(0xFF26),0xF1);
        assert_eq!(cgb.read(0xFF26),0xF1);
        assert_eq!(dmg.read(0xFF24),0x77);
        assert_eq!(dmg.read(0xFF25),0xF3);
    }
    #[test] fn unusable_memory_reads_as_ff() {
        let bus = MemoryBus::new(HardwareMode::Dmg, test_cart());
        assert_eq!(bus.read(0xFEA0), 0xFF); assert_eq!(bus.read(0xFEFF), 0xFF);
    }
    #[test] fn cgb_vram_banks_are_independent() {
        let mut bus = MemoryBus::new(HardwareMode::Cgb, test_cart());
        bus.write(0xFF4F, 0); bus.write(0x8000, 0x12);
        bus.write(0xFF4F, 1); bus.write(0x8000, 0x34);
        assert_eq!(bus.read(0x8000), 0x34);
        bus.write(0xFF4F, 0); assert_eq!(bus.read(0x8000), 0x12);
    }
    #[test] fn cgb_wram_banks_are_independent_and_bank_zero_aliases_one() {
        let mut bus = MemoryBus::new(HardwareMode::Cgb, test_cart());
        bus.write(0xFF70, 1); bus.write(0xD000, 0x11);
        bus.write(0xFF70, 2); bus.write(0xD000, 0x22);
        bus.write(0xFF70, 3); bus.write(0xD000, 0x33);
        assert_eq!(bus.read(0xD000), 0x33);
        bus.write(0xFF70, 0); assert_eq!(bus.read(0xD000), 0x11);
    }

    #[test]
    fn gba_legacy_wram_aliases_low_bytes_of_ewram_halfwords_across_all_banks() {
        let mut ewram = vec![0xEE; 0x40000].into_boxed_slice();
        let iwram = vec![0; 0x8000].into_boxed_slice();
        let base = 0x10000;
        ewram[base] = 0x11;
        ewram[base + 1] = 0xA1; // upper byte is not visible to CGB WRAM
        ewram[base + 0x2000] = 0x22; // bank 1
        ewram[base + 0xE000] = 0x77; // bank 7
        let mut bus = MemoryBus::new_with_gba_legacy_ram(
            HardwareMode::GbaCompatibilityCgb, test_cart(), ewram, iwram,
        ).unwrap();

        assert_eq!(bus.read(0xC000), 0x11);
        assert_eq!(bus.read(0xD000), 0x22);
        bus.write(0xFF70, 7);
        assert_eq!(bus.read(0xD000), 0x77);
        bus.write(0xD001, 0x5A);
        assert_eq!(bus.gba_legacy_ram.as_ref().unwrap().ewram[0x1E002], 0x5A);
        assert_eq!(bus.gba_legacy_ram.as_ref().unwrap().ewram[0x1E003], 0xEE);
    }

    #[test]
    fn gba_legacy_vram_aliases_all_four_iwram_lanes_and_both_pages() {
        let ewram = vec![0; 0x40000].into_boxed_slice();
        let mut iwram = vec![0xCC; 0x8000].into_boxed_slice();
        iwram[0..4].copy_from_slice(&[0x10, 0x20, 0x30, 0x40]);
        let mut bus = MemoryBus::new_with_gba_legacy_ram(
            HardwareMode::GbaCompatibilityCgb, test_cart(), ewram, iwram,
        ).unwrap();

        bus.write(0xFF4F, 0); assert_eq!(bus.read(0x8000), 0x10); assert_eq!(bus.read(0x9000), 0x20);
        bus.write(0xFF4F, 1); assert_eq!(bus.read(0x8000), 0x30); assert_eq!(bus.read(0x9000), 0x40);

        bus.write(0xFF4F, 0); bus.write(0x8000, 0xA0);
        bus.write(0x9000, 0xB0);
        bus.write(0xFF4F, 1); bus.write(0x8000, 0xC0);
        bus.write(0x9000, 0xD0);
        let ram = bus.gba_legacy_ram.as_ref().unwrap();
        assert_eq!(&ram.iwram[0..4], &[0xA0, 0xB0, 0xC0, 0xD0]);
        assert_eq!(bus.ppu_read_vram(1, 0x8000), 0xC0);
        assert_eq!(bus.ppu_read_vram(1, 0x9000), 0xD0);
    }

    #[test]
    fn gba_legacy_ram_requires_exact_physical_allocation_sizes() {
        let error = MemoryBus::new_with_gba_legacy_ram(
            HardwareMode::GbaCompatibilityCgb,
            test_cart(),
            vec![0; 0x3FFFF].into_boxed_slice(),
            vec![0; 0x8000].into_boxed_slice(),
        ).unwrap_err();
        assert!(matches!(error, crate::CartridgeError::InvalidGbaLegacyRamSize { .. }));
    }
}
