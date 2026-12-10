//! Coordinated GB/CGB machine: SM83, memory bus, timer, cartridge RTC and PPU.
use serde::{Deserialize, Serialize};
use crate::{Cartridge, CartridgeError, CpuBus, CpuFault, CpuMicroState, CpuMicroStepKind, CpuMicroStepOutcome, HardwareMode, JoypadButton, MemoryBus, ModelSelection, Ppu, Sm83};
use crate::ppu::{PpuSaveStateV4,PpuSaveStateV5,PpuSaveStateV6,PpuSaveStateV8};

/// Clock-domain work performed by one CPU execution step (instruction or micro-operation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockAdvance {
    /// CPU T-cycles actually clocked into the timer, serial and DMA domains.
    /// Zero on STOP polling steps after the instruction has entered the stopped state.
    /// The STOP instruction's own fetch cycle is still clocked.
    pub cpu_t_cycles:u16,
    /// CGB PPU/APU/cartridge master-clock dots advanced by this step.
    pub cgb_dots:u32,
    /// AGB master-clock cycles represented by this step, when running after a
    /// validated GBA compatibility handoff (four AGB cycles per CGB dot).
    pub agb_master_cycles_elapsed:Option<u32>,
    /// Absolute AGB master-clock position after this step, if this is a GBA handoff.
    pub agb_master_cycles:Option<u64>,
    /// Speed domain used to convert this step's CPU T-cycles into CGB dots.
    /// A STOP speed-switch instruction reports the speed active before the switch.
    pub double_speed_during_step:bool,
    /// True when the SM83 oscillator is stopped at the end of the step.
    pub oscillator_stopped:bool,
}

/// Interrupt-line state at the end of one CPU/device step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptSnapshot {
    /// Interrupt requests currently latched in IF (bits 0..4).
    pub requested:u8,
    /// Interrupt sources enabled in IE (bits 0..4).
    pub enabled:u8,
    /// Requested and enabled sources visible to the CPU.
    pub pending:u8,
    /// IF bits that transitioned from clear to set during this step.
    pub raised:u8,
    /// IF bits that transitioned from set to clear during this step.
    pub cleared:u8,
}

/// Ordered device-dispatch phases for one CPU scheduling slice.
///
/// Device clocks are dispatched at each T-cycle boundary. CPU memory samples
/// occur in the T3 bus phase; same-edge electrical priority is still simplified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerPhase {
    CpuExecution,
    CpuClockDevices,
    Video,
    Audio,
    Cartridge,
    InterruptArbitration,
}

/// Fixed-size execution trace; no heap allocation on the emulation hot path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerTrace {
    pub phases: [SchedulerPhase; 6],
    pub len: u8,
}

impl SchedulerTrace {
    const CPU_STEP: Self = Self {
        phases: [
            SchedulerPhase::CpuExecution,
            SchedulerPhase::CpuClockDevices,
            SchedulerPhase::Video,
            SchedulerPhase::Audio,
            SchedulerPhase::Cartridge,
            SchedulerPhase::InterruptArbitration,
        ],
        len: 6,
    };
}

/// One ordered bus-visible operation performed during an SM83 instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuBusOperation {
    Read { address: u16, value: u8 },
    Write { address: u16, value: u8 },
    InterruptAcknowledge { bit: u8 },
    Stop { speed_switched: bool },
}

/// Fixed-capacity, allocation-free bus trace.
///
/// `GameBoy::step_micro_op` returns operations from one machine-cycle slice;
/// `GameBoy::step` merges them into one instruction trace. Use `timed_iter`
/// to retrieve each operation's 1-based T-cycle sample offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuBusTrace {
    pub operations: [Option<CpuBusOperation>; 16],
    /// 1-based T-cycle offsets paired with `operations`.
    pub t_cycle_offsets: [u16; 16],
    pub len: u8,
    pub overflowed: bool,
}

impl Default for CpuBusTrace {
    fn default() -> Self {
        Self { operations: [None; 16], t_cycle_offsets: [0; 16], len: 0, overflowed: false }
    }
}

impl CpuBusTrace {
    fn push(&mut self, operation: CpuBusOperation, t_cycle: u16) {
        let index = usize::from(self.len);
        if let Some(slot) = self.operations.get_mut(index) {
            *slot = Some(operation);
            self.t_cycle_offsets[index] = t_cycle;
            self.len += 1;
        } else {
            self.overflowed = true;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = CpuBusOperation> + '_ {
        self.operations[..usize::from(self.len)].iter().filter_map(|entry| *entry)
    }

    /// Iterate over bus operations paired with their 1-based T-cycle sample offset.
    pub fn timed_iter(&self) -> impl Iterator<Item = (u16, CpuBusOperation)> + '_ {
        self.operations[..usize::from(self.len)]
            .iter()
            .zip(self.t_cycle_offsets[..usize::from(self.len)].iter())
            .filter_map(|(operation, offset)| (*operation).map(|operation| (*offset, operation)))
    }
}

/// CPU bus that runs device clocks live and samples memory in the T3 bus phase.
///
/// The SM83 microcode requests one four-T-cycle machine cycle at a time. A
/// memory access advances to T3, performs the access, and lets the trailing
/// `tick(4)` finish the remaining two T-cycles. Multiple accesses in a single
/// machine cycle (the STOP padding fetch) share that T3 sample phase.
#[derive(Debug)]
struct LiveClockBus<'a> {
    inner: &'a mut MemoryBus,
    ppu: &'a mut Ppu,
    elapsed_t_cycles: u32,
    elapsed_dots: u32,
    double_speed: bool,
    double_speed_dot_phase: bool,
    cycle_progress: u8,
    frame_ready: bool,
    trace: CpuBusTrace,
}

impl<'a> LiveClockBus<'a> {
    fn new(inner: &'a mut MemoryBus, ppu: &'a mut Ppu, double_speed: bool) -> Self {
        Self {
            inner, ppu, elapsed_t_cycles: 0, elapsed_dots: 0, double_speed,
            double_speed_dot_phase: false, cycle_progress: 0, frame_ready: false,
            trace: CpuBusTrace::default(),
        }
    }

    fn advance_t_cycles(&mut self, count: u32) {
        for _ in 0..count {
            self.elapsed_t_cycles = self.elapsed_t_cycles.saturating_add(1);
            let advance_dot = if self.double_speed {
                self.double_speed_dot_phase = !self.double_speed_dot_phase;
                !self.double_speed_dot_phase
            } else {
                true
            };
            if advance_dot {
                self.elapsed_dots = self.elapsed_dots.saturating_add(1);
            }
            self.frame_ready |= MachineScheduler::advance_t_cycle(
                self.inner, self.ppu, advance_dot,
            );
        }
    }

    fn prepare_bus_sample(&mut self) {
        if self.cycle_progress == 0 {
            // T1 and T2 precede the T3 memory sample. The access occurs before
            // the T3 edge is dispatched, making boundary ordering explicit.
            self.advance_t_cycles(2);
            self.cycle_progress = 2;
        }
    }

    fn sample_offset(&self) -> u16 {
        self.elapsed_t_cycles.saturating_add(1).min(u32::from(u16::MAX)) as u16
    }

    fn into_parts(self) -> (u32, u32, bool, CpuBusTrace) {
        (self.elapsed_t_cycles, self.elapsed_dots, self.frame_ready, self.trace)
    }
}

impl CpuBus for LiveClockBus<'_> {
    fn read8(&mut self, address: u16) -> u8 {
        self.prepare_bus_sample();
        let value = self.inner.cpu_read(address);
        self.trace.push(CpuBusOperation::Read { address, value }, self.sample_offset());
        value
    }

    fn write8(&mut self, address: u16, value: u8) {
        self.prepare_bus_sample();
        self.trace.push(CpuBusOperation::Write { address, value }, self.sample_offset());
        self.inner.cpu_write(address, value);
    }

    fn tick(&mut self, t_cycles: u32) {
        let already_advanced = u32::from(self.cycle_progress).min(t_cycles);
        self.advance_t_cycles(t_cycles.saturating_sub(already_advanced));
        self.cycle_progress = 0;
    }

    fn pending_interrupts(&mut self) -> u8 { self.inner.cpu_pending_interrupts() }

    fn acknowledge_interrupt(&mut self, bit: u8) {
        self.trace.push(
            CpuBusOperation::InterruptAcknowledge { bit },
            self.sample_offset(),
        );
        self.inner.acknowledge_interrupt(bit);
    }

    fn stop(&mut self) -> bool {
        let speed_switched = self.inner.handle_stop();
        self.trace.push(
            CpuBusOperation::Stop { speed_switched },
            self.elapsed_t_cycles.min(u32::from(u16::MAX)) as u16,
        );
        speed_switched
    }

    fn stalled(&self) -> bool { self.inner.cpu_stalled() }
}

/// One deterministic T-cycle dispatch point for all clocked devices.
#[derive(Debug, Default, Clone, Copy)]
struct MachineScheduler;

impl MachineScheduler {
    fn advance_t_cycle(bus: &mut MemoryBus, ppu: &mut Ppu, advance_dot: bool) -> bool {
        // CPU-clocked devices and dot-clocked devices contribute requests to
        // one mask. IF is updated once, after every device on this edge ran.
        let mut interrupt_requests = bus.tick_devices(1);
        let frame_ready = if advance_dot {
            // HDMA owns the VRAM write slot at the leading edge of this dot.
            // The PPU then observes the committed byte if it samples VRAM on
            // the same edge (notably when entering HBlank and rendering here).
            // A newly scheduled HBlank block starts on the following LCD dot.
            bus.tick_hdma_dot();
            let frame_ready = ppu.tick_with_interrupts(bus, 1, &mut interrupt_requests);
            // The PPU samples the current dot before the OAM DMA write is
            // committed at its trailing edge.
            bus.tick_oam_dma_t_cycle();
            bus.tick_apu(1);
            bus.cartridge_mut().advance_cycles(1);
            frame_ready
        } else {
            bus.tick_oam_dma_t_cycle();
            false
        };
        // Same-edge policy: device-generated requests are OR-latched last.
        // Thus a request on this edge wins over a CPU IF clear/ack sampled
        // immediately before the edge; simultaneous sources cannot erase one another.
        bus.commit_interrupt_requests(interrupt_requests);
        frame_ready
    }

    /// Bulk helper retained for deterministic scheduler tests. Production CPU
    /// execution uses LiveClockBus and calls advance_t_cycle at each T-cycle.
    #[cfg(test)]
    fn advance_devices(
        bus: &mut MemoryBus,
        ppu: &mut Ppu,
        cpu_t_cycles: u32,
        cgb_dots: u32,
    ) -> (bool, SchedulerTrace) {
        if cpu_t_cycles == 0 {
            debug_assert_eq!(cgb_dots, 0, "dot clocks cannot advance while the CPU oscillator is stopped");
            return (false, SchedulerTrace::CPU_STEP);
        }
        debug_assert!(
            cgb_dots == cpu_t_cycles || cgb_dots.saturating_mul(2) == cpu_t_cycles,
            "unsupported CPU T-cycle to CGB-dot ratio"
        );

        let mut frame_ready = false;
        let mut dots_advanced = 0u32;
        for elapsed_t_cycles in 1..=cpu_t_cycles {
            let target_dots = ((u64::from(elapsed_t_cycles) * u64::from(cgb_dots))
                / u64::from(cpu_t_cycles)) as u32;
            let advance_dot = dots_advanced < target_dots;
            if advance_dot { dots_advanced += 1; }
            frame_ready |= Self::advance_t_cycle(bus, ppu, advance_dot);
        }
        debug_assert_eq!(dots_advanced, cgb_dots);
        (frame_ready, SchedulerTrace::CPU_STEP)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepOutcome {
    /// SM83 machine cycles (one machine cycle is four CPU T-cycles).
    pub machine_cycles:u8,
    /// True when the PPU entered VBlank and completed a visible frame.
    pub frame_ready:bool,
    /// Explicit clock-domain accounting for the step.
    pub clock:ClockAdvance,
    /// Interrupt lines observed across the CPU and device work for this step.
    pub interrupts:InterruptSnapshot,
    /// Cumulative machine timeline after this step.
    pub timeline: MachineTimeline,
    /// Device dispatch order applied after each machine-cycle slice.
    pub scheduler: SchedulerTrace,
    /// Ordered CPU bus operations with T-cycle sample offsets.
    pub bus: CpuBusTrace,
}

/// One CPU micro-operation plus the corresponding machine-wide clock dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachineMicroStepOutcome {
    pub cpu: CpuMicroStepOutcome,
    pub machine: StepOutcome,
}

/// Monotonic emulated-time counters owned by the machine scheduler.
///
/// CPU T-cycles and CGB dots are deliberately separate domains: in CGB double
/// speed, one CPU T-cycle is half a PPU dot. Counters saturate rather than wrap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineTimeline {
    /// CPU T-cycles actually clocked since this machine instance started.
    pub cpu_t_cycles: u64,
    /// CGB LCD/APU/cartridge dots elapsed since this machine instance started.
    pub cgb_dots: u64,
    /// Number of completed CPU/device scheduler steps, including zero-clock STOP polls.
    pub steps: u64,
    /// Number of VBlank frame boundaries observed by the machine scheduler.
    pub frames_completed: u64,
}

/// Errors while encoding or restoring a complete emulator save state.
#[derive(Debug,Clone,PartialEq,Eq)]
pub enum SaveStateError { InvalidHeader, UnsupportedVersion(u16), TooLarge, Codec(String), WrongRom, WrongHardwareMode }
impl core::fmt::Display for SaveStateError {
    fn fmt(&self,f:&mut core::fmt::Formatter<'_>)->core::fmt::Result {
        match self {
            Self::InvalidHeader=>write!(f,"invalid Game Boy save-state header or length"),
            Self::UnsupportedVersion(v)=>write!(f,"unsupported Game Boy save-state version {v}"),
            Self::TooLarge=>write!(f,"Game Boy save state exceeds the size limit"),
            Self::Codec(message)=>write!(f,"save-state codec error: {message}"),
            Self::WrongRom=>write!(f,"save state belongs to a different ROM"),
            Self::WrongHardwareMode=>write!(f,"save state belongs to a different hardware mode"),
        }
    }
}
impl std::error::Error for SaveStateError {}

const SAVE_STATE_MAGIC:&[u8;8]=b"PGGBSTAT";
const SAVE_STATE_VERSION:u16=10;
const MAX_SAVE_STATE_BYTES:usize=64*1024*1024;
/// Provenance captured by the AGB core when its BIOS requested CGB legacy mode.
/// This records the validated request; it does not claim cycle-accurate bus switching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GbaLegacyHandoffMetadata {
    pub arm7_pc: u32,
    pub arm7_next_pc: u32,
    pub cartridge_detected: bool,
    pub cgb_mode_requested: bool,
    pub stop_keyinput: u16,
    /// AGB master-clock epoch captured when the BIOS entered STOP.
    pub gba_master_cycles_at_handoff: u64,
}

/// Version-one payload layout retained for backwards-compatible save-state loading.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameBoySaveStateV1 {
    mode: HardwareMode,
    cpu: Sm83,
    bus: MemoryBus,
    ppu: PpuSaveStateV4,
}

