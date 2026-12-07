/// Hardware mode selected for a cartridge.
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HardwareMode {
    /// Original monochrome Game Boy hardware.
    Dmg,
    /// Game Boy Color hardware with color features enabled.
    Cgb,
    /// CGB silicon running a DMG-only cartridge in compatibility mode.
    CgbCompatibility,
}

/// Policy used when choosing the hardware model for a ROM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ModelSelection {
    /// Use CGB hardware for CGB-capable cartridges, otherwise DMG.
    #[default]
    Auto,
    /// Force original monochrome hardware.
    Dmg,
    /// Force Game Boy Color hardware.
    Cgb,
}

impl HardwareMode {
    #[inline] pub fn has_cgb_hardware(self) -> bool { !matches!(self, Self::Dmg) }
    #[inline] pub fn color_features_enabled(self) -> bool { matches!(self, Self::Cgb) }
}

impl ModelSelection {
    pub fn resolve(self, cgb_flag: u8) -> HardwareMode {
        match self {
            Self::Dmg => HardwareMode::Dmg,
            Self::Cgb if matches!(cgb_flag, 0x80 | 0xC0) => HardwareMode::Cgb,
            Self::Cgb => HardwareMode::CgbCompatibility,
            Self::Auto if matches!(cgb_flag, 0x80 | 0xC0) => HardwareMode::Cgb,
            Self::Auto => HardwareMode::Dmg,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forcing_cgb_on_a_dmg_only_rom_uses_compatibility_mode() {
        assert_eq!(ModelSelection::Cgb.resolve(0),HardwareMode::CgbCompatibility);
        assert_eq!(ModelSelection::Cgb.resolve(0x80),HardwareMode::Cgb);
        assert!(!HardwareMode::CgbCompatibility.color_features_enabled());
        assert!(HardwareMode::CgbCompatibility.has_cgb_hardware());
    }

    #[test]
    fn auto_selection_uses_header_capability_bits() {
        assert_eq!(ModelSelection::Auto.resolve(0x00), HardwareMode::Dmg);
        assert_eq!(ModelSelection::Auto.resolve(0x80), HardwareMode::Cgb);
        assert_eq!(ModelSelection::Auto.resolve(0xC0), HardwareMode::Cgb);
        assert_eq!(ModelSelection::Dmg.resolve(0xC0), HardwareMode::Dmg);
        assert_eq!(ModelSelection::Cgb.resolve(0x00), HardwareMode::CgbCompatibility);
    }
}
