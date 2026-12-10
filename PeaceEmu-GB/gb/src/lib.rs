//! Shared Game Boy family core.
//!
//! The GBA's backwards-compatibility mode is a separate hardware execution
//! environment. This crate models the GB/CGB machine family independently of
//! the ARM7TDMI-based GBA core.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

mod bus;
mod apu;
mod cartridge;
mod cpu;
mod model;
mod machine;
mod ppu;
mod joypad;
mod serial;
mod timer;

pub use bus::{MemoryBus, MemoryRegion};
pub use apu::Apu;
pub use cpu::{CpuBus, CpuFault, CpuMicroState, CpuMicroStepKind, CpuMicroStepOutcome, Sm83};
pub use cartridge::{
    Cartridge, CartridgeError, CartridgeHeader, CartridgeType, MapperKind, RamSize, RomSize,
};
pub use model::{HardwareMode, ModelSelection};
pub use machine::{ClockAdvance, CpuBusOperation, CpuBusTrace, GameBoy, GbaLegacyHandoffMetadata, InterruptSnapshot, MachineMicroStepOutcome, MachineTimeline, SaveStateError, SchedulerPhase, SchedulerTrace, StepOutcome};
pub use joypad::{Joypad, JoypadButton};
pub use serial::SerialPort;
pub use ppu::{Ppu, PpuMode};
pub use timer::Timer;

/// Native Game Boy display dimensions.
pub const SCREEN_WIDTH: usize = 160;
pub const SCREEN_HEIGHT: usize = 144;
/// Master clock used by DMG and CGB in normal-speed mode.
pub const MASTER_CLOCK_HZ: u32 = 4_194_304;
/// One frame is 154 scanlines × 456 dots.
pub const DOTS_PER_FRAME: u32 = 70_224;
/// CPU clock in CGB double-speed mode.
pub const CGB_DOUBLE_SPEED_HZ: u32 = MASTER_CLOCK_HZ * 2;
/// Native GBA LCD dimensions used by the legacy Game Boy compatibility mode.
pub const GBA_SCREEN_WIDTH: usize = 240;
pub const GBA_SCREEN_HEIGHT: usize = 160;
/// The 160×144 Game Boy picture is centered inside the GBA LCD.
pub const GBA_LEGACY_VIEWPORT_X: usize = (GBA_SCREEN_WIDTH - SCREEN_WIDTH) / 2;
pub const GBA_LEGACY_VIEWPORT_Y: usize = (GBA_SCREEN_HEIGHT - SCREEN_HEIGHT) / 2;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_constants_match_hardware_geometry() {
        assert_eq!(DOTS_PER_FRAME, 154 * 456);
        assert_eq!(MASTER_CLOCK_HZ / DOTS_PER_FRAME, 59);
    }
}
