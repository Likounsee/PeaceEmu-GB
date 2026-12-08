//! Cycle-counted SM83 CPU core (one machine cycle = four T-cycles).
use serde::{Deserialize, Serialize};
use crate::MemoryBus;

/// CPU bus interface. `tick` reports elapsed CPU T-cycles; the production
/// machine scheduler interleaves CPU-clocked and dot-clocked devices at those
/// boundaries. A memory access is still issued at the start of its machine-cycle
/// micro-operation, not at a modeled individual T-cycle bus phase.
pub trait CpuBus {
    fn read8(&mut self, address: u16) -> u8;
    fn write8(&mut self, address: u16, value: u8);
    fn tick(&mut self, _t_cycles: u32) {}
    /// Interrupt lines visible to the CPU core; hardware buses may defer service during DMA.
    fn pending_interrupts(&mut self) -> u8 { self.read8(0xFFFF) & self.read8(0xFF0F) & 0x1F }
    /// Acknowledge an interrupt in the interrupt controller, not through a blocked CPU bus write.
    fn acknowledge_interrupt(&mut self, bit: u8) {
        let flags = self.read8(0xFF0F);
        self.write8(0xFF0F, flags & !(1 << bit));
    }
    fn stop(&mut self) -> bool { false }
    fn stalled(&self) -> bool { false }
}
impl CpuBus for MemoryBus {
    #[inline] fn read8(&mut self, address: u16) -> u8 { self.cpu_read(address) }
    #[inline] fn write8(&mut self, address: u16, value: u8) { self.cpu_write(address, value); }
    #[inline] fn tick(&mut self, t_cycles: u32) { MemoryBus::tick(self, t_cycles); }
    #[inline] fn pending_interrupts(&mut self) -> u8 { self.cpu_pending_interrupts() }
    #[inline] fn acknowledge_interrupt(&mut self, bit: u8) { self.acknowledge_interrupt(bit); }
    #[inline] fn stop(&mut self) -> bool { self.handle_stop() }
    #[inline] fn stalled(&self) -> bool { self.cpu_stalled() }
}

const Z: u8 = 0x80;
const N: u8 = 0x40;
const H: u8 = 0x20;
const C: u8 = 0x10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuFault { IllegalOpcode { pc: u16, opcode: u8 } }
impl core::fmt::Display for CpuFault { fn fmt(&self,f:&mut core::fmt::Formatter<'_>)->core::fmt::Result { match self { Self::IllegalOpcode{pc,opcode}=>write!(f,"illegal SM83 opcode 0x{opcode:02X} at 0x{pc:04X}") } } }
impl std::error::Error for CpuFault {}

/// Resumable execution cursor for the cycle-stepped CPU API.
///
/// Keep this alongside a machine save state when using step_micro_op; the
/// regular instruction-at-a-time API does not use or mutate this cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CpuMicroState {
    phase: CpuMicroPhase,
}

impl CpuMicroState {
    /// True when the CPU is between instructions and ready to fetch an opcode.
    pub fn is_instruction_boundary(&self) -> bool {
        matches!(self.phase, CpuMicroPhase::Fetch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
enum CpuMicroPhase {
    #[default]
    Fetch,
    Immediate8 { opcode: u8 },
    Immediate8ToHl,
    ReadHlToRegister { register: u8 },
    ReadHlForAlu { operation: u8 },
    WriteHl { value: u8 },
    ModifyHl { decrement: bool },
    WriteHlModified { value: u8 },
    Immediate16Low,
    Immediate16High { low: u8 },
    JumpInternal { target: u16 },
    LoadPairLow { pair: u8 },
    LoadPairHigh { pair: u8, low: u8 },
    ReadIndirectA { address: u16, hl_delta: i8 },
    WriteIndirectA { address: u16, value: u8, hl_delta: i8 },
    CallImmediateLow { condition: Option<u8> },
    CallImmediateHigh { low: u8, condition: Option<u8> },
    CallInternal { target: u16 },
    CallPushHigh { target: u16, return_address: u16 },
    CallPushLow { target: u16, return_address: u16 },
    RetConditionInternal { condition: u8, reti: bool },
    RetReadLow { reti: bool },
    RetReadHigh { low: u8, reti: bool },
    RetInternal { target: u16, reti: bool },
    PushInternal { value: u16 },
    PushHigh { value: u16 },
    PushLow { value: u16 },
    PopLow { pair: u8 },
    PopHigh { pair: u8, low: u8 },
    ConditionalJumpLow { condition: u8 },
    ConditionalJumpHigh { low: u8, condition: u8 },
    RstInternal { target: u16 },
    RstPushHigh { target: u16, return_address: u16 },
    RstPushLow { target: u16, return_address: u16 },
    AbsoluteAddressLow { is_read: bool },
    AbsoluteAddressHigh { low: u8, is_read: bool },
    AbsoluteReadA { address: u16 },
    AbsoluteWriteA { address: u16, value: u8 },
    RelativeOffset { condition: Option<u8> },
    RelativeJumpInternal { target: u16 },
    InterruptInternal { vector: u16, return_address: u16 },
    InterruptPushHigh { vector: u16, return_address: u16 },
    InterruptPushLow { vector: u16, return_address: u16 },
    InterruptVector { vector: u16 },
    CbOpcode,
    CbReadHl { opcode: u8 },
    CbWriteHl { value: u8 },
    AddHlInternal { pair: u8 },
    IncDecPairInternal { pair: u8, decrement: bool },
    ImmediateAlu { operation: u8 },
    HighPageImmediate { is_read: bool },
    HighPageC { is_read: bool },
    AddSpOffset { to_hl: bool },
    AddSpInternal { to_hl: bool, offset: u8 },
    AddSpCommit { to_hl: bool, offset: u8 },
    LoadSpFromHl,
    StoreSpAddressLow,
    StoreSpAddressHigh { low: u8 },
    StoreSpLow { address: u16, value: u16 },
    StoreSpHigh { address: u16, value: u16 },
}

/// Result of advancing the CPU by one micro-operation.
///
/// AtomicFallback explicitly identifies instructions that still use the
/// legacy whole-instruction executor; callers must not treat those as one cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuMicroStepKind {
    MicroOperation,
    InstructionRetired,
    AtomicFallback,
    Stalled,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuMicroStepOutcome {
    pub kind: CpuMicroStepKind,
    /// Machine cycles consumed by this call. Atomic fallbacks may consume > 1.
    pub machine_cycles: u8,
}

/// Sharp LR35902/SM83 register and execution state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sm83 {
    pub a: u8, pub f: u8, pub b: u8, pub c: u8, pub d: u8, pub e: u8, pub h: u8, pub l: u8,
    pub sp: u16, pub pc: u16,
    pub ime: bool,
    ime_delay: u8,
    halted: bool,
    stopped: bool,
    halt_bug: bool,
    pub instructions: u64,
}
impl Default for Sm83 {
    fn default() -> Self {
        Self { a:0x01, f:0xB0, b:0x00, c:0x13, d:0x00, e:0xD8, h:0x01, l:0x4D,
            sp:0xFFFE, pc:0x0100, ime:false, ime_delay:0, halted:false, stopped:false,
            halt_bug:false, instructions:0 }
    }
}
impl Sm83 {
    pub fn new() -> Self { Self::default() }
    pub fn new_for_mode(mode: crate::HardwareMode) -> Self {
        match mode {
            crate::HardwareMode::Dmg => Self::new(),
            // The CGB boot ROM hands off with CGB CPU signatures even when
            // the cartridge is monochrome-only; DE/HL retain compatibility values.
            crate::HardwareMode::CgbCompatibility => Self {
                a:0x11, f:0x80, b:0, c:0, d:0, e:0x08, h:0, l:0x7C,
                sp:0xFFFE, pc:0x0100, ime:false, ime_delay:0, halted:false,
                stopped:false, halt_bug:false, instructions:0
            },
            crate::HardwareMode::Cgb => Self {
                a:0x11, f:0x80, b:0, c:0, d:0xFF, e:0x56, h:0, l:0x0D,
                sp:0xFFFE, pc:0x0100, ime:false, ime_delay:0, halted:false,
                stopped:false, halt_bug:false, instructions:0
            },
            // The AGB CGB system-ROM handoff has a distinct register signature.
            // In DMG compatibility mode, the boot-ROM analysis leaves B/F/H/L
            // undocumented; use deterministic zeroes for the unknown registers.
            crate::HardwareMode::GbaCompatibilityDmg => Self {
                a:0x11, f:0x00, b:0x00, c:0x00, d:0x00, e:0x08, h:0x00, l:0x00,
                sp:0xFFFE, pc:0x0100, ime:false, ime_delay:0, halted:false,
                stopped:false, halt_bug:false, instructions:0
            },
            // AGB CGB mode: A=11, F=0, BC=0100, DE=0056, HL=000D.
            crate::HardwareMode::GbaCompatibilityCgb => Self {
                a:0x11, f:0x00, b:0x01, c:0x00, d:0x00, e:0x56, h:0x00, l:0x0D,
                sp:0xFFFE, pc:0x0100, ime:false, ime_delay:0, halted:false,
                stopped:false, halt_bug:false, instructions:0
            },
        }
    }

    pub fn with_boot_rom() -> Self {
        Self { a:0, f:0, b:0, c:0, d:0, e:0, h:0, l:0, sp:0, pc:0,
            ime:false, ime_delay:0, halted:false, stopped:false, halt_bug:false, instructions:0 }
    }
    #[inline] pub fn af(&self)->u16 { u16::from_be_bytes([self.a,self.f & 0xF0]) }
    #[inline] pub fn bc(&self)->u16 { u16::from_be_bytes([self.b,self.c]) }
    #[inline] pub fn de(&self)->u16 { u16::from_be_bytes([self.d,self.e]) }
    #[inline] pub fn hl(&self)->u16 { u16::from_be_bytes([self.h,self.l]) }
    #[inline] pub fn set_af(&mut self,v:u16) { let [a,f]=v.to_be_bytes(); self.a=a; self.f=f&0xF0; }
    #[inline] pub fn set_bc(&mut self,v:u16) { [self.b,self.c]=v.to_be_bytes(); }
    #[inline] pub fn set_de(&mut self,v:u16) { [self.d,self.e]=v.to_be_bytes(); }
    #[inline] pub fn set_hl(&mut self,v:u16) { [self.h,self.l]=v.to_be_bytes(); }
    pub fn is_halted(&self)->bool { self.halted }
    pub(crate) fn is_valid(&self)->bool { self.f&0x0F==0&&self.ime_delay<=2&&!(self.halted&&self.stopped) }
    pub fn is_stopped(&self)->bool { self.stopped }
    pub(crate) fn wake_from_stop(&mut self) { self.stopped=false; }
    pub fn wake(&mut self) { self.halted=false; self.stopped=false; }

    /// Execute one instruction or service one interrupt. Returns machine cycles.
    pub fn step<B:CpuBus>(&mut self,bus:&mut B)->Result<u8,CpuFault> {
        // STOP halts the oscillator even if a DMA stall was already pending.
        // Host input explicitly wakes the CPU before the next step.
        if self.stopped { return Ok(0); }
        if bus.stalled() { bus.tick(4); return Ok(1); }
        let pending=bus.pending_interrupts();
        if pending != 0 { self.halted=false; }
        if self.ime && pending != 0 {
            let bit=pending.trailing_zeros() as u8;
            self.ime=false; self.ime_delay=0;
            bus.acknowledge_interrupt(bit);
            self.push(bus,self.pc);
            self.pc=0x40 + u16::from(bit)*8;
            bus.tick(20);
            return Ok(5);
        }
        if self.halted { bus.tick(4); return Ok(1); }
        let pc=self.pc;
        let opcode=self.fetch8(bus);
        self.instructions=self.instructions.wrapping_add(1);
        let cycles=if opcode==0xCB { let cb_opcode=self.fetch8(bus); self.exec_cb(bus,cb_opcode) } else { self.exec(bus,opcode,pc)? };
        if self.ime_delay>0 { self.ime_delay-=1; if self.ime_delay==0 { self.ime=true; } }
        // The STOP fetch machine cycle completes before the oscillator halts.
        // Subsequent calls while stopped consume no clock.
        bus.tick(u32::from(cycles)*4);
        Ok(cycles)
    }

    /// Advance one resumable SM83 micro-operation.
    ///
    /// Migrated instruction families expose one resumable machine cycle per call:
    /// register operations, immediate/register and indirect loads/stores, ALU
    /// operations on (HL), INC/DEC (HL), 16-bit pair loads, absolute and relative
    /// jumps, CALL/RET/RETI, PUSH/POP, RST, absolute accumulator transfers,
    /// all CB-prefixed operations, STOP/HALT, 16-bit arithmetic, immediate ALU,
    /// high-page loads/stores, signed SP arithmetic and absolute SP stores.
    /// Remaining unmigrated opcodes still use the explicitly reported atomic
    /// fallback path. This API models machine-cycle boundaries, not individual
    /// T-cycle bus phases.
    pub fn step_micro_op<B: CpuBus>(
        &mut self,
        bus: &mut B,
        state: &mut CpuMicroState,
    ) -> Result<CpuMicroStepOutcome, CpuFault> {
        if self.stopped {
            return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::Stopped, machine_cycles: 0 });
        }
        // DMA may begin between two micro-operations of one instruction. Keep
        // the cursor untouched and clock the machine while the CPU is stalled.
        if bus.stalled() {
            bus.tick(4);
            return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::Stalled, machine_cycles: 1 });
        }