/// Version-two payload layout, before elapsed CGB dots were serialized.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameBoySaveStateV2 {
    mode: HardwareMode,
    cpu: Sm83,
    bus: MemoryBus,
    ppu: PpuSaveStateV4,
    gba_legacy_handoff: Option<GbaLegacyHandoffMetadata>,
}


/// Version-three payload layout, before cumulative scheduler counters were serialized.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameBoySaveStateV3 {
    mode: HardwareMode,
    cpu: Sm83,
    bus: MemoryBus,
    ppu: PpuSaveStateV4,
    gba_legacy_handoff: Option<GbaLegacyHandoffMetadata>,
    gba_legacy_elapsed_dots: u64,
}

/// Version-four payload layout, before the PPU retained mode-2 OAM samples.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameBoySaveStateV4 {
    mode: HardwareMode,
    cpu: Sm83,
    bus: MemoryBus,
    ppu: PpuSaveStateV4,
    gba_legacy_handoff: Option<GbaLegacyHandoffMetadata>,
    gba_legacy_elapsed_dots: u64,
    timeline: MachineTimeline,
}

/// Version-six payload layout, before the dot-stepped BG fetcher/FIFO was added.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameBoySaveStateV6 {
    mode: HardwareMode,
    cpu: Sm83,
    bus: MemoryBus,
    ppu: PpuSaveStateV5,
    gba_legacy_handoff: Option<GbaLegacyHandoffMetadata>,
    gba_legacy_elapsed_dots: u64,
    timeline: MachineTimeline,
}

/// Version-seven payload layout, before dot-scheduled object fetching was added.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameBoySaveStateV7 {
    mode: HardwareMode,
    cpu: Sm83,
    bus: MemoryBus,
    ppu: PpuSaveStateV6,
    gba_legacy_handoff: Option<GbaLegacyHandoffMetadata>,
    gba_legacy_elapsed_dots: u64,
    timeline: MachineTimeline,
}

/// Version-eight payload layout, before OBJ pixels became a shifting FIFO.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GameBoySaveStateV8 {
    mode: HardwareMode,
    cpu: Sm83,
    bus: MemoryBus,
    ppu: PpuSaveStateV8,
    gba_legacy_handoff: Option<GbaLegacyHandoffMetadata>,
    gba_legacy_elapsed_dots: u64,
    timeline: MachineTimeline,
}

/// One shared machine implementation for original DMG and CGB hardware.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameBoy {
    mode:HardwareMode,
    cpu:Sm83,
    bus:MemoryBus,
    ppu:Ppu,
    #[serde(default)]
    gba_legacy_handoff: Option<GbaLegacyHandoffMetadata>,
    /// CGB PPU dots elapsed since the AGB STOP boundary.
    /// One CGB dot corresponds to four AGB master-clock cycles.
    #[serde(default)]
    gba_legacy_elapsed_dots: u64,
    /// Cumulative scheduler timeline, persisted independently of the handoff epoch.
    #[serde(default)]
    timeline: MachineTimeline,
}
impl GameBoy {
    pub fn from_rom(rom:Vec<u8>,selection:ModelSelection)->Result<Self,CartridgeError> {
        let cartridge=Cartridge::from_bytes(rom)?;
        Self::from_cartridge(cartridge,selection)
    }
    /// Construct a machine with a user-supplied boot ROM.
    ///
    /// DMG mode requires a 256-byte boot image. CGB hardware modes, including
    /// GBA legacy compatibility, require the 2304-byte CGB boot image. In GBA
    /// compatibility mode this executes a supplied CGB-compatible image; it
    /// is not a dump or a cycle-accurate substitute for the GBA's internal BIOS.
    pub fn from_rom_with_boot_rom(rom:Vec<u8>,selection:ModelSelection,boot_rom:Vec<u8>)->Result<Self,CartridgeError> {
        let cartridge=Cartridge::from_bytes(rom)?;
        Self::from_cartridge_with_boot_rom(cartridge,selection,boot_rom)
    }
    /// Attach an already-parsed cartridge and start its supplied boot ROM.
    /// This preserves the parsed mapper and battery-RAM state across host handoff.
    pub fn from_cartridge_with_boot_rom(
        cartridge:Cartridge,
        selection:ModelSelection,
        boot_rom:Vec<u8>,
    )->Result<Self,CartridgeError> {
        let mut machine=Self::from_cartridge(cartridge,selection)?;
        machine.start_boot_rom(boot_rom)?;
        Ok(machine)
    }
    /// Attach the physical GBA RAM allocations after the AGB BIOS has stopped.
    /// The GB memory decoder then aliases CGB WRAM/VRAM directly onto these boxes.
    pub fn from_cartridge_with_gba_legacy_ram(
        cartridge:Cartridge,
        selection:ModelSelection,
        ewram:Box<[u8]>,
        iwram:Box<[u8]>,
    )->Result<Self,CartridgeError> {
        Self::from_cartridge_inner(cartridge,selection,Some((ewram,iwram)))
    }
    /// Attach transferred GBA RAM and retain the validated BIOS request provenance.
    pub fn from_cartridge_with_gba_legacy_handoff(
        cartridge: Cartridge,
        selection: ModelSelection,
        ewram: Box<[u8]>,
        iwram: Box<[u8]>,
        metadata: GbaLegacyHandoffMetadata,
    ) -> Result<Self, CartridgeError> {
        let mut machine = Self::from_cartridge_with_gba_legacy_ram(cartridge, selection, ewram, iwram)?;
        machine.gba_legacy_handoff = Some(metadata);
        if !machine.is_valid() {
            return Err(CartridgeError::InvalidGbaLegacyHandoffMetadata);
        }
        Ok(machine)
    }

    /// Same handoff constructor, with an explicit CGB boot image for testing/debugging.
    pub fn from_cartridge_with_gba_legacy_handoff_and_boot_rom(
        cartridge: Cartridge,
        selection: ModelSelection,
        ewram: Box<[u8]>,
        iwram: Box<[u8]>,
        metadata: GbaLegacyHandoffMetadata,
        boot_rom: Vec<u8>,
    ) -> Result<Self, CartridgeError> {
        let mut machine = Self::from_cartridge_with_gba_legacy_handoff(
            cartridge, selection, ewram, iwram, metadata,
        )?;
        machine.start_boot_rom(boot_rom)?;
        if !machine.is_valid() {
            return Err(CartridgeError::InvalidGbaLegacyHandoffMetadata);
        }
        Ok(machine)
    }

