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
    /// GBA legacy mode running a DMG cartridge with monochrome compatibility.
    GbaCompatibilityDmg,
    /// GBA legacy mode running a CGB cartridge with CGB features enabled.
    GbaCompatibilityCgb,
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
    /// Force CGB silicon to run without CGB color features (DMG compatibility).
    CgbCompatibility,
    /// Run the cartridge through the Game Boy backward-compatibility mode of a GBA.
    GbaCompatibility,
}

impl HardwareMode {
    #[inline]
    pub fn has_cgb_hardware(self) -> bool {
        !matches!(self, Self::Dmg)
    }

    #[inline]
    pub fn color_features_enabled(self) -> bool {
        matches!(self, Self::Cgb | Self::GbaCompatibilityCgb)
    }

    /// The PPU uses CGB palette RAM for DMG shade indices in monochrome
    /// compatibility modes, even though CGB CPU features remain locked.
    /// GBA legacy DMG startup uses the same palette-backed compatibility path.
    #[inline]
    pub fn uses_compatibility_palette_ram(self) -> bool {
        matches!(self, Self::CgbCompatibility | Self::GbaCompatibilityDmg)
    }

    #[inline]
    pub fn is_gba_compatibility(self) -> bool {
        matches!(self, Self::GbaCompatibilityDmg | Self::GbaCompatibilityCgb)
    }

    /// KEY1 speed switching is a native CGB feature, not part of GBA legacy mode.
    #[inline]
    pub fn supports_cgb_speed_switch(self) -> bool {
        matches!(self, Self::Cgb)
    }

    /// Divider phase left by the corresponding real boot ROM at cartridge entry.
    pub(crate) fn post_boot_divider(self) -> u16 {
        match self {
            Self::Dmg => 0xABCC,
            Self::CgbCompatibility => 0x2678,
            Self::Cgb => 0x1EA0,
            Self::GbaCompatibilityDmg => 0x267C,
            Self::GbaCompatibilityCgb => 0x1EA4,
        }
    }

    /// LCD position at cartridge entry after the boot ROM has completed.
    /// The GBA and CGB compatibility paths have longer, model-specific handoffs.
    pub(crate) fn post_boot_ppu_position(self) -> (u8, u16) {
        match self {
            Self::Dmg => (153, 405),
            Self::CgbCompatibility => (148, 361),
            Self::Cgb => (144, 173),
            Self::GbaCompatibilityDmg => (148, 365),
            Self::GbaCompatibilityCgb => (144, 177),
        }
    }
}

impl ModelSelection {
    pub fn resolve(self, cgb_flag: u8) -> HardwareMode {
        match self {
            Self::Dmg => HardwareMode::Dmg,
            Self::Cgb if matches!(cgb_flag, 0x80 | 0xC0) => HardwareMode::Cgb,
            Self::Cgb => HardwareMode::CgbCompatibility,
            Self::CgbCompatibility => HardwareMode::CgbCompatibility,
            Self::GbaCompatibility if matches!(cgb_flag, 0x80 | 0xC0) => {
                HardwareMode::GbaCompatibilityCgb
            }
            Self::GbaCompatibility => HardwareMode::GbaCompatibilityDmg,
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
        assert_eq!(ModelSelection::Cgb.resolve(0), HardwareMode::CgbCompatibility);
        assert_eq!(ModelSelection::CgbCompatibility.resolve(0x00), HardwareMode::CgbCompatibility);
        assert_eq!(ModelSelection::CgbCompatibility.resolve(0x80), HardwareMode::CgbCompatibility);
        assert_eq!(ModelSelection::Cgb.resolve(0x80), HardwareMode::Cgb);
        assert!(!HardwareMode::CgbCompatibility.color_features_enabled());
        assert!(HardwareMode::CgbCompatibility.has_cgb_hardware());
    }

    #[test]
    fn gba_dmg_compatibility_uses_palette_ram_without_enabling_cgb_cpu_features() {
        let mode = HardwareMode::GbaCompatibilityDmg;
        assert!(mode.has_cgb_hardware());
        assert!(!mode.color_features_enabled());
        assert!(mode.uses_compatibility_palette_ram());
        assert!(!mode.supports_cgb_speed_switch());
    }

    #[test]
    fn auto_selection_uses_header_capability_bits() {
        assert_eq!(ModelSelection::Auto.resolve(0x00), HardwareMode::Dmg);
        assert_eq!(ModelSelection::Auto.resolve(0x80), HardwareMode::Cgb);
        assert_eq!(ModelSelection::Auto.resolve(0xC0), HardwareMode::Cgb);
        assert_eq!(ModelSelection::Dmg.resolve(0xC0), HardwareMode::Dmg);
        assert_eq!(ModelSelection::Cgb.resolve(0x00), HardwareMode::CgbCompatibility);
    }

    #[test]
    fn gba_compatibility_selects_the_correct_legacy_hardware_profile() {
        assert_eq!(
            ModelSelection::GbaCompatibility.resolve(0x00),
            HardwareMode::GbaCompatibilityDmg
        );
        assert_eq!(
            ModelSelection::GbaCompatibility.resolve(0x80),
            HardwareMode::GbaCompatibilityCgb
        );
        assert_eq!(
            ModelSelection::GbaCompatibility.resolve(0xC0),
            HardwareMode::GbaCompatibilityCgb
        );
        assert!(HardwareMode::GbaCompatibilityDmg.is_gba_compatibility());
        assert!(HardwareMode::GbaCompatibilityCgb.is_gba_compatibility());
        assert!(!HardwareMode::GbaCompatibilityDmg.color_features_enabled());
        assert!(HardwareMode::GbaCompatibilityCgb.color_features_enabled());
    }
}