        if matches!(state.phase, CpuMicroPhase::Fetch) {
            let pending = bus.pending_interrupts();
            if pending != 0 { self.halted = false; }
            if self.ime && pending != 0 {
                let bit = pending.trailing_zeros() as u8;
                let vector = 0x40 + u16::from(bit) * 8;
                let return_address = self.pc;
                self.ime = false;
                self.ime_delay = 0;
                self.halted = false;
                bus.acknowledge_interrupt(bit);
                state.phase = CpuMicroPhase::InterruptInternal { vector, return_address };
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
            }
            if self.halted {
                // HALT idles one machine cycle at a time. A newly pending
                // interrupt above wakes the CPU before this branch is reached.
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
            }

            let instruction_pc = self.pc;
            let opcode = self.fetch8(bus);
            self.instructions = self.instructions.wrapping_add(1);

            // Instructions completed entirely by their opcode-fetch cycle.
            if opcode == 0x00
                || (opcode >= 0x40 && opcode <= 0x7F && opcode != 0x76 && ((opcode >> 3) & 7) != 6 && (opcode & 7) != 6)
                || ((0x80..=0xBF).contains(&opcode) && opcode & 7 != 6)
                || (opcode & 0xC7 == 0x04 && (opcode >> 3) & 7 != 6)
                || (opcode & 0xC7 == 0x05 && (opcode >> 3) & 7 != 6)
                || matches!(opcode, 0x07 | 0x0F | 0x17 | 0x1F | 0x27 | 0x2F | 0x37 | 0x3F | 0x76 | 0xF3 | 0xFB)
            {
                let cycles = self.exec(bus, opcode, instruction_pc)?;
                debug_assert_eq!(cycles, 1, "single-cycle micro-op classification drifted");
                self.retire_micro_instruction();
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 });
            }

            // LD rr,d16 is split into low/high immediate fetch cycles.
            if opcode & 0xCF == 0x01 {
                state.phase = CpuMicroPhase::LoadPairLow { pair: (opcode >> 4) & 3 };
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
            }

            // Indirect accumulator loads/stores, including HL post-increment/decrement.
            let indirect = match opcode {
                0x0A => Some((self.bc(), 0i8, true)),
                0x1A => Some((self.de(), 0, true)),
                0x2A => Some((self.hl(), 1, true)),
                0x3A => Some((self.hl(), -1, true)),
                0x02 => Some((self.bc(), 0, false)),
                0x12 => Some((self.de(), 0, false)),
                0x22 => Some((self.hl(), 1, false)),
                0x32 => Some((self.hl(), -1, false)),
                _ => None,
            };
            if let Some((address, hl_delta, is_read)) = indirect {
                state.phase = if is_read {
                    CpuMicroPhase::ReadIndirectA { address, hl_delta }
                } else {
                    CpuMicroPhase::WriteIndirectA { address, value: self.a, hl_delta }
                };
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
            }

            // LD r,d8 (excluding (HL), which requires a separate memory write).
            if opcode & 0xC7 == 0x06 && (opcode >> 3) & 7 != 6 {
                state.phase = CpuMicroPhase::Immediate8 { opcode };
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
            }

            if opcode == 0x36 {
                state.phase = CpuMicroPhase::Immediate8ToHl;
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
            }

            // Register/memory transfer and ALU forms that access (HL).
            if (0x40..=0x7F).contains(&opcode) && opcode != 0x76 {
                let destination = (opcode >> 3) & 7;
                let source = opcode & 7;
                if source == 6 {
                    state.phase = CpuMicroPhase::ReadHlToRegister { register: destination };
                    bus.tick(4);
                    return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
                }
                if destination == 6 {
                    state.phase = CpuMicroPhase::WriteHl { value: self.read_r(bus, source) };
                    bus.tick(4);
                    return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
                }
            }
            if (0x80..=0xBF).contains(&opcode) && opcode & 7 == 6 {
                state.phase = CpuMicroPhase::ReadHlForAlu { operation: (opcode >> 3) & 7 };
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
            }
            if opcode == 0x34 || opcode == 0x35 {
                state.phase = CpuMicroPhase::ModifyHl { decrement: opcode == 0x35 };
                bus.tick(4);
                return Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 });
            }

            match opcode {
                0x09 | 0x19 | 0x29 | 0x39 => {
                    state.phase = CpuMicroPhase::AddHlInternal { pair: (opcode >> 4) & 3 };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0x03 | 0x13 | 0x23 | 0x33 | 0x0B | 0x1B | 0x2B | 0x3B => {
                    state.phase = CpuMicroPhase::IncDecPairInternal {
                        pair: (opcode >> 4) & 3,
                        decrement: opcode & 0x08 != 0,
                    };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
                    state.phase = CpuMicroPhase::ImmediateAlu { operation: (opcode >> 3) & 7 };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xE0 | 0xF0 => {
                    state.phase = CpuMicroPhase::HighPageImmediate { is_read: opcode == 0xF0 };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xE2 | 0xF2 => {
                    state.phase = CpuMicroPhase::HighPageC { is_read: opcode == 0xF2 };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xE8 | 0xF8 => {
                    state.phase = CpuMicroPhase::AddSpOffset { to_hl: opcode == 0xF8 };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xF9 => {
                    state.phase = CpuMicroPhase::LoadSpFromHl;
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0x08 => {
                    state.phase = CpuMicroPhase::StoreSpAddressLow;
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0x18 => {
                    state.phase = CpuMicroPhase::RelativeOffset { condition: None };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0x20 | 0x28 | 0x30 | 0x38 => {
                    state.phase = CpuMicroPhase::RelativeOffset { condition: Some((opcode >> 3) & 3) };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xEA | 0xFA => {
                    state.phase = CpuMicroPhase::AbsoluteAddressLow { is_read: opcode == 0xFA };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xC2 | 0xCA | 0xD2 | 0xDA => {
                    state.phase = CpuMicroPhase::ConditionalJumpLow { condition: (opcode >> 3) & 3 };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xE9 => {
                    self.pc = self.hl();
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
                    state.phase = CpuMicroPhase::RstInternal { target: u16::from(opcode & 0x38) };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xC3 => {
                    state.phase = CpuMicroPhase::Immediate16Low;
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xCD => {
                    state.phase = CpuMicroPhase::CallImmediateLow { condition: None };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xC4 | 0xCC | 0xD4 | 0xDC => {
                    state.phase = CpuMicroPhase::CallImmediateLow {
                        condition: Some((opcode >> 3) & 3),
                    };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xC9 | 0xD9 => {
                    state.phase = CpuMicroPhase::RetReadLow { reti: opcode == 0xD9 };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xC0 | 0xC8 | 0xD0 | 0xD8 => {
                    state.phase = CpuMicroPhase::RetConditionInternal {
                        condition: (opcode >> 3) & 3,
                        reti: false,
                    };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xC5 | 0xD5 | 0xE5 | 0xF5 => {
                    state.phase = CpuMicroPhase::PushInternal {
                        value: self.rp2((opcode >> 4) & 3),
                    };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xC1 | 0xD1 | 0xE1 | 0xF1 => {
                    state.phase = CpuMicroPhase::PopLow { pair: (opcode >> 4) & 3 };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0xCB => {
                    state.phase = CpuMicroPhase::CbOpcode;
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                0x10 => {
                    // STOP is a two-byte, single-machine-cycle instruction: the
                    // padding byte is fetched in the opcode-fetch slice.
                    let _padding = self.fetch8(bus);
                    if !bus.stop() { self.stopped = true; }
                    self.retire_micro_instruction();
                    // Complete the current fetch cycle before STOP freezes
                    // the oscillator. A speed switch uses the pre-switch
                    // clock domain for this final part of the cycle.
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                _ => {
                    let cycles = self.exec(bus, opcode, instruction_pc)?;
                    self.retire_micro_instruction();
                    if !self.stopped { bus.tick(u32::from(cycles) * 4); }
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::AtomicFallback, machine_cycles: cycles })
                }
            }
        } else {
            let phase = state.phase;
            state.phase = CpuMicroPhase::Fetch;
            match phase {
                CpuMicroPhase::Immediate8 { opcode } => {
                    let value = self.fetch8(bus);
                    self.write_r(bus, (opcode >> 3) & 7, value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::Immediate8ToHl => {
                    let value = self.fetch8(bus);
                    state.phase = CpuMicroPhase::WriteHl { value };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::ReadHlToRegister { register } => {
                    let value = bus.read8(self.hl());
                    self.write_r(bus, register, value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::ReadHlForAlu { operation } => {
                    let value = bus.read8(self.hl());
                    self.alu(operation, value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::WriteHl { value } => {
                    bus.write8(self.hl(), value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::ModifyHl { decrement } => {
                    let value = bus.read8(self.hl());
                    let result = if decrement {
                        let result = value.wrapping_sub(1);
                        self.f = (self.f & C) | N | if result == 0 { Z } else { 0 }
                            | if value & 0x0F == 0 { H } else { 0 };
                        result
                    } else {
                        let result = value.wrapping_add(1);
                        self.f = (self.f & C) | if result == 0 { Z } else { 0 }
                            | if value & 0x0F == 0x0F { H } else { 0 };
                        result
                    };
                    state.phase = CpuMicroPhase::WriteHlModified { value: result };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::WriteHlModified { value } => {
                    bus.write8(self.hl(), value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::LoadPairLow { pair } => {
                    let low = self.fetch8(bus);
                    state.phase = CpuMicroPhase::LoadPairHigh { pair, low };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::LoadPairHigh { pair, low } => {
                    let high = self.fetch8(bus);
                    self.set_rp(pair, u16::from_le_bytes([low, high]));
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::ReadIndirectA { address, hl_delta } => {
                    self.a = bus.read8(address);
                    if hl_delta != 0 { self.set_hl(address.wrapping_add_signed(i16::from(hl_delta))); }
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::WriteIndirectA { address, value, hl_delta } => {
                    bus.write8(address, value);
                    if hl_delta != 0 { self.set_hl(address.wrapping_add_signed(i16::from(hl_delta))); }
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::Immediate16Low => {
                    let low = self.fetch8(bus);
                    state.phase = CpuMicroPhase::Immediate16High { low };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::Immediate16High { low } => {
                    let high = self.fetch8(bus);
                    let target = u16::from_le_bytes([low, high]);
                    state.phase = CpuMicroPhase::JumpInternal { target };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::JumpInternal { target } => {
                    self.pc = target;
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::ConditionalJumpLow { condition } => {
                    let low = self.fetch8(bus);
                    state.phase = CpuMicroPhase::ConditionalJumpHigh { low, condition };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::ConditionalJumpHigh { low, condition } => {
                    let high = self.fetch8(bus);
                    let target = u16::from_le_bytes([low, high]);
                    if self.condition(condition) {
                        state.phase = CpuMicroPhase::JumpInternal { target };
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                    } else {
                        self.retire_micro_instruction();
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                    }
                }
                CpuMicroPhase::RstInternal { target } => {
                    state.phase = CpuMicroPhase::RstPushHigh { target, return_address: self.pc };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::RstPushHigh { target, return_address } => {
                    self.sp = self.sp.wrapping_sub(1);
                    bus.write8(self.sp, (return_address >> 8) as u8);
                    state.phase = CpuMicroPhase::RstPushLow { target, return_address };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::RstPushLow { target, return_address } => {
                    self.sp = self.sp.wrapping_sub(1);
                    bus.write8(self.sp, return_address as u8);
                    self.pc = target;
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::AbsoluteAddressLow { is_read } => {
                    let low = self.fetch8(bus);
                    state.phase = CpuMicroPhase::AbsoluteAddressHigh { low, is_read };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::AbsoluteAddressHigh { low, is_read } => {
                    let high = self.fetch8(bus);
                    let address = u16::from_le_bytes([low, high]);
                    state.phase = if is_read {
                        CpuMicroPhase::AbsoluteReadA { address }
                    } else {
                        CpuMicroPhase::AbsoluteWriteA { address, value: self.a }
                    };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::AbsoluteReadA { address } => {
                    self.a = bus.read8(address);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::AbsoluteWriteA { address, value } => {
                    bus.write8(address, value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::InterruptInternal { vector, return_address } => {
                    state.phase = CpuMicroPhase::InterruptPushHigh { vector, return_address };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::InterruptPushHigh { vector, return_address } => {
                    self.sp = self.sp.wrapping_sub(1);
                    bus.write8(self.sp, (return_address >> 8) as u8);
                    state.phase = CpuMicroPhase::InterruptPushLow { vector, return_address };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::InterruptPushLow { vector, return_address } => {
                    self.sp = self.sp.wrapping_sub(1);
                    bus.write8(self.sp, return_address as u8);
                    state.phase = CpuMicroPhase::InterruptVector { vector };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::InterruptVector { vector } => {
                    self.pc = vector;
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::CbOpcode => {
                    let opcode = self.fetch8(bus);
                    let target = opcode & 7;
                    if target == 6 {
                        state.phase = CpuMicroPhase::CbReadHl { opcode };
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                    } else {
                        let value = self.read_r(bus, target);
                        if let Some(result) = self.apply_cb(opcode, value) {
                            self.write_r(bus, target, result);
                        }
                        self.retire_micro_instruction();
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                    }
                }
                CpuMicroPhase::CbReadHl { opcode } => {
                    let value = bus.read8(self.hl());
                    if let Some(result) = self.apply_cb(opcode, value) {
                        state.phase = CpuMicroPhase::CbWriteHl { value: result };
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                    } else {
                        self.retire_micro_instruction();
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                    }
                }
                CpuMicroPhase::CbWriteHl { value } => {
                    bus.write8(self.hl(), value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::AddHlInternal { pair } => {
                    let lhs = self.hl();
                    let rhs = self.rp(pair);
                    let (result, carry) = lhs.overflowing_add(rhs);
                    self.f = (self.f & Z)
                        | (if (lhs & 0x0FFF) + (rhs & 0x0FFF) > 0x0FFF { H } else { 0 })
                        | (if carry { C } else { 0 });
                    self.set_hl(result);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::IncDecPairInternal { pair, decrement } => {
                    let value = self.rp(pair).wrapping_add(if decrement { u16::MAX } else { 1 });
                    self.set_rp(pair, value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::ImmediateAlu { operation } => {
                    let value = self.fetch8(bus);
                    self.alu(operation, value);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::HighPageImmediate { is_read } => {
                    let offset = self.fetch8(bus);
                    let address = 0xFF00 | u16::from(offset);
                    state.phase = if is_read {
                        CpuMicroPhase::AbsoluteReadA { address }
                    } else {
                        CpuMicroPhase::AbsoluteWriteA { address, value: self.a }
                    };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::HighPageC { is_read } => {
                    let address = 0xFF00 | u16::from(self.c);
                    if is_read { self.a = bus.read8(address); }
                    else { bus.write8(address, self.a); }
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::AddSpOffset { to_hl } => {
                    let offset = self.fetch8(bus);
                    state.phase = if to_hl {
                        CpuMicroPhase::AddSpCommit { to_hl, offset }
                    } else {
                        CpuMicroPhase::AddSpInternal { to_hl, offset }
                    };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::AddSpInternal { to_hl, offset } => {
                    state.phase = CpuMicroPhase::AddSpCommit { to_hl, offset };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::AddSpCommit { to_hl, offset } => {
                    let sp = self.sp;
                    let unsigned = u16::from(offset);
                    let result = sp.wrapping_add_signed(i16::from(offset as i8));
                    self.f = (if (sp & 0x0F) + (unsigned & 0x0F) > 0x0F { H } else { 0 })
                        | (if (sp & 0x00FF) + (unsigned & 0x00FF) > 0x00FF { C } else { 0 });
                    if to_hl { self.set_hl(result); } else { self.sp = result; }
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::LoadSpFromHl => {
                    self.sp = self.hl();
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::StoreSpAddressLow => {
                    let low = self.fetch8(bus);
                    state.phase = CpuMicroPhase::StoreSpAddressHigh { low };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::StoreSpAddressHigh { low } => {
                    let high = self.fetch8(bus);
                    state.phase = CpuMicroPhase::StoreSpLow { address: u16::from_le_bytes([low, high]), value: self.sp };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::StoreSpLow { address, value } => {
                    bus.write8(address, value as u8);
                    state.phase = CpuMicroPhase::StoreSpHigh { address, value };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::StoreSpHigh { address, value } => {
                    bus.write8(address.wrapping_add(1), (value >> 8) as u8);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::RelativeOffset { condition } => {
                    let offset = self.fetch8(bus) as i8;
                    if condition.is_some_and(|code| !self.condition(code)) {
                        self.retire_micro_instruction();
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                    } else {
                        state.phase = CpuMicroPhase::RelativeJumpInternal {
                            target: self.pc.wrapping_add_signed(i16::from(offset)),
                        };
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                    }
                }
                CpuMicroPhase::RelativeJumpInternal { target } => {
                    self.pc = target;
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::CallImmediateLow { condition } => {
                    let low = self.fetch8(bus);
                    state.phase = CpuMicroPhase::CallImmediateHigh { low, condition };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::CallImmediateHigh { low, condition } => {
                    let high = self.fetch8(bus);
                    let target = u16::from_le_bytes([low, high]);
                    if condition.is_some_and(|code| !self.condition(code)) {
                        self.retire_micro_instruction();
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                    } else {
                        state.phase = CpuMicroPhase::CallInternal { target };
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                    }
                }
                CpuMicroPhase::CallInternal { target } => {
                    state.phase = CpuMicroPhase::CallPushHigh { target, return_address: self.pc };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::CallPushHigh { target, return_address } => {
                    let [high, _] = return_address.to_be_bytes();
                    self.sp = self.sp.wrapping_sub(1);
                    bus.write8(self.sp, high);
                    state.phase = CpuMicroPhase::CallPushLow { target, return_address };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::CallPushLow { target, return_address } => {
                    let [_, low] = return_address.to_be_bytes();
                    self.sp = self.sp.wrapping_sub(1);
                    bus.write8(self.sp, low);
                    self.pc = target;
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::RetConditionInternal { condition, reti } => {
                    if self.condition(condition) {
                        state.phase = CpuMicroPhase::RetReadLow { reti };
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                    } else {
                        self.retire_micro_instruction();
                        bus.tick(4);
                        Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                    }
                }
                CpuMicroPhase::RetReadLow { reti } => {
                    let low = bus.read8(self.sp);
                    self.sp = self.sp.wrapping_add(1);
                    state.phase = CpuMicroPhase::RetReadHigh { low, reti };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::RetReadHigh { low, reti } => {
                    let high = bus.read8(self.sp);
                    self.sp = self.sp.wrapping_add(1);
                    state.phase = CpuMicroPhase::RetInternal {
                        target: u16::from_le_bytes([low, high]),
                        reti,
                    };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::RetInternal { target, reti } => {
                    self.pc = target;
                    if reti { self.ime = true; self.ime_delay = 0; }
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::PushInternal { value } => {
                    state.phase = CpuMicroPhase::PushHigh { value };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::PushHigh { value } => {
                    self.sp = self.sp.wrapping_sub(1);
                    bus.write8(self.sp, (value >> 8) as u8);
                    state.phase = CpuMicroPhase::PushLow { value };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::PushLow { value } => {
                    self.sp = self.sp.wrapping_sub(1);
                    bus.write8(self.sp, value as u8);
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::PopLow { pair } => {
                    let low = bus.read8(self.sp);
                    self.sp = self.sp.wrapping_add(1);
                    state.phase = CpuMicroPhase::PopHigh { pair, low };
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::MicroOperation, machine_cycles: 1 })
                }
                CpuMicroPhase::PopHigh { pair, low } => {
                    let high = bus.read8(self.sp);
                    self.sp = self.sp.wrapping_add(1);
                    self.set_rp2(pair, u16::from_le_bytes([low, high]));
                    self.retire_micro_instruction();
                    bus.tick(4);
                    Ok(CpuMicroStepOutcome { kind: CpuMicroStepKind::InstructionRetired, machine_cycles: 1 })
                }
                CpuMicroPhase::Fetch => unreachable!("fetch phase handled above"),
            }
        }
    }

    #[inline]
    fn retire_micro_instruction(&mut self) {
        if self.ime_delay > 0 {
            self.ime_delay -= 1;
            if self.ime_delay == 0 { self.ime = true; }
        }
    }

    #[inline] fn fetch8<B:CpuBus>(&mut self,b:&mut B)->u8 {
        let v=b.read8(self.pc);
        if self.halt_bug { self.halt_bug=false; } else { self.pc=self.pc.wrapping_add(1); }
        v
    }
    #[inline] fn fetch16<B:CpuBus>(&mut self,b:&mut B)->u16 { let lo=self.fetch8(b); let hi=self.fetch8(b); u16::from_le_bytes([lo,hi]) }
    #[inline] fn read_r<B:CpuBus>(&mut self,b:&mut B,r:u8)->u8 { match r {0=>self.b,1=>self.c,2=>self.d,3=>self.e,4=>self.h,5=>self.l,6=>b.read8(self.hl()),_=>self.a} }
    #[inline] fn write_r<B:CpuBus>(&mut self,b:&mut B,r:u8,v:u8) { match r {0=>self.b=v,1=>self.c=v,2=>self.d=v,3=>self.e=v,4=>self.h=v,5=>self.l=v,6=>b.write8(self.hl(),v),_=>self.a=v} }
    #[inline] fn rp(&self,p:u8)->u16 { match p {0=>self.bc(),1=>self.de(),2=>self.hl(),_=>self.sp} }
    #[inline] fn set_rp(&mut self,p:u8,v:u16) { match p {0=>self.set_bc(v),1=>self.set_de(v),2=>self.set_hl(v),_=>self.sp=v} }
    #[inline] fn rp2(&self,p:u8)->u16 { if p==3 {self.af()} else {self.rp(p)} }
    #[inline] fn set_rp2(&mut self,p:u8,v:u16) { if p==3 {self.set_af(v)} else {self.set_rp(p,v)} }
    #[inline] fn push<B:CpuBus>(&mut self,b:&mut B,v:u16) { let [hi,lo]=v.to_be_bytes(); self.sp=self.sp.wrapping_sub(1); b.write8(self.sp,hi); self.sp=self.sp.wrapping_sub(1); b.write8(self.sp,lo); }
    #[inline] fn pop<B:CpuBus>(&mut self,b:&mut B)->u16 { let lo=b.read8(self.sp); self.sp=self.sp.wrapping_add(1); let hi=b.read8(self.sp); self.sp=self.sp.wrapping_add(1); u16::from_le_bytes([lo,hi]) }
    #[inline] fn condition(&self,y:u8)->bool { match y {0=>self.f&Z==0,1=>self.f&Z!=0,2=>self.f&C==0,3=>self.f&C!=0,_=>true} }

    fn exec<B:CpuBus>(&mut self,b:&mut B,op:u8,at:u16)->Result<u8,CpuFault> {
        let x=op>>6; let y=(op>>3)&7; let z=op&7; let p=y>>1; let q=y&1;
        match x {
            0 => match z {
                0 => match y {
                    0=>Ok(1),
                    1=>{let a=self.fetch16(b); let [lo,hi]=self.sp.to_le_bytes(); b.write8(a,lo); b.write8(a.wrapping_add(1),hi); Ok(5)},
                    2=>{let _=self.fetch8(b); if !b.stop() { self.stopped=true; } Ok(1)},
                    3=>{let e=self.fetch8(b) as i8; self.pc=self.pc.wrapping_add_signed(e as i16); Ok(3)},
                    _=>{let e=self.fetch8(b) as i8; if self.condition(y-4){self.pc=self.pc.wrapping_add_signed(e as i16);Ok(3)}else{Ok(2)}}
                },
                1=>if q==0 {let v=self.fetch16(b);self.set_rp(p,v);Ok(3)} else {let a=self.hl();let v=self.rp(p);let (r,c)=a.overflowing_add(v);self.f=(self.f&Z) | (if (a&0xFFF)+(v&0xFFF)>0xFFF {H} else {0}) | (if c {C} else {0});self.set_hl(r);Ok(2)},
                2=>{let a=match p {0=>self.bc(),1=>self.de(),_=>self.hl()}; if q==0 {b.write8(a,self.a)}else{self.a=b.read8(a)} if p==2{self.set_hl(a.wrapping_add(1))} if p==3{self.set_hl(a.wrapping_sub(1))} Ok(2)},
                3=>{let v=self.rp(p).wrapping_add(if q==0{1}else{u16::MAX});self.set_rp(p,v);Ok(2)},
                4=>{let v=self.read_r(b,y);let r=v.wrapping_add(1);self.f=(self.f&C) | (if r==0 {Z} else {0}) | (if v&0x0F==0x0F {H} else {0});self.write_r(b,y,r);Ok(if y==6{3}else{1})},
                5=>{let v=self.read_r(b,y);let r=v.wrapping_sub(1);self.f=(self.f&C)|N|(if r==0 {Z} else {0})|(if v&0x0F==0 {H} else {0});self.write_r(b,y,r);Ok(if y==6{3}else{1})},
                6=>{let v=self.fetch8(b);self.write_r(b,y,v);Ok(if y==6{3}else{2})},
                _=>{match y {
                    0=>{let c=self.a>>7;self.a=(self.a<<1)|c;self.f=if c!=0{C}else{0};},
                    1=>{let c=self.a&1;self.a=(self.a>>1)|(c<<7);self.f=if c!=0{C}else{0};},
                    2=>{let old=self.f&C!=0;let c=self.a>>7;self.a=(self.a<<1)|u8::from(old);self.f=if c!=0{C}else{0};},
                    3=>{let old=self.f&C!=0;let c=self.a&1;self.a=(self.a>>1)|(u8::from(old)<<7);self.f=if c!=0{C}else{0};},
                    4=>self.daa(),
                    5=>{self.a=!self.a;self.f|=N|H;},
                    6=>self.f=(self.f&Z)|C,
                    _=>self.f=(self.f&Z)|(if self.f&C==0 {C} else {0}),
                } Ok(1)}
            },
            1=>if op==0x76 {let pending=b.pending_interrupts();if !self.ime&&pending!=0{self.halt_bug=true}else{self.halted=true}Ok(1)} else {let v=self.read_r(b,z);self.write_r(b,y,v);Ok(if y==6||z==6{2}else{1})},
            2=>{let v=self.read_r(b,z);self.alu(y,v);Ok(if z==6{2}else{1})},
            _=>match z {
                0=>match y {
                    0..=3=>if self.condition(y){self.pc=self.pop(b);Ok(5)}else{Ok(2)},
                    4=>{let a=0xFF00|u16::from(self.fetch8(b));b.write8(a,self.a);Ok(3)},
                    5=>{let e=self.fetch8(b) as i8;let sp=self.sp;let r=sp.wrapping_add_signed(e as i16);self.f=(if (sp&0xF)+(u16::from((e as u8)&0xF))>0xF {H} else {0})|(if (sp&0xFF)+u16::from(e as u8)>0xFF {C} else {0});self.sp=r;Ok(4)},
                    6=>{let a=0xFF00|u16::from(self.fetch8(b));self.a=b.read8(a);Ok(3)},
                    _=>{let e=self.fetch8(b) as i8;let sp=self.sp;let r=sp.wrapping_add_signed(e as i16);self.f=(if (sp&0xF)+(u16::from((e as u8)&0xF))>0xF {H} else {0})|(if (sp&0xFF)+u16::from(e as u8)>0xFF {C} else {0});self.set_hl(r);Ok(3)}
                },
                1=>if q==0 {let v=self.pop(b);self.set_rp2(p,v);Ok(3)} else {match p {
                    0=>{self.pc=self.pop(b);Ok(4)},
                    1=>{self.pc=self.pop(b);self.ime=true;self.ime_delay=0;Ok(4)},
                    2=>{self.pc=self.hl();Ok(1)},
                    _=>{self.sp=self.hl();Ok(2)}
                }},
                2=>match y {
                    0..=3=>{let a=self.fetch16(b);if self.condition(y){self.pc=a;Ok(4)}else{Ok(3)}},
                    4=>{b.write8(0xFF00|u16::from(self.c),self.a);Ok(2)},
                    5=>{let a=self.fetch16(b);b.write8(a,self.a);Ok(4)},
                    6=>{self.a=b.read8(0xFF00|u16::from(self.c));Ok(2)},
                    _=>{let a=self.fetch16(b);self.a=b.read8(a);Ok(4)}
                },
                3=>match y {
                    0=>{self.pc=self.fetch16(b);Ok(4)},
                    1=>Err(CpuFault::IllegalOpcode{pc:at,opcode:op}),
                    6=>{self.ime=false;self.ime_delay=0;Ok(1)},
                    7=>{self.ime_delay=2;Ok(1)},
                    _=>Err(CpuFault::IllegalOpcode{pc:at,opcode:op})
                },
                4=>if y<4 {let a=self.fetch16(b);if self.condition(y){self.push(b,self.pc);self.pc=a;Ok(6)}else{Ok(3)}}else{Err(CpuFault::IllegalOpcode{pc:at,opcode:op})},
                5=>if q==0 {self.push(b,self.rp2(p));Ok(4)} else if p==0 {let a=self.fetch16(b);self.push(b,self.pc);self.pc=a;Ok(6)} else {Err(CpuFault::IllegalOpcode{pc:at,opcode:op})},
                6=>{let v=self.fetch8(b);self.alu(y,v);Ok(2)},
                _=>{self.push(b,self.pc);self.pc=u16::from(y)*8;Ok(4)}
            }
        }
    }

    /// Apply the operation encoded by a CB opcode to an already-read value.
    /// BIT returns None because it never writes the target; all other groups
    /// return the transformed byte. Keeping this helper shared prevents the
    /// atomic and resumable paths from drifting in flag behavior.
    fn apply_cb(&mut self, op: u8, value: u8) -> Option<u8> {
        let group = op >> 6;
        let bit = (op >> 3) & 7;
        match group {
            0 => {
                let (result, carry) = match bit {
                    0 => (value.rotate_left(1), value >> 7),
                    1 => (value.rotate_right(1), value & 1),
                    2 => ((value << 1) | u8::from(self.f & C != 0), value >> 7),
                    3 => ((value >> 1) | (u8::from(self.f & C != 0) << 7), value & 1),
                    4 => (value << 1, value >> 7),
                    5 => ((value >> 1) | (value & 0x80), value & 1),
                    6 => (value.rotate_left(4), 0),
                    _ => (value >> 1, value & 1),
                };
                self.f = (if result == 0 { Z } else { 0 }) | (if carry != 0 { C } else { 0 });
                Some(result)
            }
            1 => {
                self.f = (self.f & C) | H | (if value & (1 << bit) == 0 { Z } else { 0 });
                None
            }
            2 => Some(value & !(1 << bit)),
            _ => Some(value | (1 << bit)),
        }
    }

    fn exec_cb<B: CpuBus>(&mut self, bus: &mut B, opcode: u8) -> u8 {
        let target = opcode & 7;
        let value = self.read_r(bus, target);
        if let Some(result) = self.apply_cb(opcode, value) {
            self.write_r(bus, target, result);
            if target == 6 { 4 } else { 2 }
        } else if target == 6 {
            3
        } else {
            2
        }
    }
    fn alu(&mut self,op:u8,v:u8) {
        let a=self.a;let carry=u8::from(self.f&C!=0);
        match op {
            0|1=>{let c=if op==1{carry}else{0};let (r,c1)=a.overflowing_add(v);let (r,c2)=r.overflowing_add(c);self.a=r;self.f=(if r==0 {Z} else {0})|(if (a&15)+(v&15)+c>15 {H} else {0})|(if c1||c2 {C} else {0});},
            2|3|7=>{let c=if op==3{carry}else{0};let (r,c1)=a.overflowing_sub(v);let (r,c2)=r.overflowing_sub(c);self.f=N|(if r==0 {Z} else {0})|(if (a&15)<(v&15)+c {H} else {0})|(if c1||c2 {C} else {0});if op!=7{self.a=r;}},
            4=>{self.a&=v;self.f=H|(if self.a==0 {Z} else {0});},
            5=>{self.a^=v;self.f=if self.a==0 {Z} else {0};},
            _=>{self.a|=v;self.f=if self.a==0{Z}else{0};}
        }
    }
    fn daa(&mut self) {
        let mut a=self.a;let mut adjust=0;let mut carry=self.f&C!=0;
        if self.f&N==0 {
            if self.f&H!=0 || a&0x0F>9 {adjust|=0x06;}
            if carry || a>0x99 {adjust|=0x60;carry=true;}
            a=a.wrapping_add(adjust);
        } else {
            if self.f&H!=0 {adjust|=0x06;}
            if carry {adjust|=0x60;}
            a=a.wrapping_sub(adjust);
        }
        self.a=a;self.f=(self.f&N)|(if a==0 {Z} else {0})|(if carry {C} else {0});
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Debug)] struct TestBus { mem: [u8;65536], ticks: u32, stalled: bool, stop_switch: bool }
    impl Default for TestBus { fn default()->Self {Self{mem:[0;65536],ticks:0,stalled:false,stop_switch:false}} }
    impl CpuBus for TestBus {
        fn read8(&mut self,a:u16)->u8{self.mem[a as usize]}
        fn write8(&mut self,a:u16,v:u8){self.mem[a as usize]=v;}
        fn tick(&mut self,t_cycles:u32){self.ticks=self.ticks.saturating_add(t_cycles);}
        fn stalled(&self)->bool{self.stalled}
        fn stop(&mut self)->bool{self.stop_switch}
    }
    #[test]
    fn micro_step_covers_every_cb_opcode_with_expected_machine_cycles() {
        for opcode in 0u16..=255 {
            let opcode = opcode as u8;
            let mut bus = TestBus::default();
            bus.mem[0x0100..0x0102].copy_from_slice(&[0xCB, opcode]);
            bus.mem[0xC000] = 0xA5;
            let mut cpu = Sm83::new();
            cpu.set_hl(0xC000);
            let mut state = CpuMicroState::default();
            let expected_cycles = if opcode & 7 != 6 {
                2
            } else if opcode >> 6 == 1 {
                3
            } else {
                4
            };
            let mut cycles = 0;
            let mut retired = false;

            for _ in 0..4 {
                let outcome = cpu.step_micro_op(&mut bus, &mut state)
                    .unwrap_or_else(|error| panic!("CB opcode {opcode:02X}: {error}"));
                assert_ne!(outcome.kind, CpuMicroStepKind::AtomicFallback, "CB opcode {opcode:02X}");
                cycles += outcome.machine_cycles;
                if outcome.kind == CpuMicroStepKind::InstructionRetired {
                    retired = true;
                    break;
                }
            }

            assert!(retired, "CB opcode {opcode:02X} did not retire");
            assert_eq!(cycles, expected_cycles, "CB opcode {opcode:02X}");
            assert_eq!(bus.ticks, u32::from(expected_cycles) * 4, "CB opcode {opcode:02X}");
            assert!(state.is_instruction_boundary());
        }
    }

    #[test]
    fn micro_step_covers_every_legal_base_opcode_without_atomic_fallback() {
        let illegal = [0xD3u8, 0xDB, 0xDD, 0xE3, 0xE4, 0xEB, 0xEC, 0xED, 0xF4, 0xFC, 0xFD];
        for opcode in 0u16..=255 {
            let opcode = opcode as u8;
            let mut bus = TestBus::default();
            bus.mem[0x0100..0x0104].copy_from_slice(&[opcode, 0x00, 0x00, 0x00]);
            let mut cpu = Sm83::new();
            let mut state = CpuMicroState::default();

            if illegal.contains(&opcode) {
                assert!(cpu.step_micro_op(&mut bus, &mut state).is_err(), "illegal opcode {opcode:02X}");
                continue;
            }

            let mut retired = false;
            for _ in 0..8 {
                let outcome = cpu.step_micro_op(&mut bus, &mut state)
                    .unwrap_or_else(|error| panic!("opcode {opcode:02X}: {error}"));
                assert_ne!(
                    outcome.kind,
                    CpuMicroStepKind::AtomicFallback,
                    "legal opcode {opcode:02X} still uses atomic fallback"
                );
                if outcome.kind == CpuMicroStepKind::InstructionRetired {
                    retired = true;
                    break;
                }
                if outcome.kind == CpuMicroStepKind::Stopped {
                    break;
                }
            }
            assert!(retired || cpu.is_stopped(), "opcode {opcode:02X} did not finish");
            assert!(state.is_instruction_boundary(), "opcode {opcode:02X} left a partial cursor");
        }
    }

    #[test]
    fn micro_step_add_hl_and_inc_dec_pairs_use_internal_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0104].copy_from_slice(&[0x09, 0x03, 0x0B, 0x00]);
        let mut cpu = Sm83::new();
        cpu.set_hl(0x0FFF);
        cpu.set_bc(0x0001);
        cpu.f = Z | N | C;
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.hl(), 0x0FFF);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.hl(), 0x1000);
        assert_eq!(cpu.f, Z | H);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.bc(), 1);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.bc(), 2);
        assert_eq!(cpu.f, Z | H);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.bc(), 1);
        assert_eq!(bus.ticks, 24);
    }

    #[test]
    fn micro_step_immediate_alu_updates_flags_on_operand_cycle() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0104].copy_from_slice(&[0xC6, 0x01, 0xFE, 0x10]);
        let mut cpu = Sm83::new();
        cpu.a = 0x0F;
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.a, 0x0F);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.a, 0x10);
        assert_eq!(cpu.f, H);
        for _ in 0..2 { cpu.step_micro_op(&mut bus, &mut state).unwrap(); }
        assert_eq!(cpu.a, 0x10);
        assert_eq!(cpu.f, N | Z);
        assert_eq!(bus.ticks, 16);
    }

    #[test]
    fn micro_step_high_page_loads_have_separate_address_and_bus_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0105].copy_from_slice(&[0xE0, 0x80, 0xF0, 0x80, 0xE2]);
        let mut cpu = Sm83::new();
        cpu.a = 0x5A;
        cpu.c = 0x81;
        let mut state = CpuMicroState::default();

        for _ in 0..3 { cpu.step_micro_op(&mut bus, &mut state).unwrap(); }
        assert_eq!(bus.mem[0xFF80], 0x5A);
        cpu.a = 0;
        for _ in 0..3 { cpu.step_micro_op(&mut bus, &mut state).unwrap(); }
        assert_eq!(cpu.a, 0x5A);
        for _ in 0..2 { cpu.step_micro_op(&mut bus, &mut state).unwrap(); }
        assert_eq!(bus.mem[0xFF81], 0x5A);
        assert_eq!(bus.ticks, 32);
    }

    #[test]
    fn micro_step_signed_sp_additions_match_hardware_flags_and_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0104].copy_from_slice(&[0xE8, 0x01, 0xF8, 0xFF]);
        let mut cpu = Sm83::new();
        cpu.sp = 0x00FF;
        cpu.f = Z | N | H | C;
        let mut state = CpuMicroState::default();

        for _ in 0..4 { cpu.step_micro_op(&mut bus, &mut state).unwrap(); }
        assert_eq!(cpu.sp, 0x0100);
        assert_eq!(cpu.f, H | C);
        for _ in 0..3 { cpu.step_micro_op(&mut bus, &mut state).unwrap(); }
        assert_eq!(cpu.hl(), 0x00FF);
        assert_eq!(cpu.sp, 0x0100);
        assert_eq!(cpu.f, 0, "SP=0100 plus -1 has no low-byte or low-nibble carry");
        assert_eq!(bus.ticks, 28);
    }

    #[test]
    fn micro_step_ld_sp_hl_and_store_sp_absolute_split_each_bus_cycle() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0106].copy_from_slice(&[0xF9, 0x08, 0x00, 0xC0, 0x00, 0x00]);
        let mut cpu = Sm83::new();
        cpu.set_hl(0xBEEF);
        cpu.sp = 0x1111;
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.sp, 0xBEEF);
        for cycle in 0..5 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 4 { CpuMicroStepKind::InstructionRetired } else { CpuMicroStepKind::MicroOperation });
            if cycle < 4 { assert_eq!(bus.mem[0xC000], if cycle == 3 { 0xEF } else { 0 }); }
        }
        assert_eq!(&bus.mem[0xC000..0xC002], &[0xEF, 0xBE]);
        assert_eq!(bus.ticks, 28);
    }

    #[test]
    fn micro_step_splits_register_immediate_load_into_two_machine_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0x06, 0xA7]); // LD B,$A7
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        let fetch = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(fetch.kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(fetch.machine_cycles, 1);
        assert_eq!(cpu.pc, 0x0101);
        assert_eq!(cpu.b, 0);
        assert_eq!(bus.ticks, 4);

        let operand = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(operand.kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(operand.machine_cycles, 1);
        assert_eq!(cpu.pc, 0x0102);
        assert_eq!(cpu.b, 0xA7);
        assert_eq!(bus.ticks, 8);
        assert_eq!(cpu.instructions, 1);
    }

    #[test]
    fn micro_step_preserves_an_inflight_instruction_during_dma_stall() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0x06, 0xA7]);
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        bus.stalled = true;
        let stalled = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(stalled.kind, CpuMicroStepKind::Stalled);
        assert_eq!(cpu.pc, 0x0101);
        assert_eq!(cpu.b, 0);
        assert!(!state.is_instruction_boundary());
        assert_eq!(bus.ticks, 8);

        bus.stalled = false;
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.b, 0xA7);
        assert_eq!(bus.ticks, 12);
    }

    #[test]
    fn micro_step_splits_indirect_load_into_opcode_and_memory_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100] = 0x7E; // LD A,(HL)
        bus.mem[0xC000] = 0x5A;
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC000);
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.a, 0x01, "A must not change during opcode fetch");
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.a, 0x5A);
        assert_eq!(bus.ticks, 8);
    }

    #[test]
    fn micro_step_splits_immediate_store_to_hl_into_three_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0x36, 0x9C]); // LD (HL),$9C
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC000);
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(bus.mem[0xC000], 0, "the memory write is a distinct third cycle");
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(bus.mem[0xC000], 0x9C);
        assert_eq!(bus.ticks, 12);
    }

    #[test]
    fn micro_step_splits_indirect_register_transfer_and_alu_reads() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0103].copy_from_slice(&[0x56, 0x86, 0x00]); // LD D,(HL); ADD A,(HL)
        bus.mem[0xC000] = 0x03;
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC000);
        cpu.a = 0x02;
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.d, 0);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.d, 0x03);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.a, 0x02);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.a, 0x05);
        assert_eq!(bus.ticks, 16);
    }

    #[test]
    fn micro_step_splits_inc_hl_memory_read_and_write() {
        let mut bus = TestBus::default();
        bus.mem[0x0100] = 0x34; // INC (HL)
        bus.mem[0xC000] = 0x0F;
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC000);
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(bus.mem[0xC000], 0x0F, "write is a distinct third machine cycle");
        assert_eq!(cpu.f & H, H);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(bus.mem[0xC000], 0x10);
        assert_eq!(bus.ticks, 12);
    }

    #[test]
    fn micro_step_splits_sixteen_bit_pair_load_into_three_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0103].copy_from_slice(&[0x01, 0x34, 0x12]); // LD BC,$1234
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.bc(), 0x0013);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.bc(), 0x0013);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.bc(), 0x1234);
        assert_eq!(bus.ticks, 12);
    }

    #[test]
    fn micro_step_splits_hl_post_increment_and_indirect_accumulator_load() {
        let mut bus = TestBus::default();
        bus.mem[0x0100] = 0x2A; // LD A,(HL+)
        bus.mem[0xC000] = 0x6D;
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC000);
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.hl(), 0xC000);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.a, 0x6D);
        assert_eq!(cpu.hl(), 0xC001);
        assert_eq!(bus.ticks, 8);
    }

    #[test]
    fn micro_step_splits_hl_post_decrement_indirect_store() {
        let mut bus = TestBus::default();
        bus.mem[0x0100] = 0x32; // LD (HL-),A
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC001);
        cpu.a = 0xB4;
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(bus.mem[0xC001], 0xB4);
        assert_eq!(cpu.hl(), 0xC000);
        assert_eq!(bus.ticks, 8);
    }

    #[test]
    fn micro_step_splits_absolute_jump_into_four_machine_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0103].copy_from_slice(&[0xC3, 0x34, 0x12]);
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        let first = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(first.kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.pc, 0x0101);
        let second = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(second.kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.pc, 0x0102);
        let third = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(third.kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.pc, 0x0103, "the jump target is committed in the fourth cycle");
        let fourth = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(fourth.kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.pc, 0x1234);
        assert_eq!(bus.ticks, 16);
    }

    #[test]
    fn micro_step_splits_relative_jumps_with_signed_offsets() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0105].copy_from_slice(&[
            0x18, 0xFE, // JR -2: return to $0100
            0x20, 0x02, // JR NZ,+2: taken when Z clear
            0x00,
        ]);
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.pc, 0x0100, "negative relative offsets must wrap from the post-operand PC");

        cpu.pc = 0x0102;
        cpu.f = 0;
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.pc, 0x0106);
        assert_eq!(bus.ticks, 24);
        assert!(state.is_instruction_boundary());
    }

    #[test]
    fn micro_step_splits_absolute_accumulator_load_and_store() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0107].copy_from_slice(&[
            0xEA, 0x00, 0xC0, // LD ($C000),A
            0xFA, 0x00, 0xC0, // LD A,($C000)
            0x00,
        ]);
        let mut cpu = Sm83::new();
        cpu.a = 0xA6;
        let mut state = CpuMicroState::default();

        for cycle in 0..4 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 3 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
        }
        assert_eq!(bus.mem[0xC000], 0xA6);
        assert_eq!(cpu.pc, 0x0103);

        cpu.a = 0;
        for cycle in 0..4 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 3 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
        }
        assert_eq!(cpu.a, 0xA6);
        assert_eq!(cpu.pc, 0x0106);
        assert_eq!(bus.ticks, 32);
        assert!(state.is_instruction_boundary());
    }

    #[test]
    fn micro_step_splits_conditional_jump_taken_and_not_taken() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0106].copy_from_slice(&[
            0xC2, 0x08, 0x01, // JP NZ,$0108 (taken with Z clear)
            0xCA, 0x08, 0x01, // JP Z,$0108 (not taken with Z clear)
        ]);
        let mut cpu = Sm83::new();
        cpu.f = 0;
        let mut state = CpuMicroState::default();

        for cycle in 0..4 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 3 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
        }
        assert_eq!(cpu.pc, 0x0108);
        assert!(state.is_instruction_boundary());

        cpu.pc = 0x0103;
        for cycle in 0..3 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 2 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
        }
        assert_eq!(cpu.pc, 0x0106, "not-taken JP must retain the sequential PC");
        assert_eq!(bus.ticks, 28);
        assert!(state.is_instruction_boundary());
    }

    #[test]
    fn micro_step_services_interrupt_in_five_resumable_machine_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0xFFFF] = 0x05; // VBlank and Timer enabled
        bus.mem[0xFF0F] = 0x05; // Both pending; VBlank has priority.
        let mut cpu = Sm83::new();
        cpu.pc = 0x3456;
        cpu.sp = 0xD000;
        cpu.ime = true;
        let mut state = CpuMicroState::default();

        let first = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(first.kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(first.machine_cycles, 1);
        assert_eq!(bus.mem[0xFF0F] & 0x01, 0, "selected IF bit is acknowledged on entry");
        assert_ne!(bus.mem[0xFF0F] & 0x04, 0, "unselected pending interrupt remains set");
        assert!(!cpu.ime);
        assert_eq!(cpu.pc, 0x3456);
        assert_eq!(cpu.sp, 0xD000);

        // A DMA stall between interrupt phases must not consume the cursor.
        let saved = state;
        bus.stalled = true;
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::Stalled);
        assert_eq!(state, saved);
        bus.stalled = false;

        for cycle in 1..5 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 4 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
            assert_eq!(outcome.machine_cycles, 1);
        }
        assert_eq!(cpu.pc, 0x0040);
        assert_eq!(cpu.sp, 0xCFFE);
        assert_eq!(bus.mem[0xCFFF], 0x34);
        assert_eq!(bus.mem[0xCFFE], 0x56);
        assert_eq!(bus.ticks, 24, "five interrupt cycles plus one DMA-stalled cycle");
        assert!(state.is_instruction_boundary());
    }

    #[test]
    fn micro_step_splits_rst_vector_and_stack_writes() {
        let mut bus = TestBus::default();
        bus.mem[0x0100] = 0xEF; // RST $28
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        for cycle in 0..4 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 3 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
            assert_eq!(outcome.machine_cycles, 1);
            if cycle < 3 { assert_eq!(cpu.pc, 0x0101); }
        }
        assert_eq!(cpu.pc, 0x0028);
        assert_eq!(cpu.sp, 0xFFFC);
        assert_eq!(bus.mem[0xFFFD], 0x01);
        assert_eq!(bus.mem[0xFFFC], 0x01);
        assert_eq!(bus.ticks, 16);
        assert!(state.is_instruction_boundary());
    }

    #[test]
    fn micro_step_jp_hl_retires_in_one_cycle() {
        let mut bus = TestBus::default();
        bus.mem[0x0100] = 0xE9; // JP (HL)
        let mut cpu = Sm83::new();
        cpu.set_hl(0x4567);
        let mut state = CpuMicroState::default();

        let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(outcome.kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(outcome.machine_cycles, 1);
        assert_eq!(cpu.pc, 0x4567);
        assert_eq!(bus.ticks, 4);
    }

    #[test]
    fn micro_step_splits_call_into_six_machine_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0103].copy_from_slice(&[0xCD, 0x08, 0x01]); // CALL $0108
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        for cycle in 0..6 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 5 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
            assert_eq!(outcome.machine_cycles, 1);
            let expected_pc = match cycle {
                0 => 0x0101,
                1 => 0x0102,
                2..=4 => 0x0103,
                _ => 0x0108,
            };
            assert_eq!(cpu.pc, expected_pc);
        }
        assert_eq!(cpu.pc, 0x0108);
        assert_eq!(cpu.sp, 0xFFFC);
        assert_eq!(bus.mem[0xFFFD], 0x01);
        assert_eq!(bus.mem[0xFFFC], 0x03);
        assert_eq!(bus.ticks, 24);
        assert!(state.is_instruction_boundary());
    }

    #[test]
    fn stop_completes_its_fetch_cycle_then_freezes_the_bus() {
        let mut bus=TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0x10,0x00]);
        let mut cpu=Sm83::new();

        assert_eq!(cpu.step(&mut bus).unwrap(),1);
        assert!(cpu.is_stopped());
        assert_eq!(bus.ticks,4,"STOP's fetch cycle completes before the oscillator halts");

        bus.stalled=true;
        assert_eq!(cpu.step(&mut bus).unwrap(),0);
        assert_eq!(bus.ticks,4,"a stopped CPU remains frozen even if DMA was pending");
    }

    #[test]
    fn micro_step_cb_register_operation_uses_two_machine_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0xCB, 0x00]); // RLC B
        let mut cpu = Sm83::new();
        cpu.b = 0x81;
        let mut state = CpuMicroState::default();

        let prefix = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(prefix.kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.pc, 0x0101);
        assert_eq!(cpu.b, 0x81);
        let operation = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(operation.kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.pc, 0x0102);
        assert_eq!(cpu.b, 0x03);
        assert_eq!(cpu.f, C);
        assert_eq!(bus.ticks, 8);
        assert!(state.is_instruction_boundary());
    }

    #[test]
    fn micro_step_cb_bit_hl_reads_without_writing_in_three_cycles() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0xCB, 0x46]); // BIT 0,(HL)
        bus.mem[0xC000] = 0x01;
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC000);
        cpu.f = C;
        let mut state = CpuMicroState::default();

        for cycle in 0..3 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 2 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
            assert_eq!(outcome.machine_cycles, 1);
            if cycle < 2 { assert_eq!(bus.mem[0xC000], 0x01); }
        }
        assert_eq!(cpu.f, C | H);
        assert_eq!(bus.mem[0xC000], 0x01, "BIT must never write the target");
        assert_eq!(bus.ticks, 12);
    }

    #[test]
    fn micro_step_cb_modify_hl_separates_read_and_write() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0xCB, 0x06]); // RLC (HL)
        bus.mem[0xC000] = 0x80;
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC000);
        let mut state = CpuMicroState::default();

        for cycle in 0..4 {
            let outcome = cpu.step_micro_op(&mut bus, &mut state).unwrap();
            assert_eq!(outcome.kind, if cycle == 3 {
                CpuMicroStepKind::InstructionRetired
            } else {
                CpuMicroStepKind::MicroOperation
            });
            assert_eq!(outcome.machine_cycles, 1);
            if cycle < 3 { assert_eq!(bus.mem[0xC000], 0x80); }
        }
        assert_eq!(bus.mem[0xC000], 0x01);
        assert_eq!(cpu.f, C);
        assert_eq!(bus.ticks, 16);
    }

    #[test]
    fn micro_step_cb_set_and_reset_preserve_flags_and_update_memory() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0104].copy_from_slice(&[
            0xCB, 0xC6, // SET 0,(HL)
            0xCB, 0x86, // RES 0,(HL)
        ]);
        bus.mem[0xC000] = 0x20;
        let mut cpu = Sm83::new();
        cpu.set_hl(0xC000);
        cpu.f = Z | C;
        let mut state = CpuMicroState::default();

        for _ in 0..4 { cpu.step_micro_op(&mut bus, &mut state).unwrap(); }
        assert_eq!(bus.mem[0xC000], 0x21);
        assert_eq!(cpu.f, Z | C);
        for _ in 0..4 { cpu.step_micro_op(&mut bus, &mut state).unwrap(); }
        assert_eq!(bus.mem[0xC000], 0x20);
        assert_eq!(cpu.f, Z | C);
        assert_eq!(bus.ticks, 32);
    }

    #[test]
    fn micro_step_stop_fetches_padding_in_its_single_machine_cycle() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0x10, 0x00]);
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        let stop = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(stop.kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(stop.machine_cycles, 1);
        assert_eq!(cpu.pc, 0x0102, "STOP consumes its padding byte");
        assert!(cpu.is_stopped());
        assert_eq!(bus.ticks, 4, "STOP completes its one machine cycle before freezing");
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::Stopped);
        assert_eq!(bus.ticks, 0);
        assert!(state.is_instruction_boundary());
    }

    #[test]
    fn micro_step_stop_speed_switch_keeps_the_single_cycle_clock_advance() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0102].copy_from_slice(&[0x10, 0x00]);
        bus.stop_switch = true;
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        let stop = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(stop.kind, CpuMicroStepKind::InstructionRetired);
        assert!(!cpu.is_stopped(), "KEY1 speed-switch STOP does not halt the oscillator");
        assert_eq!(cpu.pc, 0x0102);
        assert_eq!(bus.ticks, 4);
    }

    #[test]
    fn micro_step_halt_idles_and_wakes_on_pending_interrupt() {
        let mut bus = TestBus::default();
        bus.mem[0x0100] = 0x76; // HALT
        bus.mem[0x0101] = 0x00; // NOP
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        let halt = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(halt.kind, CpuMicroStepKind::InstructionRetired);
        assert!(cpu.is_halted());
        let idle = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(idle.kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(idle.machine_cycles, 1);
        assert_eq!(cpu.pc, 0x0101);

        bus.mem[0xFFFF] = 1;
        bus.mem[0xFF0F] = 1;
        let wake = cpu.step_micro_op(&mut bus, &mut state).unwrap();
        assert_eq!(wake.kind, CpuMicroStepKind::InstructionRetired);
        assert!(!cpu.is_halted());
        assert_eq!(cpu.pc, 0x0102);
        assert_eq!(bus.ticks, 12);
    }

    #[test]
    fn micro_step_halt_bug_suppresses_only_the_next_opcode_pc_increment() {
        let mut bus = TestBus::default();
        bus.mem[0x0100..0x0103].copy_from_slice(&[
            0x76, // HALT while an interrupt is pending with IME clear
            0x06, 0x99, // LD B,$99; halt bug causes the opcode byte to be read as its immediate
        ]);
        bus.mem[0xFFFF] = 1;
        bus.mem[0xFF0F] = 1;
        let mut cpu = Sm83::new();
        let mut state = CpuMicroState::default();

        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert!(!cpu.is_halted());
        assert_eq!(cpu.pc, 0x0101);
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::MicroOperation);
        assert_eq!(cpu.pc, 0x0101, "halt bug suppresses the opcode fetch increment");
        assert_eq!(cpu.step_micro_op(&mut bus, &mut state).unwrap().kind, CpuMicroStepKind::InstructionRetired);
        assert_eq!(cpu.b, 0x06);
        assert_eq!(cpu.pc, 0x0102);
        assert!(state.is_instruction_boundary());
    }

    #[test] fn loads_arithmetic_and_cb_bit_operations() {
        let mut b=TestBus::default(); b.mem[0x100..0x109].copy_from_slice(&[0x3E,0x0F,0xC6,0x01,0xCB,0x37,0xCB,0x7F,0x00]);
        let mut c=Sm83::new(); assert_eq!(c.step(&mut b).unwrap(),2); assert_eq!(c.a,0x0F);
        c.step(&mut b).unwrap(); assert_eq!(c.a,0x10); assert_ne!(c.f&H,0);
        c.step(&mut b).unwrap(); assert_eq!(c.a,0x01);
        c.step(&mut b).unwrap(); assert_ne!(c.f&Z,0);
    }
    #[test] fn call_return_stack_and_cycles() {
        let mut b=TestBus::default(); b.mem[0x100..0x106].copy_from_slice(&[0xCD,0x08,0x01,0x00,0x00,0x00]); b.mem[0x108..0x10A].copy_from_slice(&[0xC9,0x00]);
        let mut c=Sm83::new(); assert_eq!(c.step(&mut b).unwrap(),6); assert_eq!(c.pc,0x108);
        assert_eq!(c.step(&mut b).unwrap(),4); assert_eq!(c.pc,0x103);
    }
    #[test] fn every_base_opcode_is_decoded_or_reported_as_one_of_the_eleven_illegal_values() {
        let illegal=[0xD3,0xDB,0xDD,0xE3,0xE4,0xEB,0xEC,0xED,0xF4,0xFC,0xFD];
        for opcode in 0u16..=255 {
            let mut bus=TestBus::default();bus.mem[0x100]=opcode as u8;bus.mem[0x101]=0;bus.mem[0x102]=0;
            let mut cpu=Sm83::new();
            let result=cpu.step(&mut bus);
            assert_eq!(result.is_err(),illegal.contains(&(opcode as u8)),"opcode {opcode:02X}");
        }
    }
    #[test] fn all_cb_prefixed_opcodes_execute() {
        for opcode in 0u16..=255 {
            let mut bus=TestBus::default();bus.mem[0x100..0x102].copy_from_slice(&[0xCB,opcode as u8]);
            let mut cpu=Sm83::new();
            assert!(cpu.step(&mut bus).is_ok(),"CB opcode {opcode:02X}");
        }
    }
    #[test]
    fn alu_add_adc_sub_sbc_and_cp_match_exhaustive_8_bit_reference() {
        let cases = [
            (0x80u8, false, false), // ADD A,B
            (0x88, true, false),    // ADC A,B
            (0x90, false, true),    // SUB B
            (0x98, true, true),     // SBC A,B
            (0xB8, false, true),    // CP B
        ];
        let mut bus = TestBus::default();
        let mut cpu = Sm83::new();
        for (opcode, uses_carry, subtract) in cases {
            bus.mem[0x0100] = opcode;
            let carry_max = if uses_carry { 1u16 } else { 0u16 };
            for a in 0u16..=255 {
                for b in 0u16..=255 {
                    for carry_in in 0u16..=carry_max {
                        cpu.a = a as u8;
                        cpu.b = b as u8;
                        cpu.f = if carry_in != 0 { C } else { 0 };
                        cpu.pc = 0x0100;
                        cpu.ime = false;
                        cpu.ime_delay = 0;
                        cpu.halted = false;
                        cpu.stopped = false;
                        cpu.halt_bug = false;

                        cpu.step(&mut bus).unwrap();
                        let (result, flags) = if subtract {
                            let borrow = if uses_carry { carry_in } else { 0 };
                            let difference = a as i32 - b as i32 - borrow as i32;
                            let result = difference as u8;
                            let half_borrow = (a & 0x0F) < ((b & 0x0F) + borrow);
                            let flags = N
                                | if result == 0 { Z } else { 0 }
                                | if half_borrow { H } else { 0 }
                                | if difference < 0 { C } else { 0 };
                            (result, flags)
                        } else {
                            let carry = if uses_carry { carry_in } else { 0 };
                            let sum = a + b + carry;
                            let result = sum as u8;
                            let half_carry = (a & 0x0F) + (b & 0x0F) + carry > 0x0F;
                            let flags = (if result == 0 { Z } else { 0 })
                                | (if half_carry { H } else { 0 })
                                | (if sum > 0xFF { C } else { 0 });
                            (result, flags)
                        };
                        if opcode == 0xB8 {
                            assert_eq!(cpu.a, a as u8, "CP changed A for A={a:02X}, B={b:02X}");
                        } else {
                            assert_eq!(cpu.a, result, "opcode {opcode:02X}, A={a:02X}, B={b:02X}, carry={carry_in}");
                        }
                        assert_eq!(cpu.f, flags, "flags for opcode {opcode:02X}, A={a:02X}, B={b:02X}, carry={carry_in}");
                    }
                }
            }
        }
    }

    #[test]
    fn cgb_monochrome_compatibility_uses_cgb_boot_register_signatures() {
        let compat = Sm83::new_for_mode(crate::HardwareMode::CgbCompatibility);
        assert_eq!((compat.af(), compat.bc(), compat.de(), compat.hl()),
            (0x1180, 0x0000, 0x0008, 0x007C));
        assert_eq!((compat.sp, compat.pc), (0xFFFE, 0x0100));
    }

    #[test]
    fn gba_compatibility_profiles_use_documented_agb_post_bios_registers() {
        let dmg = Sm83::new_for_mode(crate::HardwareMode::GbaCompatibilityDmg);
        // B/F/H/L are not specified for the AGB DMG-compatibility handoff.
        assert_eq!((dmg.a, dmg.c, dmg.d, dmg.e), (0x11, 0x00, 0x00, 0x08));
        assert_eq!((dmg.sp, dmg.pc), (0xFFFE, 0x0100));

        let cgb = Sm83::new_for_mode(crate::HardwareMode::GbaCompatibilityCgb);
        assert_eq!((cgb.af(), cgb.bc(), cgb.de(), cgb.hl()), (0x1100, 0x0100, 0x0056, 0x000D));
        assert_eq!((cgb.sp, cgb.pc), (0xFFFE, 0x0100));
    }

    #[test] fn arithmetic_flags_cover_carry_and_borrow_edges() {
        let mut bus=TestBus::default();bus.mem[0x100..0x106].copy_from_slice(&[0x3E,0xFF,0xC6,0x01,0xD6,0x01]);
        let mut cpu=Sm83::new();cpu.step(&mut bus).unwrap();cpu.step(&mut bus).unwrap();
        assert_eq!(cpu.a,0);assert_eq!(cpu.f&(Z|H|C),Z|H|C);
        cpu.step(&mut bus).unwrap();assert_eq!(cpu.a,0xFF);assert_eq!(cpu.f&(N|H|C),N|H|C);
    }

    #[test] fn halt_bug_suppresses_exactly_one_opcode_fetch_increment() {
        let mut b=TestBus::default();b.mem[0x100..0x103].copy_from_slice(&[0x76,0x3E,0x42]);
        b.mem[0xFFFF]=1;b.mem[0xFF0F]=1;
        let mut c=Sm83::new();c.step(&mut b).unwrap();
        assert_eq!(c.pc,0x101);
        c.step(&mut b).unwrap();
        assert_eq!(c.a,0x3E);
        assert_eq!(c.pc,0x102);
    }
    #[test] fn interrupt_service_and_ei_delay() {
        let mut b=TestBus::default();b.mem[0x100..0x102].copy_from_slice(&[0xFB,0x00]);b.mem[0xFFFF]=1;b.mem[0xFF0F]=1;
        let mut c=Sm83::new();c.step(&mut b).unwrap();assert!(!c.ime);c.step(&mut b).unwrap();assert!(c.ime);
        assert_eq!(c.step(&mut b).unwrap(),5);assert_eq!(c.pc,0x40);assert_eq!(b.mem[0xFF0F]&1,0);
    }
}