    /// Same as the legacy RAM constructor, but starts a caller-supplied CGB boot image.
    pub fn from_cartridge_with_gba_legacy_ram_and_boot_rom(
        cartridge:Cartridge,
        selection:ModelSelection,
        ewram:Box<[u8]>,
        iwram:Box<[u8]>,
        boot_rom:Vec<u8>,
    )->Result<Self,CartridgeError> {
        let mut machine=Self::from_cartridge_with_gba_legacy_ram(cartridge,selection,ewram,iwram)?;
        machine.start_boot_rom(boot_rom)?;
        Ok(machine)
    }
    fn start_boot_rom(&mut self,boot_rom:Vec<u8>)->Result<(),CartridgeError>{
        self.bus.set_boot_rom(boot_rom)?;
        self.ppu.reset_for_boot();
        self.cpu=Sm83::with_boot_rom();
        Ok(())
    }
    pub fn from_cartridge(cartridge:Cartridge,selection:ModelSelection)->Result<Self,CartridgeError> {
        Self::from_cartridge_inner(cartridge,selection,None)
    }
    fn from_cartridge_inner(
        cartridge:Cartridge,
        selection:ModelSelection,
        legacy_ram:Option<(Box<[u8]>,Box<[u8]>)>,
    )->Result<Self,CartridgeError>{
        if selection==ModelSelection::Dmg && cartridge.header.cgb_flag==0xC0 {
            return Err(CartridgeError::CgbHardwareRequired);
        }
        if selection==ModelSelection::CgbCompatibility && cartridge.header.cgb_flag==0xC0 {
            return Err(CartridgeError::CgbCompatibilityUnsupported);
        }
        let mode=selection.resolve(cartridge.header.cgb_flag);
        let mut bus=match legacy_ram {
            Some((ewram,iwram))=>MemoryBus::new_with_gba_legacy_ram(mode,cartridge,ewram,iwram)?,
            None=>MemoryBus::new(mode,cartridge),
        };
        let ppu=Ppu::post_boot(mode,&mut bus);
        Ok(Self { mode,cpu:Sm83::new_for_mode(mode),bus,ppu,gba_legacy_handoff:None,gba_legacy_elapsed_dots:0,timeline:MachineTimeline::default() })
    }
    #[inline] pub fn mode(&self)->HardwareMode {self.mode}
    #[inline] pub fn is_gba_compatibility(&self)->bool {self.mode.is_gba_compatibility()}
    /// BIOS request provenance, present only for the explicit GBA handoff path.
    #[inline] pub fn gba_legacy_handoff(&self)->Option<GbaLegacyHandoffMetadata> {self.gba_legacy_handoff}
    /// Number of CGB master-clock dots elapsed since the validated AGB STOP boundary.
    #[inline] pub fn gba_legacy_elapsed_dots(&self)->u64 {self.gba_legacy_elapsed_dots}
    /// Cumulative scheduler clock and frame counters.
    #[inline] pub fn timeline(&self) -> MachineTimeline { self.timeline }
    /// AGB-domain master-clock position corresponding to the current CGB execution point.
    /// CGB PPU dots run at 1/4 of the AGB master-clock frequency. GBA compatibility mode does not expose the native CGB KEY1 speed switch.
    #[inline] pub fn gba_master_cycles(&self)->Option<u64> {
        self.gba_legacy_handoff.map(|handoff| handoff.gba_master_cycles_at_handoff
            .saturating_add(self.gba_legacy_elapsed_dots.saturating_mul(4)))
    }
    /// Logical host surface size for the selected console display.
    /// The framebuffer itself remains 160×144; GBA legacy mode centers it
    /// using GBA_LEGACY_VIEWPORT_X/Y inside the returned 240×160 surface.
    #[inline] pub fn display_dimensions(&self)->(usize,usize) {
        if self.is_gba_compatibility() {(240,160)} else {(crate::SCREEN_WIDTH,crate::SCREEN_HEIGHT)}
    }
    #[inline] pub fn cpu(&self)->&Sm83 {&self.cpu}
    #[inline] pub fn cpu_mut(&mut self)->&mut Sm83 {&mut self.cpu}
    #[inline] pub fn bus(&self)->&MemoryBus {&self.bus}
    #[inline] pub fn bus_mut(&mut self)->&mut MemoryBus {&mut self.bus}
    #[inline] pub fn ppu(&self)->&Ppu {&self.ppu}
    #[inline] pub fn framebuffer(&self)->&[u32] {self.ppu.framebuffer()}

    /// Execute one complete CPU instruction, advancing devices on every
    /// T-cycle and sampling CPU memory accesses in the T3 bus phase.
    ///
    /// HALT idle and STOP polling still return after one scheduler slice. DMA
    /// stalls encountered inside an instruction are serviced without losing
    /// the in-flight CPU micro-operation cursor.
    pub fn step(&mut self) -> Result<StepOutcome, CpuFault> {
        let requested_before = self.bus.interrupt_flags() & 0x1F;
        let mut state = CpuMicroState::default();
        let mut machine_cycles = 0u8;
        let mut cpu_t_cycles = 0u16;
        let mut dots = 0u32;
        let mut double_speed_during_step = self.bus.double_speed();
        let mut oscillator_stopped = self.cpu.is_stopped();
        let mut frame_ready = false;
        let mut raised = 0u8;
        let mut cleared = 0u8;
        let mut bus_trace = CpuBusTrace::default();

        loop {
            let outcome = self.step_micro_op(&mut state)?;
            if machine_cycles == 0 {
                double_speed_during_step = outcome.machine.clock.double_speed_during_step;
            }
            machine_cycles = machine_cycles.saturating_add(outcome.cpu.machine_cycles);
            cpu_t_cycles = cpu_t_cycles.saturating_add(outcome.machine.clock.cpu_t_cycles);
            dots = dots.saturating_add(outcome.machine.clock.cgb_dots);
            frame_ready |= outcome.machine.frame_ready;
            raised |= outcome.machine.interrupts.raised;
            cleared |= outcome.machine.interrupts.cleared;
            oscillator_stopped = outcome.machine.clock.oscillator_stopped;
            let trace_offset = cpu_t_cycles.saturating_sub(u16::from(outcome.machine.clock.cpu_t_cycles));
            for (offset, operation) in outcome.machine.bus.timed_iter() {
                bus_trace.push(operation, offset.saturating_add(trace_offset));
            }
            bus_trace.overflowed |= outcome.machine.bus.overflowed;

            match outcome.cpu.kind {
                CpuMicroStepKind::InstructionRetired
                | CpuMicroStepKind::AtomicFallback
                | CpuMicroStepKind::Stopped => break,
                // HALT idle is a scheduler cycle, not an instruction in flight.
                CpuMicroStepKind::MicroOperation if self.cpu.is_halted() => break,
                // Preserve the cursor while DMA stalls the CPU between bus phases.
                CpuMicroStepKind::MicroOperation | CpuMicroStepKind::Stalled => {}
            }
        }

        let requested = self.bus.interrupt_flags() & 0x1F;
        let enabled = self.bus.interrupt_enable() & 0x1F;
        let clock = ClockAdvance {
            cpu_t_cycles,
            cgb_dots: dots,
            agb_master_cycles_elapsed: self.gba_legacy_handoff.map(|_| dots.saturating_mul(4)),
            agb_master_cycles: self.gba_master_cycles(),
            double_speed_during_step,
            oscillator_stopped,
        };
        let interrupts = InterruptSnapshot {
            requested,
            enabled,
            pending: self.bus.cpu_pending_interrupts() & 0x1F,
            raised,
            cleared,
        };
        Ok(StepOutcome {
            machine_cycles,
            frame_ready,
            clock,
            interrupts,
            timeline: self.timeline,
            scheduler: SchedulerTrace::CPU_STEP,
            bus: bus_trace,
        })
    }

    /// Execute one resumable CPU micro-operation against the live T-cycle scheduler.
    ///
    /// The caller owns and must serialize CpuMicroState alongside save states.
    /// Each memory access is sampled in T3; device clocks advance while the
    /// micro-operation runs, rather than being dispatched after it returns.
    pub fn step_micro_op(
        &mut self,
        state: &mut CpuMicroState,
    ) -> Result<MachineMicroStepOutcome, CpuFault> {
        let double_speed_during_step = self.bus.double_speed();
        let requested_before = self.bus.interrupt_flags() & 0x1F;
        let (cpu_result, elapsed_t_cycles, dots, frame_ready, bus_trace) = {
            let mut cpu_bus = LiveClockBus::new(
                &mut self.bus, &mut self.ppu, double_speed_during_step,
            );
            let outcome = self.cpu.step_micro_op(&mut cpu_bus, state);
            // Illegal opcodes are rejected after their opcode fetch. Complete
            // that in-flight machine cycle so live device clocks and timeline
            // accounting cannot be left halfway through T3.
            if outcome.is_err() && cpu_bus.cycle_progress != 0 {
                cpu_bus.tick(4);
            }
            let (elapsed, dots, frame_ready, trace) = cpu_bus.into_parts();
            (outcome, elapsed, dots, frame_ready, trace)
        };
        let oscillator_stopped = self.cpu.is_stopped();
        let cpu_t_cycles = elapsed_t_cycles.min(u32::from(u16::MAX)) as u16;
        let scheduler = SchedulerTrace::CPU_STEP;
        if self.gba_legacy_handoff.is_some() {
            self.gba_legacy_elapsed_dots =
                self.gba_legacy_elapsed_dots.saturating_add(u64::from(dots));
        }
        self.timeline.cpu_t_cycles = self.timeline.cpu_t_cycles.saturating_add(u64::from(cpu_t_cycles));
        self.timeline.cgb_dots = self.timeline.cgb_dots.saturating_add(u64::from(dots));
        self.timeline.steps = self.timeline.steps.saturating_add(1);
        if frame_ready { self.timeline.frames_completed = self.timeline.frames_completed.saturating_add(1); }

        let requested = self.bus.interrupt_flags() & 0x1F;
        let enabled = self.bus.interrupt_enable() & 0x1F;
        let interrupts = InterruptSnapshot {
            requested, enabled, pending: self.bus.cpu_pending_interrupts() & 0x1F,
            raised: requested & !requested_before, cleared: requested_before & !requested,
        };
        let clock = ClockAdvance {
            cpu_t_cycles, cgb_dots: dots,
            agb_master_cycles_elapsed: self.gba_legacy_handoff.map(|_| dots.saturating_mul(4)),
            agb_master_cycles: self.gba_master_cycles(),
            double_speed_during_step, oscillator_stopped,
        };
        let cpu = cpu_result?;
        let machine = StepOutcome {
            machine_cycles: cpu.machine_cycles, frame_ready, clock, interrupts,
            timeline: self.timeline, scheduler, bus: bus_trace,
        };
        Ok(MachineMicroStepOutcome { cpu, machine })
    }

    /// Advance a bounded number of LCD master-clock dots, preserving frame pacing
    /// across CGB speed switches and while the LCD is disabled.
    pub fn run_for_master_dots(&mut self,dot_budget:u32)->Result<bool,CpuFault>{
        let mut elapsed=0u32;
        while elapsed<dot_budget{
            let outcome=self.step()?;
            if outcome.frame_ready{return Ok(true);}
            // Use the clock actually advanced by the scheduler. The STOP fetch
            // cycle is included; later stopped polls correctly contribute zero.
            if outcome.clock.cgb_dots==0{return Ok(false);}
            elapsed=elapsed.saturating_add(outcome.clock.cgb_dots);
        }
        Ok(false)
    }

    /// Advance a bounded number of CPU machine cycles, returning true on a VBlank edge.
    ///
    /// Unlike `run_until_frame`, this keeps games with LCD disabled progressing at
    /// the correct emulated rate. The budget is in SM83 machine cycles and scales
    /// with CGB double speed at the host layer.
    pub fn run_for_machine_cycles(&mut self,cycle_budget:u32)->Result<bool,CpuFault>{
        let mut elapsed=0u32;
        while elapsed<cycle_budget{
            let outcome=self.step()?;
            if outcome.frame_ready{return Ok(true);}
            // The STOP fetch cycle is counted; subsequent STOP polling
            // contributes zero cycles and exits without spinning.
            if outcome.clock.cpu_t_cycles==0{return Ok(false);}
            elapsed=elapsed.saturating_add(u32::from(outcome.clock.cpu_t_cycles / 4));
        }
        Ok(false)
    }

    /// Run until VBlank or until the instruction budget is exhausted.
    /// Returns false if LCD is disabled or the game does not reach a frame in time.
    pub fn run_until_frame(&mut self,instruction_budget:u64)->Result<bool,CpuFault> {
        for _ in 0..instruction_budget {
            if self.step()?.frame_ready {return Ok(true);}
        }
        Ok(false)
    }

    pub fn wake(&mut self) {self.cpu.wake();}
    pub fn set_button(&mut self,button:JoypadButton,pressed:bool) {self.bus.set_button(button,pressed);if pressed&&self.cpu.is_stopped(){self.cpu.wake_from_stop();}}
    pub fn serial_external_clock(&mut self,incoming_bit:u8) {self.bus.serial_external_clock(incoming_bit);}
    #[inline] pub fn serial_output_bit(&self)->u8 {self.bus.serial().output_bit()}
    /// Retrieve a byte that has just completed transmission on the serial port.
    pub fn take_serial_output_byte(&mut self)->Option<u8> {self.bus.take_serial_output_byte()}
    /// Clock one externally-driven link-cable edge between two machines.
    pub fn clock_link_edge(&mut self,peer:&mut Self) {
        let outgoing_self=self.serial_output_bit();let outgoing_peer=peer.serial_output_bit();
        self.serial_external_clock(outgoing_peer);peer.serial_external_clock(outgoing_self);
    }
    fn is_valid(&self)->bool{
        let visible_ly=if self.ppu.line()==153&&self.ppu.dot()>=4{0}else{self.ppu.line()};
        let clock_valid=(self.gba_legacy_handoff.is_some() || self.gba_legacy_elapsed_dots==0)
            &&self.timeline.frames_completed==self.ppu.frame_count()
            &&(self.gba_legacy_handoff.is_none() || self.timeline.cgb_dots==self.gba_legacy_elapsed_dots);
        let handoff_valid=self.gba_legacy_handoff.is_none_or(|handoff|
            self.mode.is_gba_compatibility()
                &&handoff.cartridge_detected
                &&handoff.cgb_mode_requested
                &&handoff.arm7_pc>=8
                &&handoff.arm7_next_pc<0x4000
                &&handoff.gba_master_cycles_at_handoff>0);
        self.bus.mode()==self.mode&&self.bus.is_valid()&&self.ppu.is_valid()&&self.cpu.is_valid()
            &&handoff_valid&&clock_valid
            &&self.bus.read(0xFF44)==visible_ly&&self.bus.read(0xFF41)&3==self.ppu.mode() as u8
            &&self.ppu.lcd_enabled()==(self.bus.read(0xFF40)&0x80!=0)
    }

    /// Serialize the complete machine, including CPU, devices, memory and cartridge state.
    pub fn save_state(&self)->Result<Vec<u8>,SaveStateError> {
        if !self.is_valid(){return Err(SaveStateError::InvalidHeader);}
        let payload=bincode::serde::encode_to_vec(self,bincode::config::standard().with_limit::<67108864>())
            .map_err(|error|SaveStateError::Codec(error.to_string()))?;
        if payload.len()>MAX_SAVE_STATE_BYTES{return Err(SaveStateError::TooLarge);}
        let mut output=Vec::with_capacity(18+payload.len());
        output.extend_from_slice(SAVE_STATE_MAGIC);
        output.extend_from_slice(&SAVE_STATE_VERSION.to_le_bytes());
        output.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        output.extend_from_slice(&payload);
        Ok(output)
    }
    /// Restore a complete machine state, rejecting a different ROM or hardware mode.
    pub fn load_state(&mut self,data:&[u8])->Result<(),SaveStateError> {
        if data.len()<18||&data[..8]!=SAVE_STATE_MAGIC{return Err(SaveStateError::InvalidHeader);}
        let version=u16::from_le_bytes([data[8],data[9]]);
        if !(1..=SAVE_STATE_VERSION).contains(&version){return Err(SaveStateError::UnsupportedVersion(version));}
        let payload_len_u64=u64::from_le_bytes(data[10..18].try_into().map_err(|_|SaveStateError::InvalidHeader)?);
        if payload_len_u64>MAX_SAVE_STATE_BYTES as u64{return Err(SaveStateError::TooLarge);}
        let payload_len=payload_len_u64 as usize;
        if data.len()!=18+payload_len{return Err(SaveStateError::InvalidHeader);}
        let mut restored=if version==1 {
            let (old,consumed)=bincode::serde::decode_from_slice::<GameBoySaveStateV1,_>(
                &data[18..],bincode::config::standard().with_limit::<67108864>(),
            ).map_err(|error|SaveStateError::Codec(error.to_string()))?;
            if consumed!=payload_len{return Err(SaveStateError::InvalidHeader);}
            let mut ppu=old.ppu.into_current();
            ppu.migrate_legacy_oam_scan(&old.bus);
            let timeline=MachineTimeline { frames_completed:ppu.frame_count(), ..MachineTimeline::default() };
            Self { mode:old.mode,cpu:old.cpu,bus:old.bus,ppu,
                gba_legacy_handoff:None,gba_legacy_elapsed_dots:0,timeline }
        } else if version==2 {
            let (old,consumed)=bincode::serde::decode_from_slice::<GameBoySaveStateV2,_>(
                &data[18..],bincode::config::standard().with_limit::<67108864>(),
            ).map_err(|error|SaveStateError::Codec(error.to_string()))?;
            if consumed!=payload_len{return Err(SaveStateError::InvalidHeader);}
            let mut ppu=old.ppu.into_current();
            ppu.migrate_legacy_oam_scan(&old.bus);
            let timeline=MachineTimeline { frames_completed:ppu.frame_count(), ..MachineTimeline::default() };
            Self { mode:old.mode,cpu:old.cpu,bus:old.bus,ppu,
                gba_legacy_handoff:old.gba_legacy_handoff,gba_legacy_elapsed_dots:0,timeline }
        } else if version==3 {
            let (old,consumed)=bincode::serde::decode_from_slice::<GameBoySaveStateV3,_>(
                &data[18..],bincode::config::standard().with_limit::<67108864>(),
            ).map_err(|error|SaveStateError::Codec(error.to_string()))?;
            if consumed!=payload_len{return Err(SaveStateError::InvalidHeader);}
            let mut ppu=old.ppu.into_current();
            ppu.migrate_legacy_oam_scan(&old.bus);
            let timeline=MachineTimeline {
                cgb_dots: if old.gba_legacy_handoff.is_some() { old.gba_legacy_elapsed_dots } else { 0 },
                frames_completed: ppu.frame_count(),
                ..MachineTimeline::default()
            };
            Self { mode:old.mode,cpu:old.cpu,bus:old.bus,ppu,
                gba_legacy_handoff:old.gba_legacy_handoff,
                gba_legacy_elapsed_dots:old.gba_legacy_elapsed_dots,timeline }
        } else if version==4 {
            let (old,consumed)=bincode::serde::decode_from_slice::<GameBoySaveStateV4,_>(
                &data[18..],bincode::config::standard().with_limit::<67108864>(),
            ).map_err(|error|SaveStateError::Codec(error.to_string()))?;
            if consumed!=payload_len{return Err(SaveStateError::InvalidHeader);}
            let mut ppu=old.ppu.into_current();
            ppu.migrate_legacy_oam_scan(&old.bus);
            Self {
                mode:old.mode,cpu:old.cpu,bus:old.bus,ppu,
                gba_legacy_handoff:old.gba_legacy_handoff,
                gba_legacy_elapsed_dots:old.gba_legacy_elapsed_dots,
                timeline:old.timeline,
            }
        } else if version==5 || version==6 {
            let (old,consumed)=bincode::serde::decode_from_slice::<GameBoySaveStateV6,_>(
                &data[18..],bincode::config::standard().with_limit::<67108864>(),
            ).map_err(|error|SaveStateError::Codec(error.to_string()))?;
            if consumed!=payload_len{return Err(SaveStateError::InvalidHeader);}
            Self {
                mode:old.mode,cpu:old.cpu,bus:old.bus,ppu:old.ppu.into_current(),
                gba_legacy_handoff:old.gba_legacy_handoff,
                gba_legacy_elapsed_dots:old.gba_legacy_elapsed_dots,
                timeline:old.timeline,
            }
        } else if version==7 {
            let (old,consumed)=bincode::serde::decode_from_slice::<GameBoySaveStateV7,_>(
                &data[18..],bincode::config::standard().with_limit::<67108864>(),
            ).map_err(|error|SaveStateError::Codec(error.to_string()))?;
            if consumed!=payload_len{return Err(SaveStateError::InvalidHeader);}
            Self {
                mode:old.mode,cpu:old.cpu,bus:old.bus,ppu:old.ppu.into_current(),
                gba_legacy_handoff:old.gba_legacy_handoff,
                gba_legacy_elapsed_dots:old.gba_legacy_elapsed_dots,
                timeline:old.timeline,
            }
        } else if version==8 {
            let (old,consumed)=bincode::serde::decode_from_slice::<GameBoySaveStateV8,_>(
                &data[18..],bincode::config::standard().with_limit::<67108864>(),
            ).map_err(|error|SaveStateError::Codec(error.to_string()))?;
            if consumed!=payload_len{return Err(SaveStateError::InvalidHeader);}
            let mut ppu=old.ppu.into_current();
            ppu.migrate_legacy_mode3_timing();
            Self {
                mode:old.mode,cpu:old.cpu,bus:old.bus,ppu,
                gba_legacy_handoff:old.gba_legacy_handoff,
                gba_legacy_elapsed_dots:old.gba_legacy_elapsed_dots,
                timeline:old.timeline,
            }
        } else {
            let (mut current,consumed)=bincode::serde::decode_from_slice::<Self,_>(
                &data[18..],bincode::config::standard().with_limit::<67108864>(),
            ).map_err(|error|SaveStateError::Codec(error.to_string()))?;
            if consumed!=payload_len{return Err(SaveStateError::InvalidHeader);}
            // Version 9 used a precomputed mode-3 end dot. The payload layout is
            // unchanged, but in-flight lines must resume from the live FIFO cursor.
            if version==9 { current.ppu.migrate_legacy_mode3_timing(); }
            current
        };
        restored.bus.migrate_legacy_dma_counters(version);
        if restored.mode!=self.mode{return Err(SaveStateError::WrongHardwareMode);}
        if !restored.is_valid(){return Err(SaveStateError::InvalidHeader);}
        if restored.bus.cartridge().rom_fingerprint()!=self.bus.cartridge().rom_fingerprint(){return Err(SaveStateError::WrongRom);}
        *self=restored;
        Ok(())
    }

    pub fn save_persistent_data(&self)->Vec<u8> {self.bus.cartridge().save_persistent_data()}
    pub fn load_persistent_data(&mut self,data:&[u8])->Result<(),CartridgeError> {self.bus.cartridge_mut().load_persistent_data(data)}
    /// Stable cartridge identity for per-ROM host save-file naming.
    pub fn rom_fingerprint(&self)->u64 {self.bus.cartridge().rom_fingerprint()}
    pub fn has_battery(&self)->bool {self.bus.cartridge().has_battery()}
    pub fn rumble_enabled(&self)->bool {self.bus.cartridge().rumble_enabled()}
    pub fn drain_audio_samples(&mut self,output:&mut [[i16;2]])->usize {self.bus.drain_audio_samples(output)}
    pub fn request_interrupt(&mut self,bit:u8) {self.bus.request_interrupt(bit);}
    pub fn double_speed(&self)->bool {self.bus.double_speed()}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PpuMode;
    fn rom(cgb:bool)->Vec<u8> {
        let mut bytes=vec![0;0x8000];
        bytes[0x143]=if cgb{0x80}else{0};
        bytes[0x147]=0;bytes[0x148]=0;bytes[0x149]=0;
        bytes[0x100..0x104].copy_from_slice(&[0x00,0xC3,0x00,0x01]);
        bytes
    }
    #[test]
    fn public_step_runs_multi_cycle_instructions_through_the_t3_bus_scheduler() {
        let mut bytes = rom(false);
        bytes[0x0100..0x0102].copy_from_slice(&[0x36, 0x42]); // LD (HL),$42
        let mut game = GameBoy::from_rom(bytes, ModelSelection::Auto).unwrap();
        game.cpu_mut().set_hl(0xC000);

        let outcome = game.step().unwrap();

        assert_eq!(outcome.machine_cycles, 3);
        assert_eq!(outcome.clock.cpu_t_cycles, 12);
        assert_eq!(outcome.clock.cgb_dots, 12);
        assert_eq!(game.bus().read(0xC000), 0x42);
        assert_eq!(outcome.timeline.steps, 3, "the scheduler advances after each machine cycle");
        assert_eq!(
            outcome.bus.iter().collect::<Vec<_>>(),
            vec![
                CpuBusOperation::Read { address: 0x0100, value: 0x36 },
                CpuBusOperation::Read { address: 0x0101, value: 0x42 },
                CpuBusOperation::Write { address: 0xC000, value: 0x42 },
            ],
        );
        assert_eq!(
            outcome.bus.timed_iter().map(|(offset, _)| offset).collect::<Vec<_>>(),
            vec![3, 7, 11],
            "opcode, immediate and data accesses must be sampled in T3 of their respective machine cycles",
        );
    }

    #[test]
    fn step_outcome_reports_cgb_and_agb_clock_domains_across_speed_switch() {
        let mut bytes=rom(true);
        bytes[0x100..0x104].copy_from_slice(&[0x10,0x00,0x00,0x00]); // STOP speed switch, NOP
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        gb.bus_mut().write(0xFF4D,0x01);

        let switch=gb.step().unwrap();
        assert_eq!(switch.machine_cycles,1);
        assert_eq!(switch.clock.cpu_t_cycles,4);
        assert_eq!(switch.clock.cgb_dots,4);
        assert!(!switch.clock.double_speed_during_step);
        assert!(!switch.clock.oscillator_stopped);
        assert!(gb.double_speed());

        let fast=gb.step().unwrap();
        assert_eq!(fast.clock.cpu_t_cycles,4);
        assert_eq!(fast.clock.cgb_dots,2);
        assert!(fast.clock.double_speed_during_step);
    }

    #[test]
    fn step_outcome_reports_timer_interrupt_edge_and_pending_mask() {
        let mut bytes=rom(false);
        bytes[0x100..0x104].copy_from_slice(&[0x00,0x00,0x00,0x00]);
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        gb.bus_mut().write(0xFFFF,0x04); // timer interrupt enabled
        gb.bus_mut().write(0xFF04,0); // establish a known divider phase before enabling TIMA
        gb.bus_mut().write(0xFF06,0x42);
        gb.bus_mut().write(0xFF05,0xFF);
        gb.bus_mut().write(0xFF07,0x05); // timer enabled, divider bit 3

        for _ in 0..4 {
            let overflow=gb.step().unwrap();
            assert_eq!(overflow.interrupts.raised&0x04,0);
        }
        let reload=gb.step().unwrap();
        assert_ne!(reload.interrupts.raised&0x04,0);
        assert_ne!(reload.interrupts.requested&0x04,0);
        assert_ne!(reload.interrupts.enabled&0x04,0);
        assert_ne!(reload.interrupts.pending&0x04,0);
        assert_eq!(reload.clock.cpu_t_cycles,4);
        assert_eq!(reload.clock.cgb_dots,4);
        assert_eq!(reload.clock.agb_master_cycles_elapsed,None);
        assert_eq!(reload.clock.agb_master_cycles,None);
    }

    #[test]
    fn step_outcome_reports_interrupt_acknowledgement_edges() {
        let mut bytes=rom(false);
        bytes[0x100..0x102].copy_from_slice(&[0xFB,0x00]); // EI; NOP
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        gb.bus_mut().write(0xFFFF,0x01);
        gb.request_interrupt(0);

        gb.step().unwrap(); // EI: delayed enable
        gb.step().unwrap(); // NOP: IME becomes active
        let service=gb.step().unwrap();
        assert_eq!(service.machine_cycles,5);
        assert_ne!(service.interrupts.cleared&0x01,0);
        assert_eq!(service.interrupts.requested&0x01,0);
        assert_eq!(service.interrupts.pending&0x01,0);
        assert_eq!(service.clock.cpu_t_cycles,20);
        assert_eq!(service.clock.cgb_dots,20);
    }

    #[test]
    fn step_outcome_hides_pending_interrupts_while_oam_dma_owns_the_bus() {
        let mut gb=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        gb.cpu_mut().pc=0xFF80; // HRAM execution remains available during OAM DMA
        gb.bus_mut().write(0xFF80,0x00); // NOP
        gb.bus_mut().write(0xFFFF,0x04);
        gb.request_interrupt(2);
        gb.bus_mut().write(0xFF46,0xC0);

        let outcome=gb.step().unwrap();
        assert_ne!(outcome.interrupts.requested&0x04,0);
        assert_ne!(outcome.interrupts.enabled&0x04,0);
        assert_eq!(outcome.interrupts.pending&0x04,0);
    }

    #[test]
    fn step_outcome_exposes_agb_clock_delta_and_absolute_position() {
        let metadata=GbaLegacyHandoffMetadata {
            arm7_pc:0x100,arm7_next_pc:0xF8,cartridge_detected:true,
            cgb_mode_requested:true,stop_keyinput:0x03FF,
            gba_master_cycles_at_handoff:50_000,
        };
        let mut gb=GameBoy::from_cartridge_with_gba_legacy_handoff(
            Cartridge::from_bytes(rom(true)).unwrap(),
            ModelSelection::GbaCompatibility,
            vec![0;0x40000].into_boxed_slice(),
            vec![0;0x8000].into_boxed_slice(),
            metadata,
        ).unwrap();
        let outcome=gb.step().unwrap();
        assert_eq!(outcome.clock.cgb_dots,4);
        assert_eq!(outcome.clock.agb_master_cycles_elapsed,Some(16));
        assert_eq!(outcome.clock.agb_master_cycles,Some(50_016));
    }

    #[test]
    fn bg_fetcher_fifo_and_partial_pixels_survive_save_state_round_trip() {
        let bytes=rom(false);
        let mut game=GameBoy::from_rom(bytes.clone(),ModelSelection::Auto).unwrap();
        game.bus_mut().write(0x8000,0xFF);
        game.bus_mut().write(0x8001,0x00);
        while game.ppu.mode()!=crate::PpuMode::Transfer || game.ppu.dot()<110 {
            game.step().unwrap();
        }
        assert!(game.ppu.bg_fifo_len()>0);
        assert!(game.ppu.bg_output_x()>0);

        let saved=game.save_state().unwrap();
        let mut restored=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        restored.load_state(&saved).unwrap();
        assert_eq!(restored.ppu.bg_fifo_len(),game.ppu.bg_fifo_len());
        assert_eq!(restored.ppu.bg_output_x(),game.ppu.bg_output_x());
        assert_eq!(restored.save_state().unwrap(),saved);

        for _ in 0..12 {
            game.step().unwrap();
            restored.step().unwrap();
        }
        assert_eq!(restored.ppu.framebuffer(),game.ppu.framebuffer());
        assert_eq!(restored.ppu.bg_fifo_len(),game.ppu.bg_fifo_len());
    }

    #[test]
    fn in_flight_object_fetch_cursor_survives_save_state_round_trip() {
        let bytes=rom(false);
        let mut game=GameBoy::from_rom(bytes.clone(),ModelSelection::Auto).unwrap();
        game.bus_mut().write(0xFF40,0x93);
        game.bus_mut().write(0xFF48,0xE4);
        game.bus_mut().write(0x8000,0xFF);
        game.bus_mut().write(0x8001,0x00);
        game.bus_mut().write(0xFE00,16);
        game.bus_mut().write(0xFE01,8);
        game.bus_mut().write(0xFE02,0);
        game.bus_mut().write(0xFE03,0);
        while game.ppu.mode()!=crate::PpuMode::Transfer || !game.ppu.obj_fetch_active() {
            game.step().unwrap();
        }
        assert!(game.ppu.obj_fetch_active());

        let saved=game.save_state().unwrap();
        let mut restored=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        restored.load_state(&saved).unwrap();
        assert!(restored.ppu.obj_fetch_active());
        assert_eq!(restored.save_state().unwrap(),saved);

        for _ in 0..8 {
            game.step().unwrap();
            restored.step().unwrap();
        }
        assert_eq!(restored.ppu.framebuffer(),game.ppu.framebuffer());
        assert_eq!(restored.save_state().unwrap(),game.save_state().unwrap());
    }

    #[test]
    fn version_eight_save_state_rebases_absolute_obj_pixels_into_fifo() {
        let bytes=rom(false);
        let mut game=GameBoy::from_rom(bytes.clone(),ModelSelection::Auto).unwrap();
        while game.ppu.mode()!=crate::PpuMode::Transfer {
            game.ppu.tick(&mut game.bus,1);
        }
        while game.ppu.bg_output_x()<2 {
            game.ppu.tick(&mut game.bus,1);
        }
        let output_x=usize::from(game.ppu.bg_output_x());
        assert_eq!(output_x,2);
        game.ppu.seed_obj_fifo_pixel(2);
        let old=GameBoySaveStateV8 {
            mode:game.mode,cpu:game.cpu.clone(),bus:game.bus.clone(),ppu:PpuSaveStateV8::from_current(&game.ppu),
            gba_legacy_handoff:game.gba_legacy_handoff,
            gba_legacy_elapsed_dots:game.gba_legacy_elapsed_dots,timeline:game.timeline,
        };
        let payload=bincode::serde::encode_to_vec(old,bincode::config::standard()).unwrap();
        let mut encoded=Vec::with_capacity(18+payload.len());
        encoded.extend_from_slice(SAVE_STATE_MAGIC);
        encoded.extend_from_slice(&8u16.to_le_bytes());
        encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        encoded.extend_from_slice(&payload);

        let mut restored=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        restored.load_state(&encoded).unwrap();
        assert!(restored.ppu.obj_fifo_valid(2),"the unconsumed legacy pixel is rebased relative to FIFO head");
        assert!(!restored.ppu.obj_fifo_valid(4),"absolute screen-X indexing must not leak into FIFO positions");
    }

    #[test]
    fn version_seven_save_state_migrates_bg_fifo_and_finishes_line_with_legacy_obj_path() {
        let bytes=rom(false);
        let mut game=GameBoy::from_rom(bytes.clone(),ModelSelection::Auto).unwrap();
        while game.ppu.mode()!=crate::PpuMode::Transfer || game.ppu.dot()<110 {
            game.step().unwrap();
        }
        let old=GameBoySaveStateV7 {
            mode:game.mode,
            cpu:game.cpu.clone(),
            bus:game.bus.clone(),
            ppu:PpuSaveStateV6::from_current(&game.ppu),
            gba_legacy_handoff:game.gba_legacy_handoff,
            gba_legacy_elapsed_dots:game.gba_legacy_elapsed_dots,
            timeline:game.timeline,
        };
        let payload=bincode::serde::encode_to_vec(old,bincode::config::standard()).unwrap();
        let mut encoded=Vec::with_capacity(18+payload.len());
        encoded.extend_from_slice(SAVE_STATE_MAGIC);
        encoded.extend_from_slice(&7u16.to_le_bytes());
        encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        encoded.extend_from_slice(&payload);

        let mut restored=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        restored.load_state(&encoded).unwrap();
        assert!(restored.is_valid());
        while restored.ppu.mode()==crate::PpuMode::Transfer {
            restored.step().unwrap();
        }
        assert_eq!(restored.ppu.mode(),crate::PpuMode::HBlank);
        assert!(restored.is_valid());
    }

    #[test]
    fn version_five_and_six_save_states_migrate_without_fifo_and_finish_the_line_safely() {
        let bytes=rom(false);
        let mut game=GameBoy::from_rom(bytes.clone(),ModelSelection::Auto).unwrap();
        while game.ppu.mode()!=crate::PpuMode::Transfer || game.ppu.dot()<110 {
            game.step().unwrap();
        }

        for version in [5u16,6u16] {
            let old=GameBoySaveStateV6 {
                mode:game.mode,
                cpu:game.cpu.clone(),
                bus:game.bus.clone(),
                ppu:PpuSaveStateV5::from_current(&game.ppu),
                gba_legacy_handoff:game.gba_legacy_handoff,
                gba_legacy_elapsed_dots:game.gba_legacy_elapsed_dots,
                timeline:game.timeline,
            };
            let payload=bincode::serde::encode_to_vec(old,bincode::config::standard()).unwrap();
            let mut encoded=Vec::with_capacity(18+payload.len());
            encoded.extend_from_slice(SAVE_STATE_MAGIC);
            encoded.extend_from_slice(&version.to_le_bytes());
            encoded.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            encoded.extend_from_slice(&payload);

            let mut restored=GameBoy::from_rom(bytes.clone(),ModelSelection::Auto).unwrap();
            restored.load_state(&encoded).unwrap();
            assert!(restored.is_valid(), "version {version}");
            while restored.ppu.mode()==crate::PpuMode::Transfer {
                restored.step().unwrap();
            }
            assert_eq!(restored.ppu.mode(),crate::PpuMode::HBlank,"version {version}");
        }
    }

    #[test]
    fn hdma_progress_survives_machine_save_state_round_trip() {
        let mut game = GameBoy::from_rom(rom(true), ModelSelection::Auto).unwrap();
        for index in 0..16u16 {
            game.bus_mut().write(0xC000 + index, (index as u8).wrapping_mul(7));
        }
        game.bus_mut().write(0xFF51, 0xC0);
        game.bus_mut().write(0xFF52, 0);
        game.bus_mut().write(0xFF53, 0);
        game.bus_mut().write(0xFF54, 0);
        game.bus_mut().write(0xFF55, 0x80); // HBlank DMA, one block.
        game.bus_mut().hblank_dma_transfer();
        game.bus_mut().tick(4); // Four normal-speed dots: two bytes have committed.
        assert_eq!(game.bus().hdma_cycles_remaining(), 28);
        assert_eq!(game.bus().read(0x8000), 0);
        assert_eq!(game.bus().read(0x8001), 7);
        assert_eq!(game.bus().read(0x8002), 0);

        let state = game.save_state().unwrap();
        let mut restored = GameBoy::from_rom(rom(true), ModelSelection::Auto).unwrap();
        restored.load_state(&state).unwrap();
        assert_eq!(restored.bus().hdma_cycles_remaining(), 28);
        restored.bus_mut().tick(28);
        for index in 0..16u16 {
            assert_eq!(restored.bus().read(0x8000 + index), (index as u8).wrapping_mul(7));
        }
        assert_eq!(restored.bus().read(0xFF55), 0xFF);
        assert!(!restored.bus().cpu_stalled());
    }

    #[test]
    fn oam_dma_progress_survives_machine_save_state_round_trip() {
        let mut game = GameBoy::from_rom(rom(false), ModelSelection::Auto).unwrap();
        for index in 0..0xA0u16 {
            game.bus_mut().write(0xC000 + index, (index as u8) ^ 0xA5);
        }
        game.bus_mut().write(0xFE00, 0xCC);
        game.bus_mut().write(0xFE9F, 0xDD);
        game.bus_mut().write(0xFF46, 0xC0);
        game.bus_mut().tick(12);
        assert_eq!(game.bus().dma_cycles_remaining(), 628);
        assert_eq!(game.bus().read(0xFE00), 0xA5);
        assert_eq!(game.bus().read(0xFE9F), 0xDD);

        let state = game.save_state().unwrap();
        let mut restored = GameBoy::from_rom(rom(false), ModelSelection::Auto).unwrap();
        restored.load_state(&state).unwrap();
        assert_eq!(restored.bus().dma_cycles_remaining(), 628);
        assert_eq!(restored.bus().read(0xFE00), 0xA5);
        assert_eq!(restored.bus().read(0xFE9F), 0xDD);

        restored.bus_mut().tick(628);
        assert_eq!(restored.bus().dma_cycles_remaining(), 0);
        assert_eq!(restored.bus().read(0xFE9F), 0x9F ^ 0xA5);
    }

    #[test]
    fn gba_legacy_physical_ram_aliases_survive_machine_save_state_round_trip() {
        let ewram = {
            let mut ram = vec![0xEE; 0x40000].into_boxed_slice();
            ram[0x10000] = 0x42;
            ram
        };
        let iwram = {
            let mut ram = vec![0xCC; 0x8000].into_boxed_slice();
            ram[0] = 0xA5;
            ram
        };
        let cartridge = Cartridge::from_bytes(rom(true)).unwrap();
        let mut gb = GameBoy::from_cartridge_with_gba_legacy_ram(
            cartridge, ModelSelection::GbaCompatibility, ewram, iwram,
        ).unwrap();

        assert_eq!(gb.bus().read(0xC000), 0x42);
        assert_eq!(gb.bus().read(0x8000), 0xA5);
        gb.bus_mut().write(0xC000, 0x11);
        gb.bus_mut().write(0x8000, 0x22);
        let state = gb.save_state().unwrap();

        gb.bus_mut().write(0xC000, 0x33);
        gb.bus_mut().write(0x8000, 0x44);
        gb.load_state(&state).unwrap();
        assert_eq!(gb.bus().read(0xC000), 0x11);
        assert_eq!(gb.bus().read(0x8000), 0x22);
    }

    #[test]
    fn gba_handoff_provenance_survives_machine_save_state_round_trip() {
        let ewram = vec![0x42; 0x40000].into_boxed_slice();
        let iwram = vec![0xA5; 0x8000].into_boxed_slice();
        let metadata = GbaLegacyHandoffMetadata {
            arm7_pc: 0x100,
            arm7_next_pc: 0xF8,
            cartridge_detected: true,
            cgb_mode_requested: true,
            stop_keyinput: 0x03FF,
            gba_master_cycles_at_handoff: 123_456,
        };
        let cartridge = Cartridge::from_bytes(rom(true)).unwrap();
        let mut game = GameBoy::from_cartridge_with_gba_legacy_handoff(
            cartridge,
            ModelSelection::GbaCompatibility,
            ewram,
            iwram,
            metadata,
        ).unwrap();

        assert_eq!(game.gba_legacy_handoff(), Some(metadata));
        assert_eq!(game.gba_master_cycles(), Some(metadata.gba_master_cycles_at_handoff));
        assert_eq!(game.gba_legacy_elapsed_dots(), 0);

        // CGB execution advances the AGB-domain clock by four master cycles
        // per PPU dot, independently of host frame pacing.
        let _ = game.run_for_master_dots(64).unwrap();
        let elapsed = game.gba_legacy_elapsed_dots();
        assert!(elapsed >= 64);
        assert_eq!(game.gba_master_cycles(), Some(metadata.gba_master_cycles_at_handoff + elapsed * 4));

        let state = game.save_state().unwrap();
        game.bus_mut().write(0xC000, 0x11);
        let _ = game.run_for_master_dots(32).unwrap();
        assert!(game.gba_legacy_elapsed_dots() > elapsed);
        game.load_state(&state).unwrap();
        assert_eq!(game.gba_legacy_handoff(), Some(metadata));
        assert_eq!(game.gba_legacy_elapsed_dots(), elapsed);
        assert_eq!(game.gba_master_cycles(), Some(metadata.gba_master_cycles_at_handoff + elapsed * 4));
        assert_eq!(game.bus().read(0xC000), 0x42);
        assert_eq!(game.bus().read(0x8000), 0xA5);
    }

    #[test]
    fn mode2_sprite_latch_survives_a_version_five_save_state_round_trip() {
        let mut game=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        game.bus.write(0xFF40,0);
        game.ppu.tick(&mut game.bus,1);
        game.bus.write(0xFE00,16);
        game.bus.write(0xFE01,8);
        game.bus.write(0xFE02,0);
        game.bus.write(0xFE03,0);
        game.bus.write(0xFF40,0x93);
        game.ppu.tick(&mut game.bus,1);
        assert_eq!(game.ppu.selected_sprite_count(),1);
        game.bus.write(0xFE01,80);

        let state=game.save_state().unwrap();
        let mut restored=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        restored.load_state(&state).unwrap();
        assert_eq!(restored.ppu.selected_sprite_count(),1);
        assert_eq!(restored.ppu.selected_sprite_x(0).unwrap(),0);
    }

    #[test]
    fn version_four_save_states_migrate_the_mode2_scan_latch() {
        let mut game=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        game.bus.write(0xFF40,0);
        game.ppu.tick(&mut game.bus,1);
        game.bus.write(0xFE00,16);
        game.bus.write(0xFE01,8);
        game.bus.write(0xFE04,16);
        game.bus.write(0xFE05,9);
        game.bus.write(0xFF40,0x93);
        game.ppu.tick(&mut game.bus,3);
        let old=GameBoySaveStateV4 {
            mode:game.mode,cpu:game.cpu.clone(),bus:game.bus.clone(),
            ppu:PpuSaveStateV4::from_current(&game.ppu),
            gba_legacy_handoff:game.gba_legacy_handoff,
            gba_legacy_elapsed_dots:game.gba_legacy_elapsed_dots,
            timeline:game.timeline,
        };
        let payload=bincode::serde::encode_to_vec(old,bincode::config::standard()).unwrap();
        let mut legacy=Vec::with_capacity(18+payload.len());
        legacy.extend_from_slice(SAVE_STATE_MAGIC);
        legacy.extend_from_slice(&4u16.to_le_bytes());
        legacy.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        legacy.extend_from_slice(&payload);
        let mut restored=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        restored.load_state(&legacy).unwrap();
        assert_eq!(restored.ppu.selected_sprite_count(),2);
    }

    #[test]
    fn version_one_save_states_load_without_handoff_provenance() {
        // Previous v1 states may already contain the physical GBA RAM backing
        // introduced before handoff provenance was added.
        let mut game = GameBoy::from_cartridge_with_gba_legacy_ram(
            Cartridge::from_bytes(rom(true)).unwrap(),
            ModelSelection::GbaCompatibility,
            vec![0x42; 0x40000].into_boxed_slice(),
            vec![0xA5; 0x8000].into_boxed_slice(),
        ).unwrap();
        let old = GameBoySaveStateV1 {
            mode: game.mode,
            cpu: game.cpu.clone(),
            bus: game.bus.clone(),
            ppu: PpuSaveStateV4::from_current(&game.ppu),
        };
        let payload = bincode::serde::encode_to_vec(old, bincode::config::standard()).unwrap();
        let mut legacy_state = Vec::with_capacity(18 + payload.len());
        legacy_state.extend_from_slice(SAVE_STATE_MAGIC);
        legacy_state.extend_from_slice(&1u16.to_le_bytes());
        legacy_state.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        legacy_state.extend_from_slice(&payload);

        game.load_state(&legacy_state).unwrap();
        assert_eq!(game.gba_legacy_handoff(), None);
        assert_eq!(game.bus().read(0xC000), 0x42);
        assert_eq!(game.bus().read(0x8000), 0xA5);
    }

    #[test]
    fn gba_legacy_clock_does_not_advance_while_sm83_is_stopped() {
        let metadata = GbaLegacyHandoffMetadata {
            arm7_pc: 0x100,
            arm7_next_pc: 0xF8,
            cartridge_detected: true,
            cgb_mode_requested: true,
            stop_keyinput: 0x03FF,
            gba_master_cycles_at_handoff: 123_456,
        };
        let mut bios_rom = rom(true);
        bios_rom[0x100..0x102].copy_from_slice(&[0x10, 0x00]); // STOP
        let mut game = GameBoy::from_cartridge_with_gba_legacy_handoff(
            Cartridge::from_bytes(bios_rom).unwrap(),
            ModelSelection::GbaCompatibility,
            vec![0; 0x40000].into_boxed_slice(),
            vec![0; 0x8000].into_boxed_slice(),
            metadata,
        ).unwrap();

        game.step().unwrap();
        assert!(game.cpu().is_stopped());
        assert_eq!(game.gba_legacy_elapsed_dots(), 4);
        assert_eq!(game.gba_master_cycles(), Some(metadata.gba_master_cycles_at_handoff + 16));
        assert!(!game.run_for_master_dots(128).unwrap());
        assert_eq!(game.gba_legacy_elapsed_dots(), 4);
    }

    #[test]
    fn version_two_save_states_migrate_handoff_provenance_without_inventing_elapsed_time() {
        let metadata = GbaLegacyHandoffMetadata {
            arm7_pc: 0x100,
            arm7_next_pc: 0xF8,
            cartridge_detected: true,
            cgb_mode_requested: true,
            stop_keyinput: 0x03FF,
            gba_master_cycles_at_handoff: 987_654,
        };
        let mut game = GameBoy::from_cartridge_with_gba_legacy_handoff(
            Cartridge::from_bytes(rom(true)).unwrap(),
            ModelSelection::GbaCompatibility,
            vec![0x42; 0x40000].into_boxed_slice(),
            vec![0xA5; 0x8000].into_boxed_slice(),
            metadata,
        ).unwrap();
        let old = GameBoySaveStateV2 {
            mode: game.mode,
            cpu: game.cpu.clone(),
            bus: game.bus.clone(),
            ppu: PpuSaveStateV4::from_current(&game.ppu),
            gba_legacy_handoff: Some(metadata),
        };
        let payload = bincode::serde::encode_to_vec(old, bincode::config::standard()).unwrap();
        let mut legacy_state = Vec::with_capacity(18 + payload.len());
        legacy_state.extend_from_slice(SAVE_STATE_MAGIC);
        legacy_state.extend_from_slice(&2u16.to_le_bytes());
        legacy_state.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        legacy_state.extend_from_slice(&payload);

        let _ = game.run_for_master_dots(64).unwrap();
        assert!(game.gba_legacy_elapsed_dots() > 0);
        game.load_state(&legacy_state).unwrap();
        assert_eq!(game.gba_legacy_handoff(), Some(metadata));
        assert_eq!(game.gba_legacy_elapsed_dots(), 0);
        assert_eq!(game.gba_master_cycles(), Some(metadata.gba_master_cycles_at_handoff));
    }

    #[test]
    fn version_three_save_states_migrate_elapsed_clock_and_frame_counters() {
        let metadata = GbaLegacyHandoffMetadata {
            arm7_pc: 0x100,
            arm7_next_pc: 0xF8,
            cartridge_detected: true,
            cgb_mode_requested: true,
            stop_keyinput: 0x03FF,
            gba_master_cycles_at_handoff: 765_432,
        };
        let mut game = GameBoy::from_cartridge_with_gba_legacy_handoff(
            Cartridge::from_bytes(rom(true)).unwrap(),
            ModelSelection::GbaCompatibility,
            vec![0x42; 0x40000].into_boxed_slice(),
            vec![0xA5; 0x8000].into_boxed_slice(),
            metadata,
        ).unwrap();
        assert!(!game.run_for_master_dots(80).unwrap());
        assert!(game.timeline().cgb_dots > 0);
        let old = GameBoySaveStateV3 {
            mode: game.mode,
            cpu: game.cpu.clone(),
            bus: game.bus.clone(),
            ppu: PpuSaveStateV4::from_current(&game.ppu),
            gba_legacy_handoff: game.gba_legacy_handoff,
            gba_legacy_elapsed_dots: game.gba_legacy_elapsed_dots,
        };
        let payload = bincode::serde::encode_to_vec(old, bincode::config::standard()).unwrap();
        let mut legacy_state = Vec::with_capacity(18 + payload.len());
        legacy_state.extend_from_slice(SAVE_STATE_MAGIC);
        legacy_state.extend_from_slice(&3u16.to_le_bytes());
        legacy_state.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        legacy_state.extend_from_slice(&payload);

        game.run_for_master_dots(32).unwrap();
        game.load_state(&legacy_state).unwrap();
        assert_eq!(game.gba_legacy_elapsed_dots(), game.timeline().cgb_dots);
        assert_eq!(game.timeline().frames_completed, game.ppu().frame_count());
        assert_eq!(game.timeline().cpu_t_cycles, 0, "legacy formats did not record CPU clock history");
    }

    #[test]
    fn invalid_gba_handoff_provenance_is_rejected() {
        let metadata = GbaLegacyHandoffMetadata {
            arm7_pc: 0x100,
            arm7_next_pc: 0xF8,
            cartridge_detected: false,
            cgb_mode_requested: true,
            stop_keyinput: 0x03FF,
            gba_master_cycles_at_handoff: 123_456,
        };
        let result = GameBoy::from_cartridge_with_gba_legacy_handoff(
            Cartridge::from_bytes(rom(true)).unwrap(),
            ModelSelection::GbaCompatibility,
            vec![0; 0x40000].into_boxed_slice(),
            vec![0; 0x8000].into_boxed_slice(),
            metadata,
        );
        assert!(matches!(result, Err(CartridgeError::InvalidGbaLegacyHandoffMetadata)));
    }

    #[test]
    fn gba_handoff_metadata_requires_a_nonzero_agb_clock_epoch() {
        let metadata = GbaLegacyHandoffMetadata {
            arm7_pc: 0x100,
            arm7_next_pc: 0xF8,
            cartridge_detected: true,
            cgb_mode_requested: true,
            stop_keyinput: 0x03FF,
            gba_master_cycles_at_handoff: 0,
        };
        let result = GameBoy::from_cartridge_with_gba_legacy_handoff(
            Cartridge::from_bytes(rom(true)).unwrap(),
            ModelSelection::GbaCompatibility,
            vec![0; 0x40000].into_boxed_slice(),
            vec![0; 0x8000].into_boxed_slice(),
            metadata,
        );
        assert!(matches!(result, Err(CartridgeError::InvalidGbaLegacyHandoffMetadata)));
    }

    #[test] fn machine_save_api_round_trips_battery_ram() {
        let mut bytes=rom(false);bytes[0x147]=0x03;bytes[0x149]=0x02;
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        gb.bus_mut().write(0x0000,0x0A);gb.bus_mut().write(0xA000,0x5A);
        let save=gb.save_persistent_data();
        gb.bus_mut().write(0xA000,0x11);
        gb.load_persistent_data(&save).unwrap();
        assert_eq!(gb.bus().read(0xA000),0x5A);assert!(gb.has_battery());
    }
    #[test] fn machine_exposes_completed_internal_clock_serial_bytes(){
        let mut bytes=rom(false);
        bytes[0x100..0x10A].copy_from_slice(&[0x3E,0xA5,0xE0,0x01,0x3E,0x81,0xE0,0x02,0x18,0xFE]);
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        let mut received=None;
        for _ in 0..5_000 {
            gb.step().unwrap();
            if let Some(byte)=gb.take_serial_output_byte(){received=Some(byte);break;}
        }
        assert_eq!(received,Some(0xA5));
    }
    #[test] fn two_external_serial_ports_exchange_a_byte_on_link_edges() {
        let mut a=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        let mut b=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        a.bus_mut().write(0xFF01,0xA5);b.bus_mut().write(0xFF01,0x3C);
        a.bus_mut().write(0xFF02,0x80);b.bus_mut().write(0xFF02,0x80);
        for _ in 0..8 {a.clock_link_edge(&mut b);}
        assert_eq!(a.bus().read(0xFF01),0x3C);assert_eq!(b.bus().read(0xFF01),0xA5);
        assert_ne!(a.bus().interrupt_flags()&0x08,0);assert_ne!(b.bus().interrupt_flags()&0x08,0);
    }
    #[test] fn dmg_boot_rom_executes_from_zero_and_unmaps_via_ff50() {
        let mut boot=vec![0;0x100];boot[0]=0x3E;boot[1]=0x42;
        let mut gb=GameBoy::from_rom_with_boot_rom(rom(false),ModelSelection::Auto,boot).unwrap();
        assert_eq!(gb.cpu().pc,0);assert_eq!(gb.bus().read(0),0x3E);
        gb.step().unwrap();assert_eq!(gb.cpu().a,0x42);
        gb.bus_mut().write(0xFF50,1);
        assert_eq!(gb.bus().read(0),0);assert_eq!(gb.bus().read(0xFF50),0xFF);
    }
    #[test] fn cgb_boot_rom_overlay_includes_the_second_boot_rom_window() {
        let mut boot=vec![0;0x900];boot[0]=0x11;boot[0x200]=0x22;
        let gb=GameBoy::from_rom_with_boot_rom(rom(true),ModelSelection::Auto,boot).unwrap();
        assert_eq!(gb.bus().read(0),0x11);assert_eq!(gb.bus().read(0x200),0x22);
        assert_eq!(gb.bus().read(0x100),0);
        assert!(gb.save_state().is_ok());
    }
    #[test] fn complete_save_state_round_trips_cpu_memory_ppu_and_audio_phase() {
        let mut gb=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        gb.cpu_mut().a=0x5A;gb.bus_mut().write(0xC123,0xA7);
        gb.step().unwrap();
        assert!(gb.cpu.is_valid(),"invalid CPU snapshot");
        assert!(gb.bus.is_valid(),"invalid bus snapshot");
        assert!(gb.ppu.is_valid(),"invalid PPU snapshot");
        assert_eq!(gb.bus.read(0xFF44),if gb.ppu.line()==153&&gb.ppu.dot()>=4{0}else{gb.ppu.line()},"LY mismatch");
        assert_eq!(gb.bus.read(0xFF41)&3,gb.ppu.mode() as u8,"STAT mode mismatch");
        assert_eq!(gb.ppu.lcd_enabled(),gb.bus.read(0xFF40)&0x80!=0,"LCD power mismatch");
        let expected_pc=gb.cpu().pc;let expected_dot=gb.ppu().dot();
        let state=gb.save_state().unwrap();
        gb.cpu_mut().a=0x11;gb.bus_mut().write(0xC123,0x22);
        gb.load_state(&state).unwrap();
        assert_eq!(gb.cpu().a,0x5A);assert_eq!(gb.cpu().pc,expected_pc);
        assert_eq!(gb.bus().read(0xC123),0xA7);assert_eq!(gb.ppu().dot(),expected_dot);
    }
    #[test] fn save_state_rejects_a_different_hardware_mode() {
        let source=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        let state=source.save_state().unwrap();
        let mut target=GameBoy::from_rom(rom(false),ModelSelection::Cgb).unwrap();
        assert_eq!(target.load_state(&state),Err(SaveStateError::WrongHardwareMode));
    }
    #[test] fn save_state_refuses_an_invalid_live_cpu_state() {
        let mut gb=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        gb.cpu_mut().f|=1;
        assert_eq!(gb.save_state(),Err(SaveStateError::InvalidHeader));
    }
    #[test] fn save_states_reject_other_roms_truncation_and_bad_versions() {
        let mut source=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        let state=source.save_state().unwrap();
        let mut other_rom=rom(false);other_rom[0x200]=0x99;
        let mut other=GameBoy::from_rom(other_rom,ModelSelection::Auto).unwrap();
        assert_eq!(other.load_state(&state),Err(SaveStateError::WrongRom));
        assert_eq!(source.load_state(&state[..state.len()-1]),Err(SaveStateError::InvalidHeader));
        let mut bad=state.clone();bad[8]=11;
        assert_eq!(source.load_state(&bad),Err(SaveStateError::UnsupportedVersion(11)));
    }

    #[test]
    fn gba_legacy_startup_matches_documented_agb_register_signatures() {
        // The AGB DMG-compatibility boot-ROM table documents A, C, D, E,
        // SP and PC. B/F/H/L are not specified, so do not assert guessed values.
        let dmg = GameBoy::from_rom(rom(false), ModelSelection::GbaCompatibility).unwrap();
        assert_eq!(dmg.cpu().a, 0x11);
        assert_eq!(dmg.cpu().c, 0x00);
        assert_eq!(dmg.cpu().d, 0x00);
        assert_eq!(dmg.cpu().e, 0x08);
        assert_eq!(dmg.cpu().sp, 0xFFFE);
        assert_eq!(dmg.cpu().pc, 0x0100);

        // AGB CGB mode has a fully documented post-boot register signature.
        let cgb = GameBoy::from_rom(rom(true), ModelSelection::GbaCompatibility).unwrap();
        assert_eq!(cgb.cpu().af(), 0x1100);
        assert_eq!(cgb.cpu().bc(), 0x0100);
        assert_eq!(cgb.cpu().de(), 0x0056);
        assert_eq!(cgb.cpu().hl(), 0x000D);
        assert_eq!(cgb.cpu().sp, 0xFFFE);
        assert_eq!(cgb.cpu().pc, 0x0100);
    }

    #[test]
    fn gba_compatibility_mode_runs_dmg_and_cgb_carts_with_distinct_feature_sets() {
        let dmg = GameBoy::from_rom(rom(false), ModelSelection::GbaCompatibility).unwrap();
        assert_eq!(dmg.mode(), HardwareMode::GbaCompatibilityDmg);
        assert!(dmg.is_gba_compatibility());
        assert_eq!(dmg.display_dimensions(), (240, 160));
        assert_eq!(dmg.bus().read(0xFF4F), 0xFF);

        let cgb = GameBoy::from_rom(rom(true), ModelSelection::GbaCompatibility).unwrap();
        assert_eq!(cgb.mode(), HardwareMode::GbaCompatibilityCgb);
        assert!(cgb.is_gba_compatibility());
        assert_eq!(cgb.bus().read(0xFF4F), 0xFE);
        assert!(!cgb.bus().double_speed());
    }

    #[test]
    fn gba_compatibility_mode_accepts_cgb_sized_boot_rom_for_dmg_cartridge() {
        let mut boot = vec![0; 0x900];
        boot[0] = 0x3E; // LD A, d8
        boot[1] = 0x42;
        boot[0x200] = 0x22;

        let mut machine = GameBoy::from_rom_with_boot_rom(
            rom(false),
            ModelSelection::GbaCompatibility,
            boot,
        ).unwrap();

        assert_eq!(machine.mode(), HardwareMode::GbaCompatibilityDmg);
        assert_eq!(machine.cpu().pc, 0);
        assert_eq!(machine.bus().read(0), 0x3E);
        assert_eq!(machine.bus().read(0x200), 0x22);
        machine.step().unwrap();
        assert_eq!(machine.cpu().a, 0x42);
    }

    #[test]
    fn gba_compatibility_mode_accepts_cgb_boot_rom_for_cgb_cartridge() {
        let mut boot = vec![0; 0x900];
        boot[0] = 0x3E;
        boot[1] = 0x5A;

        let mut machine = GameBoy::from_rom_with_boot_rom(
            rom(true),
            ModelSelection::GbaCompatibility,
            boot,
        ).unwrap();

        assert_eq!(machine.mode(), HardwareMode::GbaCompatibilityCgb);
        assert_eq!(machine.cpu().pc, 0);
        machine.step().unwrap();
        assert_eq!(machine.cpu().a, 0x5A);
        assert!(machine.mode().color_features_enabled());
    }

    #[test]
    fn gba_compatibility_boot_rom_save_state_preserves_the_mapped_firmware() {
        let mut boot = vec![0; 0x900];
        boot[0] = 0x3E;
        boot[1] = 0x37;
        boot[0x200] = 0x22;

        let source = GameBoy::from_rom_with_boot_rom(
            rom(true),
            ModelSelection::GbaCompatibility,
            boot,
        ).unwrap();
        let state = source.save_state().unwrap();

        let mut restored = GameBoy::from_rom_with_boot_rom(
            rom(true),
            ModelSelection::GbaCompatibility,
            vec![0xFF; 0x900],
        ).unwrap();
        restored.load_state(&state).unwrap();

        assert_eq!(restored.mode(), HardwareMode::GbaCompatibilityCgb);
        assert_eq!(restored.cpu().pc, 0);
        assert_eq!(restored.bus().read(0), 0x3E);
        assert_eq!(restored.bus().read(1), 0x37);
        assert_eq!(restored.bus().read(0x200), 0x22);
    }

    #[test]
    fn gba_compatibility_boot_rom_requires_cgb_image_size() {
        let error = GameBoy::from_rom_with_boot_rom(
            rom(false),
            ModelSelection::GbaCompatibility,
            vec![0; 0x100],
        ).unwrap_err();
        assert_eq!(error, CartridgeError::InvalidBootRomSize {
            expected: 0x900,
            actual: 0x100,
        });
    }

    #[test]
    fn gba_compatibility_save_states_are_not_interchangeable_with_gb_modes() {
        let source = GameBoy::from_rom(rom(false), ModelSelection::GbaCompatibility).unwrap();
        let state = source.save_state().unwrap();
        let mut target = GameBoy::from_rom(rom(false), ModelSelection::Auto).unwrap();
        assert_eq!(target.load_state(&state), Err(SaveStateError::WrongHardwareMode));
    }

    #[test]
    fn gba_legacy_mode_accepts_cgb_only_cartridges() {
        let mut bytes=rom(true);
        bytes[0x143]=0xC0;
        let game=GameBoy::from_rom(bytes,ModelSelection::GbaCompatibility).unwrap();
        assert_eq!(game.mode(),HardwareMode::GbaCompatibilityCgb);
        assert!(game.bus().mode().color_features_enabled());
    }

    #[test]
    fn explicit_cgb_compatibility_uses_monochrome_features_and_rejects_cgb_only_roms() {
        let dmg = GameBoy::from_rom(rom(false), ModelSelection::CgbCompatibility).unwrap();
        assert_eq!(dmg.mode(), HardwareMode::CgbCompatibility);
        assert!(dmg.mode().has_cgb_hardware());
        assert!(!dmg.mode().color_features_enabled());

        let mut dual_mode = rom(true);
        dual_mode[0x143] = 0x80;
        let compatible = GameBoy::from_rom(dual_mode, ModelSelection::CgbCompatibility).unwrap();
        assert_eq!(compatible.mode(), HardwareMode::CgbCompatibility);

        let mut cgb_only = rom(true);
        cgb_only[0x143] = 0xC0;
        assert!(matches!(
            GameBoy::from_rom(cgb_only, ModelSelection::CgbCompatibility),
            Err(CartridgeError::CgbCompatibilityUnsupported)
        ));
    }

    #[test] fn cgb_only_cartridges_reject_forced_dmg_hardware() {
        let mut bytes=rom(true);bytes[0x143]=0xC0;
        assert!(matches!(GameBoy::from_rom(bytes,ModelSelection::Dmg),Err(CartridgeError::CgbHardwareRequired)));
    }
    #[test]
    fn machine_post_boot_state_matches_each_hardware_profile() {
        let cases = [
            (ModelSelection::Auto, false, HardwareMode::Dmg, 0xAB, 0xCF, 0xFF, 0xFF),
            (ModelSelection::Cgb, false, HardwareMode::CgbCompatibility, 0x26, 0xFF, 0x00, 0x00),
            (ModelSelection::Auto, true, HardwareMode::Cgb, 0x1E, 0xFF, 0x00, 0x00),
            (ModelSelection::GbaCompatibility, false, HardwareMode::GbaCompatibilityDmg, 0x26, 0xFF, 0x00, 0x00),
            (ModelSelection::GbaCompatibility, true, HardwareMode::GbaCompatibilityCgb, 0x1E, 0xFF, 0x00, 0x00),
        ];
        for (selection, cgb_cart, expected_mode, div, p1, obp0, obp1) in cases {
            let game = GameBoy::from_rom(rom(cgb_cart), selection).unwrap();
            assert_eq!(game.mode(), expected_mode);
            assert_eq!(game.bus().read(0xFF04), div, "{expected_mode:?}");
            assert_eq!(game.bus().read(0xFF00), p1, "{expected_mode:?}");
            assert_eq!(game.bus().read(0xFF48), obp0, "{expected_mode:?}");
            assert_eq!(game.bus().read(0xFF49), obp1, "{expected_mode:?}");
            assert_eq!(game.bus().read(0xFF41) & 0x83, 0x81, "{expected_mode:?}");
            assert_eq!(game.ppu().mode(), PpuMode::VBlank, "{expected_mode:?}");
        }
    }

    #[test]
    fn cpu_step_exposes_ordered_bus_operations_without_claiming_cycle_offsets() {
        let mut bytes=rom(false);
        bytes[0x100..0x102].copy_from_slice(&[0x7E, 0x00]); // LD A,(HL)
        let mut game=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        game.cpu_mut().h=0xC0;
        game.cpu_mut().l=0x00;
        game.bus_mut().write(0xC000,0x5A);

        let outcome=game.step().unwrap();
        assert_eq!(outcome.bus.len,2);
        assert!(!outcome.bus.overflowed);
        assert_eq!(outcome.bus.iter().collect::<Vec<_>>(),vec![
            CpuBusOperation::Read {address:0x0100,value:0x7E},
            CpuBusOperation::Read {address:0xC000,value:0x5A},
        ]);
        assert_eq!(game.cpu().a,0x5A);
    }

    #[test]
    fn cpu_step_trace_records_writes_after_the_opcode_fetch() {
        let mut bytes=rom(false);
        bytes[0x100]=0x77; // LD (HL),A
        let mut game=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        game.cpu_mut().h=0xC0;
        game.cpu_mut().l=0x01;
        game.cpu_mut().a=0xA5;

        let outcome=game.step().unwrap();
        assert_eq!(outcome.bus.iter().collect::<Vec<_>>(),vec![
            CpuBusOperation::Read {address:0x0100,value:0x77},
            CpuBusOperation::Write {address:0xC001,value:0xA5},
        ]);
        assert_eq!(outcome.bus.timed_iter().map(|(offset, _)| offset).collect::<Vec<_>>(), vec![3, 7]);
        assert_eq!(game.bus().read(0xC001),0xA5);
    }

    #[test]
    fn machine_micro_steps_advance_devices_and_resume_after_save_state() {
        let mut bytes = rom(false);
        bytes[0x0100..0x0103].copy_from_slice(&[0x06, 0x42, 0x00]); // LD B,$42; NOP
        let mut game = GameBoy::from_rom(bytes.clone(), ModelSelection::Auto).unwrap();
        let mut cursor = CpuMicroState::default();

        let first = game.step_micro_op(&mut cursor).unwrap();
        assert_eq!(first.cpu.kind, crate::CpuMicroStepKind::MicroOperation);
        assert_eq!(first.machine.clock.cpu_t_cycles, 4);
        assert_eq!(first.machine.clock.cgb_dots, 4);
        assert_eq!(first.machine.timeline.steps, 1);
        assert_eq!(game.cpu().b, 0);

        let machine_state = game.save_state().unwrap();
        let cursor_bytes = bincode::serde::encode_to_vec(&cursor, bincode::config::standard()).unwrap();
        let (mut restored_cursor, consumed): (CpuMicroState, usize) =
            bincode::serde::decode_from_slice(&cursor_bytes, bincode::config::standard()).unwrap();
        assert_eq!(consumed, cursor_bytes.len());
        assert!(!restored_cursor.is_instruction_boundary());

        let mut restored = GameBoy::from_rom(bytes, ModelSelection::Auto).unwrap();
        restored.load_state(&machine_state).unwrap();
        let second = restored.step_micro_op(&mut restored_cursor).unwrap();
        assert_eq!(second.cpu.kind, crate::CpuMicroStepKind::InstructionRetired);
        assert_eq!(second.machine.clock.cpu_t_cycles, 4);
        assert_eq!(second.machine.timeline.cpu_t_cycles, 8);
        assert_eq!(restored.cpu().b, 0x42);
        assert!(restored_cursor.is_instruction_boundary());
    }

    #[test]
    fn microcoded_call_and_ret_preserve_stack_order_and_resume_from_save_state() {
        let mut bytes = rom(false);
        bytes[0x0100..0x0103].copy_from_slice(&[0xCD, 0x08, 0x01]); // CALL $0108
        bytes[0x0108] = 0xC9; // RET
        let mut game = GameBoy::from_rom(bytes.clone(), ModelSelection::Auto).unwrap();
        let mut cursor = CpuMicroState::default();

        // Stop after the target operand has been fetched but before CALL's
        // internal cycle and stack writes.
        for _ in 0..3 {
            let outcome = game.step_micro_op(&mut cursor).unwrap();
            assert_eq!(outcome.cpu.machine_cycles, 1);
        }
        assert!(!cursor.is_instruction_boundary());
        let machine_state = game.save_state().unwrap();
        let cursor_bytes = bincode::serde::encode_to_vec(&cursor, bincode::config::standard()).unwrap();
        let (mut restored_cursor, consumed): (CpuMicroState, usize) =
            bincode::serde::decode_from_slice(&cursor_bytes, bincode::config::standard()).unwrap();
        assert_eq!(consumed, cursor_bytes.len());

        let mut restored = GameBoy::from_rom(bytes, ModelSelection::Auto).unwrap();
        restored.load_state(&machine_state).unwrap();
        for _ in 0..3 {
            let outcome = restored.step_micro_op(&mut restored_cursor).unwrap();
            assert_eq!(outcome.cpu.machine_cycles, 1);
        }
        assert_eq!(restored.cpu().pc, 0x0108);
        assert_eq!(restored.cpu().sp, 0xFFFC);
        assert_eq!(restored.bus().read(0xFFFD), 0x01);
        assert_eq!(restored.bus().read(0xFFFC), 0x03);
        assert!(restored_cursor.is_instruction_boundary());

        for _ in 0..4 {
            let outcome = restored.step_micro_op(&mut restored_cursor).unwrap();
            assert_eq!(outcome.cpu.machine_cycles, 1);
        }
        assert_eq!(restored.cpu().pc, 0x0103);
        assert_eq!(restored.cpu().sp, 0xFFFE);
        assert!(restored_cursor.is_instruction_boundary());
        assert_eq!(restored.timeline().cpu_t_cycles, 40);
    }

    #[test]
    fn conditional_call_not_taken_retires_after_three_machine_cycles() {
        let mut bytes = rom(false);
        bytes[0x0100..0x0103].copy_from_slice(&[0xC4, 0x08, 0x01]); // CALL NZ,$0108
        let mut game = GameBoy::from_rom(bytes, ModelSelection::Auto).unwrap();
        game.cpu_mut().f = 0x80; // Z=1, so NZ is false.
        let mut cursor = CpuMicroState::default();

        for _ in 0..3 {
            let outcome = game.step_micro_op(&mut cursor).unwrap();
            assert_eq!(outcome.cpu.machine_cycles, 1);
        }
        assert_eq!(game.cpu().pc, 0x0103);
        assert_eq!(game.cpu().sp, 0xFFFE);
        assert!(cursor.is_instruction_boundary());
        assert_eq!(game.timeline().cpu_t_cycles, 12);
    }

    #[test]
    fn microcoded_push_pop_and_reti_use_separate_stack_bus_cycles() {
        let mut bytes = rom(false);
        bytes[0x0100..0x0102].copy_from_slice(&[0xC5, 0xD1]); // PUSH BC; POP DE
        bytes[0x0102] = 0xD9; // RETI
        let mut game = GameBoy::from_rom(bytes, ModelSelection::Auto).unwrap();
        game.cpu_mut().set_bc(0x1234);
        let mut cursor = CpuMicroState::default();

        for _ in 0..4 { game.step_micro_op(&mut cursor).unwrap(); }
        assert_eq!(game.cpu().sp, 0xFFFC);
        assert_eq!(game.bus().read(0xFFFD), 0x12);
        assert_eq!(game.bus().read(0xFFFC), 0x34);

        for _ in 0..3 { game.step_micro_op(&mut cursor).unwrap(); }
        assert_eq!(game.cpu().de(), 0x1234);
        assert_eq!(game.cpu().sp, 0xFFFE);

        game.bus_mut().write(0xC100, 0x78);
        game.bus_mut().write(0xC101, 0x56);
        game.cpu_mut().sp = 0xC100;
        for _ in 0..4 { game.step_micro_op(&mut cursor).unwrap(); }
        assert_eq!(game.cpu().pc, 0x5678);
        assert_eq!(game.cpu().sp, 0xC102);
        assert!(game.cpu().ime);
        assert!(cursor.is_instruction_boundary());
    }

    #[test]
    fn instruction_step_reports_central_scheduler_dispatch_order() {
        let mut game = GameBoy::from_rom(rom(false), ModelSelection::Auto).unwrap();
        let outcome = game.step().unwrap();
        assert_eq!(outcome.scheduler.len, 6);
        assert_eq!(outcome.scheduler.phases, [
            SchedulerPhase::CpuExecution,
            SchedulerPhase::CpuClockDevices,
            SchedulerPhase::Video,
            SchedulerPhase::Audio,
            SchedulerPhase::Cartridge,
            SchedulerPhase::InterruptArbitration,
        ]);
        assert_eq!(outcome.clock.cpu_t_cycles, 4);
        assert_eq!(outcome.clock.cgb_dots, 4);
    }

    #[test]
    fn live_cpu_bus_samples_vram_before_the_t3_ppu_mode_transition() {
        let mut game = GameBoy::from_rom(rom(false), ModelSelection::Auto).unwrap();
        game.ppu.reset_for_boot();
        game.bus_mut().write(0xFF40, 0x91);
        MachineScheduler::advance_devices(&mut game.bus, &mut game.ppu, 77, 77);
        assert_eq!(game.ppu().dot(), 77);
        assert_eq!(game.ppu().mode(), crate::PpuMode::OamSearch);

        game.bus_mut().write(0x8000, 0x5A);
        let mut live = LiveClockBus::new(&mut game.bus, &mut game.ppu, false);
        let sampled = live.read8(0x8000);
        assert_eq!(sampled, 0x5A, "VRAM is still accessible at the start of T3");
        live.tick(4);
        let (t_cycles, dots, _, _) = live.into_parts();

        assert_eq!(t_cycles, 4);
        assert_eq!(dots, 4);
        assert_eq!(game.ppu().dot(), 81);
        assert_eq!(game.ppu().mode(), crate::PpuMode::Transfer);
        assert_eq!(game.bus().cpu_read(0x8000), 0xFF, "the same access is blocked after mode 3 begins");
    }

    #[test]
    fn illegal_opcode_fetch_finishes_its_live_machine_cycle_before_returning_error() {
        let mut bytes = rom(false);
        bytes[0x0100] = 0xD3; // illegal SM83 opcode
        let mut game = GameBoy::from_rom(bytes, ModelSelection::Auto).unwrap();
        let initial_dot = game.ppu().dot();

        assert!(game.step().is_err());

        assert_eq!(game.timeline().cpu_t_cycles, 4);
        assert_eq!(game.timeline().cgb_dots, 4);
        assert_eq!(game.ppu().dot(), (initial_dot + 4) % 456);
        assert_eq!(game.cpu().pc, 0x0101);
    }

    #[test]
    fn live_cpu_write_starts_oam_dma_at_t3_not_at_machine_cycle_start() {
        let mut bytes = rom(false);
        bytes[0x0100] = 0x77; // LD (HL),A
        let mut game = GameBoy::from_rom(bytes, ModelSelection::Auto).unwrap();
        game.cpu_mut().set_hl(0xFF46);
        game.cpu_mut().a = 0xC0;

        let outcome = game.step().unwrap();

        assert_eq!(outcome.clock.cpu_t_cycles, 8);
        assert_eq!(outcome.bus.timed_iter().map(|(offset, _)| offset).collect::<Vec<_>>(), vec![3, 7]);
        assert_eq!(
            game.bus().dma_cycles_remaining(),
            638,
            "only the two T-cycles after the T3 FF46 write may elapse in this machine cycle",
        );
    }

    #[test]
    fn scheduler_advances_timer_at_each_t_cycle_boundary() {
        let mut game = GameBoy::from_rom(rom(false), ModelSelection::Auto).unwrap();
        game.bus_mut().write(0xFF04, 0);
        game.bus_mut().write(0xFF05, 0);
        game.bus_mut().write(0xFF07, 0b101);

        MachineScheduler::advance_devices(&mut game.bus, &mut game.ppu, 15, 15);
        assert_eq!(game.bus().read(0xFF05), 0);
        assert_eq!(game.timeline().cpu_t_cycles, 0, "direct scheduler test must not mutate the outer timeline");

        MachineScheduler::advance_devices(&mut game.bus, &mut game.ppu, 1, 1);
        assert_eq!(game.bus().read(0xFF05), 1, "TIMA increments on the falling divider edge at T-cycle 16");
        assert_eq!(game.ppu().dot(), 421, "each normal-speed T-cycle also advances one LCD dot");
    }

    #[test]
    fn scheduler_interleaves_double_speed_cpu_ticks_with_half_rate_lcd_dots() {
        let mut game = GameBoy::from_rom(rom(true), ModelSelection::Auto).unwrap();
        game.bus_mut().write(0xFF04, 0);
        game.bus_mut().write(0xFF05, 0);
        game.bus_mut().write(0xFF07, 0b101);
        game.bus_mut().write(0xFF4D, 1);
        assert!(game.bus_mut().handle_stop());
        let initial_dot = game.ppu().dot();

        MachineScheduler::advance_devices(&mut game.bus, &mut game.ppu, 4, 2);

        assert_eq!(game.bus().read(0xFF05), 0);
        assert_eq!(game.ppu().dot(), initial_dot + 2);
    }

    #[test]
    fn hblank_dma_begins_and_consumes_cycles_inside_the_same_scheduler_slice() {
        let mut game = GameBoy::from_rom(rom(true), ModelSelection::Auto).unwrap();
        game.ppu.reset_for_boot();
        game.bus_mut().write(0xFF40, 0x91);
        game.bus_mut().write(0xFF51, 0xC0);
        game.bus_mut().write(0xFF52, 0x00);
        game.bus_mut().write(0xFF53, 0x00);
        game.bus_mut().write(0xFF54, 0x00);
        game.bus_mut().write(0xFF55, 0x80); // one 16-byte HBlank DMA block

        MachineScheduler::advance_devices(&mut game.bus, &mut game.ppu, 251, 251);
        assert_eq!(game.ppu().dot(), 251);
        assert_eq!(game.bus().hdma_cycles_remaining(), 0);

        // Dot 252 enters HBlank on the second T-cycle. The remaining two
        // T-cycles of this same four-cycle slice must already consume DMA time.
        MachineScheduler::advance_devices(&mut game.bus, &mut game.ppu, 4, 4);
        assert_eq!(game.ppu().dot(), 255);
        assert_eq!(game.bus().hdma_cycles_remaining(), 30);
    }

    #[test]
    fn machine_timeline_accumulates_real_clock_domains_and_survives_save_load() {
        let mut game = GameBoy::from_rom(rom(false), ModelSelection::Auto).unwrap();
        let first = game.step().unwrap();
        assert_eq!(first.timeline.cpu_t_cycles, 4);
        assert_eq!(first.timeline.cgb_dots, 4);
        assert_eq!(first.timeline.steps, 1);
        assert_eq!(first.timeline.frames_completed, 0);

        game.run_for_master_dots(64).unwrap();
        let expected = game.timeline();
        assert!(expected.cpu_t_cycles >= expected.cgb_dots);
        assert!(expected.steps > game.cpu().instructions,
            "multi-cycle instructions must dispatch the machine scheduler between micro-operations");
        let state = game.save_state().unwrap();

        game.step().unwrap();
        game.load_state(&state).unwrap();
        assert_eq!(game.timeline(), expected);
    }

    #[test]
    fn stop_finishes_its_fetch_cycle_then_freezes_emulated_time() {
        let mut bytes = rom(false);
        bytes[0x100..0x102].copy_from_slice(&[0x10, 0x00]);
        let mut game = GameBoy::from_rom(bytes, ModelSelection::Auto).unwrap();

        let outcome = game.step().unwrap();
        assert!(outcome.clock.oscillator_stopped);
        assert_eq!(outcome.clock.cpu_t_cycles, 4);
        assert_eq!(outcome.clock.cgb_dots, 4);
        assert_eq!(outcome.timeline.steps, 1);
        assert_eq!(outcome.timeline.cpu_t_cycles, 4);
        assert_eq!(outcome.timeline.cgb_dots, 4);
        assert!(!game.run_for_master_dots(64).unwrap());
        assert!(!game.run_for_machine_cycles(16).unwrap());
        assert_eq!(game.timeline().steps, 3);
        assert_eq!(game.timeline().cpu_t_cycles, 4);
        assert_eq!(game.timeline().cgb_dots, 4);
    }

    #[test] fn one_machine_steps_cpu_timer_and_ppu_together() {
        let mut gb=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        let first=gb.step().unwrap();
        assert_eq!(first.machine_cycles,1);
        assert_eq!(gb.cpu().pc,0x101);
        assert_eq!(gb.ppu().dot(),409);
        assert_eq!(gb.bus().read(0xFF04),0xAB);
    }
    #[test] fn unrelated_interrupt_does_not_wake_cpu_from_stop() {
        let mut bytes=rom(false);bytes[0x100..0x102].copy_from_slice(&[0x10,0x00]);
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        gb.step().unwrap();assert!(gb.cpu().is_stopped());
        gb.bus_mut().write(0xFFFF,0x04);gb.cpu_mut().ime=true;
        gb.request_interrupt(2);
        assert_eq!(gb.step().unwrap().machine_cycles,0);
        assert!(gb.cpu().is_stopped());
    }
    #[test] fn joypad_press_does_not_bypass_halt_interrupt_enable_mask() {
        let mut bytes=rom(false);bytes[0x100..0x102].copy_from_slice(&[0x76,0x00]);
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        gb.bus_mut().write(0xFF00,0x10);
        gb.step().unwrap();assert!(gb.cpu().is_halted());
        gb.set_button(JoypadButton::A,true);
        assert!(gb.cpu().is_halted());
        gb.step().unwrap();assert!(gb.cpu().is_halted());
        gb.bus_mut().write(0xFFFF,0x10);
        gb.step().unwrap();assert!(!gb.cpu().is_halted());assert_eq!(gb.cpu().pc,0x102);
    }
    #[test] fn joypad_press_wakes_the_cpu_from_stop() {
        let mut bytes=rom(false);bytes[0x100..0x104].copy_from_slice(&[0x10,0x00,0x00,0x00]);
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        gb.step().unwrap();assert!(gb.cpu().is_stopped());assert_eq!(gb.ppu().dot(),409);
        assert_eq!(gb.step().unwrap().machine_cycles,0);assert_eq!(gb.ppu().dot(),409);
        gb.set_button(JoypadButton::A,true);
        assert!(!gb.cpu().is_stopped());
        gb.step().unwrap();assert_eq!(gb.cpu().pc,0x103);assert_eq!(gb.ppu().dot(),413);
    }
    #[test] fn master_dot_runner_keeps_the_same_lcd_time_in_cgb_double_speed() {
        let mut normal=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        let mut cgb=GameBoy::from_rom(rom(true),ModelSelection::Auto).unwrap();
        cgb.bus_mut().write(0xFF4D,1);assert!(cgb.bus_mut().handle_stop());
        let normal_start=u32::from(normal.ppu().line())*456+u32::from(normal.ppu().dot());
        let cgb_start=u32::from(cgb.ppu().line())*456+u32::from(cgb.ppu().dot());
        assert!(!normal.run_for_master_dots(440).unwrap());
        assert!(!cgb.run_for_master_dots(440).unwrap());
        let frame_dots=154*456;
        let normal_end=u32::from(normal.ppu().line())*456+u32::from(normal.ppu().dot());
        let cgb_end=u32::from(cgb.ppu().line())*456+u32::from(cgb.ppu().dot());
        assert_eq!((normal_end+frame_dots-normal_start)%frame_dots,440);
        assert_eq!((cgb_end+frame_dots-cgb_start)%frame_dots,440);
    }
    #[test] fn bounded_cycle_runner_advances_lcd_off_games_without_spinning() {
        let mut gb=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        gb.bus_mut().write(0xFF40,0);
        let before=gb.cpu().instructions;
        assert!(!gb.run_for_machine_cycles(128).unwrap());
        assert!(gb.cpu().instructions>before);
        assert_eq!(gb.ppu().dot(),0);
    }
    #[test] fn integrated_machine_reaches_vblank_with_a_real_instruction_loop() {
        let mut gb=GameBoy::from_rom(rom(false),ModelSelection::Auto).unwrap();
        assert!(gb.run_until_frame(20_000).unwrap());
        assert_eq!(gb.ppu().frame_count(),1);
        assert_eq!(gb.ppu().line(),144);
    }
    #[test] fn cgb_stop_switches_speed_and_halves_ppu_dots_per_t_cycle() {
        let mut bytes=rom(true);
        bytes[0x100..0x108].copy_from_slice(&[0x3E,0x01,0xE0,0x4D,0x10,0x00,0x00,0x00]);
        let mut gb=GameBoy::from_rom(bytes,ModelSelection::Auto).unwrap();
        gb.step().unwrap();gb.step().unwrap();
        let before=gb.ppu().dot();
        gb.step().unwrap();
        assert!(gb.double_speed());
        let after=gb.ppu().dot();
        assert_eq!(after-before,4);
        gb.step().unwrap();
        assert_eq!(gb.ppu().dot()-after,2);
    }
}

#[cfg(test)]
mod scheduler_arbitration_tests {
    use super::*;

    fn test_cartridge() -> Cartridge {
        let mut rom = vec![0; 0x8000];
        rom[0x147] = 0;
        rom[0x148] = 0;
        rom[0x149] = 0;
        Cartridge::from_bytes(rom).unwrap()
    }

    #[test]
    fn timer_and_vblank_requests_are_committed_together_on_one_t_cycle() {
        let mut bus = MemoryBus::new(HardwareMode::Dmg, test_cartridge());
        let mut ppu = Ppu::new();

        bus.write(0xFF40, 0x80);
        assert!(!ppu.tick(&mut bus, 456 * 143 + 455));
        assert_eq!(ppu.line(), 143);
        assert_eq!(ppu.dot(), 455);

        // Arrange for the timer's delayed overflow reload to happen on the
        // exact T-cycle that advances the PPU from line 143 into VBlank.
        bus.write(0xFF04, 0);
        bus.write(0xFF06, 0xA7);
        bus.write(0xFF05, 0xFF);
        bus.write(0xFF07, 0x05);
        bus.tick(16);
        bus.tick(3);
        assert_eq!(bus.read(0xFF05), 0);
        assert_eq!(bus.interrupt_flags() & 0x04, 0);
        bus.write(0xFF0F, 0);

        assert!(MachineScheduler::advance_t_cycle(&mut bus, &mut ppu, true));
        assert_eq!(bus.interrupt_flags() & 0x05, 0x05);
        assert_eq!(bus.read(0xFF05), 0xA7);
    }

    #[test]
    fn live_scheduler_completes_oam_dma_in_320_dots_at_cgb_double_speed() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cartridge());
        bus.write(0xFF4D,1);
        assert!(bus.handle_stop());
        for index in 0..0xA0u16 {
            bus.write(0xC000+index,(index as u8)^0x3C);
        }
        bus.write(0xFE9F,0xEE);
        bus.write(0xFF46,0xC0);
        let mut ppu=Ppu::new();

        for cycle in 0..639u32 {
            let advance_dot=cycle&1!=0;
            MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,advance_dot);
        }
        assert_eq!(bus.dma_cycles_remaining(),1);
        assert_eq!(bus.read(0xFE9E),0x9E^0x3C);
        assert_eq!(bus.read(0xFE9F),0xEE);

        // T-cycle 640 is the 320th LCD dot in double speed.
        MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,true);
        assert_eq!(bus.dma_cycles_remaining(),0);
        assert_eq!(bus.read(0xFE9F),0x9F^0x3C);
    }

    #[test]
    fn gdma_finishes_before_the_bg_fetcher_samples_the_tile_row() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cartridge());
        let mut ppu=Ppu::new();
        bus.write(0xFF40,0x91);
        bus.write(0xFF42,7); // Pixel row 0 reads tile row 7.
        bus.write(0x9800,0);
        bus.write(0xFF68,0x82); // BG palette 0, color 1.
        bus.write(0xFF69,0xE0);
        bus.write(0xFF69,0x03);
        ppu.tick(&mut bus,48); // Finish most of mode 2 before starting GDMA.
        assert_eq!(ppu.dot(),48);
        bus.write(0xC00E,0xFF);
        bus.write(0xC00F,0x00); // The final two DMA bytes form a color-1 row.

        bus.write(0xFF51,0xC0);
        bus.write(0xFF52,0);
        bus.write(0xFF53,0);
        bus.write(0xFF54,0);
        bus.write(0xFF55,0); // One 32-dot General DMA block.
        assert!(bus.cpu_stalled());

        for _ in 0..32 {
            MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,true);
        }

        assert_eq!(bus.hdma_cycles_remaining(),0);
        assert_eq!(ppu.dot(),80,"DMA finishes before mode-3 tile fetch begins");
        ppu.tick(&mut bus,173);
        assert_eq!(ppu.mode(),crate::PpuMode::HBlank);
        assert_eq!(ppu.framebuffer()[0],bus.ppu_palette_color(false,0,1),
            "the BG FIFO samples the completed DMA row during mode 3");
    }

    #[test]
    fn oam_dma_commits_after_same_dot_obj_oam_sample() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cartridge());
        let mut ppu=Ppu::new();
        bus.write(0xFF40,0x93);
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFE02,0); // Selected sprite initially references tile 0.
        bus.write(0xFE03,0);
        bus.write(0xFF6A,0x82);
        bus.write(0xFF6B,0xE0);
        bus.write(0xFF6B,0x03);
        bus.write(0x8000,0xFF); // Tile 0 produces OBJ color 1.
        bus.write(0x8020,0x00); // Tile 2 is transparent.
        bus.write(0x8021,0x00);
        ppu.tick(&mut bus,81); // Finish mode 2 and enter early mode 3.
        assert_eq!(ppu.selected_sprite_count(),1);

        // DMA's third byte (OAM tile index) is due on the same dot that
        // the OBJ fetcher samples OAM. The PPU owns that leading-edge sample;
        // OAM DMA commits its byte at the trailing edge of the dot.
        for (offset,value) in [16u8,8,2,0].into_iter().enumerate() {
            bus.write(0xC000+offset as u16,value);
        }
        bus.write(0xFF46,0xC0);
        for _ in 0..12 {
            MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,true);
        }

        assert_eq!(bus.ppu_read_oam_for_sprite_fetch(2),2,
            "the DMA byte must be committed after the same-dot PPU sample");
        assert_eq!(ppu.obj_fetch_address(),0x8000,
            "the active OBJ fetch must retain the tile sampled before the trailing-edge DMA write");
        for _ in 0..11 {
            MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,true);
        }
        assert_eq!(ppu.framebuffer()[0],bus.ppu_palette_color(true,0,1),
            "the current OBJ fetch uses the pre-DMA tile while subsequent fetches may see the new OAM byte");
    }

    #[test]
    fn oam_dma_tile_committed_on_an_earlier_dot_is_seen_by_obj_fetch() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cartridge());
        let mut ppu=Ppu::new();
        bus.write(0xFF40,0x93);
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFE02,0);
        bus.write(0xFE03,0);
        bus.write(0x8000,0xFF); // Tile 0 is opaque.
        bus.write(0x8020,0x00); // Tile 2 is transparent.
        bus.write(0x8021,0x00);
        for (offset,value) in [16u8,8,2,0].into_iter().enumerate() {
            bus.write(0xC000+offset as u16,value);
        }

        ppu.tick(&mut bus,64); // The sprite has already been selected in mode 2.
        bus.write(0xFF46,0xC0);
        for _ in 0..12 {
            MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,true);
        }
        assert_eq!(bus.ppu_read_oam_for_sprite_fetch(2),2,
            "the tile-index DMA byte commits on an earlier dot");
        for _ in 0..16 {
            MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,true);
        }
        assert_eq!(ppu.dot(),92);
        MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,true);
        assert!(ppu.obj_fetch_active());
        assert_eq!(ppu.obj_fetch_address(),0x8020,
            "the OBJ fetch samples the tile committed on the preceding dot");
    }

    #[test]
    fn gdma_commits_obj_tile_byte_before_same_dot_sprite_fetch() {
        let mut bus=MemoryBus::new(HardwareMode::Cgb,test_cartridge());
        let mut ppu=Ppu::new();
        bus.write(0xFF40,0x93);
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFE02,0);
        bus.write(0xFE03,0);
        bus.write(0xFF6A,0x82); // OBJ palette 0, color 1.
        bus.write(0xFF6B,0xE0);
        bus.write(0xFF6B,0x03);
        bus.write(0xC000,0xFF); // DMA supplies tile row low byte.
        bus.write(0xC001,0x00); // High byte leaves pixels at color 1.
        ppu.tick(&mut bus,92);
        assert_eq!(ppu.dot(),92);

        bus.write(0xFF51,0xC0);
        bus.write(0xFF52,0);
        bus.write(0xFF53,0);
        bus.write(0xFF54,0);
        bus.write(0xFF55,0); // One GDMA block; first byte lands on dot 93.

        // The DMA write is dispatched before PPU fetch on each shared dot.
        for _ in 0..13 {
            MachineScheduler::advance_t_cycle(&mut bus,&mut ppu,true);
        }
        assert_eq!(bus.hdma_cycles_remaining(),19);
        assert_eq!(bus.ppu_read_vram(0,0x8000),0xFF);
        assert_eq!(
            ppu.framebuffer()[0],
            bus.ppu_palette_color(true,0,1),
            "OBJ low-byte fetch on dot 93 must observe the GDMA byte committed on that same edge",
        );
    }

    #[test]
    fn device_interrupt_requests_win_over_same_edge_if_clear() {
        let mut bus = MemoryBus::new(HardwareMode::Dmg, test_cartridge());
        let mut ppu = Ppu::new();
        bus.write(0xFF04, 0);
        bus.write(0xFF06, 0x42);
        bus.write(0xFF05, 0xFF);
        bus.write(0xFF07, 0x05);
        bus.tick(16);
        bus.tick(3);
        assert_eq!(bus.read(0xFF05), 0);
        assert_eq!(bus.interrupt_flags() & 0x04, 0);
        bus.write(0xFF0F, 0);
        MachineScheduler::advance_t_cycle(&mut bus, &mut ppu, false);
        assert_eq!(bus.interrupt_flags() & 0x04, 0x04);
    }
}