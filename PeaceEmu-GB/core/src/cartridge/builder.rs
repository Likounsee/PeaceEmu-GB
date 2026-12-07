use std::path::{Path, PathBuf};

use memmem::{Searcher, TwoWaySearcher};
use num_traits::FromPrimitive;

use super::super::overrides;
use super::super::{GBAError, GBAResult};
use super::BackupMedia;
use super::Cartridge;
use super::backup::eeprom::*;
use super::backup::flash::*;
use super::backup::{BackupFile, BackupType};
use super::gpio::Gpio;
use super::header;

use super::loader::{LoadRom, load_from_bytes, load_from_file};

#[derive(Debug)]
#[allow(dead_code)]
pub enum GpioDeviceType {
    Rtc,
    SolarSensor,
    Gyro,
    None,
}

#[derive(Debug)]
pub struct GamepakBuilder {
    path: Option<PathBuf>,
    bytes: Option<Box<[u8]>>,
    save_path: Option<PathBuf>,
    save_type: BackupType,
    gpio_device: GpioDeviceType,
    create_backup_file: bool,
}

impl Default for GamepakBuilder {
    fn default() -> Self {
        Self {
            save_type: BackupType::AutoDetect,
            path: None,
            save_path: None,
            bytes: None,
            gpio_device: GpioDeviceType::None,
            create_backup_file: true,
        }
    }
}

impl GamepakBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_buffer(mut self, bytes: Box<[u8]>) -> Self {
        self.bytes = Some(bytes);
        self
    }

    pub fn buffer(mut self, bytes: &[u8]) -> Self {
        self.bytes = Some(bytes.into());
        self
    }

    pub fn file(mut self, path: &Path) -> Self {
        self.path = Some(path.to_path_buf());
        self
    }

    pub fn save_path(mut self, path: &Path) -> Self {
        self.save_path = Some(path.to_path_buf());
        self
    }

    pub fn save_type(mut self, save_type: BackupType) -> Self {
        self.save_type = save_type;
        self
    }

    pub fn with_sram(mut self) -> Self {
        self.save_type = BackupType::Sram;
        self
    }

    pub fn with_flash128k(mut self) -> Self {
        self.save_type = BackupType::Flash1M;
        self
    }

    pub fn with_flash64k(mut self) -> Self {
        self.save_type = BackupType::Flash512;
        self
    }

    pub fn with_eeprom(mut self) -> Self {
        self.save_type = BackupType::Eeprom;
        self
    }

    pub fn without_backup_to_file(mut self) -> Self {
        self.create_backup_file = false;
        self
    }

    pub fn with_rtc(mut self) -> Self {
        self.gpio_device = GpioDeviceType::Rtc;
        self
    }

    pub fn build(mut self) -> GBAResult<Cartridge> {
        let (bytes, symbols) = if let Some(bytes) = self.bytes {
            match load_from_bytes(Vec::from(bytes))? {
                #[cfg(feature = "elf_support")]
                LoadRom::Elf { data, symbols } => Ok((data, Some(symbols))),
                LoadRom::Raw(data) => Ok((data, None)),
            }
        } else if let Some(path) = &self.path {
            match load_from_file(path)? {
                #[cfg(feature = "elf_support")]
                LoadRom::Elf { data, symbols } => Ok((data, Some(symbols))),
                LoadRom::Raw(data) => Ok((data, None)),
            }
        } else {
            Err(GBAError::CartridgeLoadError(
                "either provide file() or buffer()".to_string(),
            ))
        }?;

        let header = header::parse(&bytes)?;
        info!("Loaded ROM: {:?}", header);

        if !self.create_backup_file {
            self.save_path = None;
        } else if self.save_path.is_none() {
            if let Some(path) = &self.path {
                self.save_path = Some(path.with_extension(BACKUP_FILE_EXT));
            } else {
                warn!("can't create save file as no save path was provided")
            }
        }

        let mut save_type = self.save_type;
        let mut gpio_device = self.gpio_device;

        if let Some(overrides) = overrides::get_game_overrides(&header.game_code) {
            info!(
                "Found game overrides for {}: {:#?}",
                header.game_code, overrides
            );
            if let Some(override_save_type) = overrides.save_type() {
                if save_type == BackupType::None {
                    info!("Explicit no-save selection takes priority over the game override");
                } else {
                    if override_save_type != save_type && save_type != BackupType::AutoDetect {
                        warn!(
                            "Forced save type {:?} takes priority of {:?}",
                            save_type, override_save_type
                        );
                    }
                    save_type = override_save_type;
                }
            }

            if overrides.force_rtc() {
                match gpio_device {
                    GpioDeviceType::None => gpio_device = GpioDeviceType::Rtc,
                    GpioDeviceType::Rtc => {}
                    _ => {
                        warn!(
                            "Can't use RTC due to forced gpio device type {:?}",
                            gpio_device
                        );
                    }
                }
            }
        }

        if save_type == BackupType::AutoDetect {
            if let Some(detected) = detect_backup_type(&bytes) {
                info!("Detected Backup: {:?}", detected);
                save_type = detected;
            } else {
                warn!("could not detect backup save type");
            }
        }

        let backup = create_backup(save_type, self.save_path);

        let gpio = match gpio_device {
            GpioDeviceType::None => None,
            GpioDeviceType::Rtc => {
                info!("Emulating RTC!");
                Some(Gpio::new_rtc())
            }
            unsupported => {
                return Err(GBAError::CartridgeLoadError(format!(
                    "GPIO device {unsupported:?} is not implemented"
                )));
            }
        };

        let size = bytes.len();
        Ok(Cartridge {
            header,
            gpio,
            bytes: bytes.into_boxed_slice(),
            size,
            backup,
            symbols,
        })
    }
}

const BACKUP_FILE_EXT: &str = "sav";
fn create_backup(backup_type: BackupType, rom_path: Option<PathBuf>) -> BackupMedia {
    let backup_path = rom_path.map(|rom_path| rom_path.with_extension(BACKUP_FILE_EXT));
    match backup_type {
        BackupType::Flash | BackupType::Flash512 => {
            BackupMedia::Flash(Flash::new(backup_path, FlashSize::Flash64k))
        }
        BackupType::Flash1M => BackupMedia::Flash(Flash::new(backup_path, FlashSize::Flash128k)),
        BackupType::Sram => BackupMedia::Sram(BackupFile::new(0x8000, backup_path)),
        BackupType::Eeprom => BackupMedia::Eeprom(EepromController::new(backup_path)),
        BackupType::AutoDetect | BackupType::None => BackupMedia::Undetected,
    }
}

fn detect_backup_type(bytes: &[u8]) -> Option<BackupType> {
    const ID_STRINGS: &[&str] = &["EEPROM", "SRAM", "FLASH_", "FLASH512_", "FLASH1M_"];

    for (i, ids) in ID_STRINGS.iter().enumerate() {
        let search = TwoWaySearcher::new(ids.as_bytes());
        if search.search_in(bytes).is_some() {
            return Some(BackupType::from_u8(i as u8).unwrap());
        }
    }
    None
}


#[cfg(test)]
mod backup_selection_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEST_FILE: AtomicUsize = AtomicUsize::new(0);

    fn test_save_path(label: &str) -> PathBuf {
        let id = NEXT_TEST_FILE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "peaceemu-gba-{label}-{}-{id}.sav",
            std::process::id()
        ))
    }

    #[test]
    fn games_without_save_memory_do_not_create_external_files() {
        let path = test_save_path("none");
        let _ = std::fs::remove_file(&path);

        let backup = create_backup(BackupType::None, Some(path.clone()));

        assert!(matches!(backup, BackupMedia::Undetected));
        assert!(!path.exists(), "a no-save game must not create a .sav file");
    }

    #[test]
    fn undetected_games_do_not_create_external_files() {
        let path = test_save_path("undetected");
        let _ = std::fs::remove_file(&path);

        assert_eq!(detect_backup_type(b"ROM without a backup marker"), None);
        let backup = create_backup(BackupType::AutoDetect, Some(path.clone()));

        assert!(matches!(backup, BackupMedia::Undetected));
        assert!(!path.exists(), "an undetected game must not create a .sav file");
    }

    #[test]
    fn owned_rom_buffer_keeps_the_file_backed_save_path() {
        let rom_path = test_save_path("owned-buffer");
        let save_path = rom_path.with_extension("sav");
        let _ = std::fs::remove_file(&save_path);

        let mut bytes = vec![0u8; 0x200];
        bytes[0xa0..0xac].copy_from_slice(b"EEPROM TEST ");
        bytes[0xac..0xb0].copy_from_slice(b"OWND");
        bytes[0xb0..0xb2].copy_from_slice(b"01");
        bytes[0xb2] = 0x96;

        let cartridge = GamepakBuilder::new()
            .file(&rom_path)
            .take_buffer(bytes.into_boxed_slice())
            .with_sram()
            .build()
            .expect("owned ROM bytes should load with a file-backed save path");

        assert!(matches!(cartridge.backup, BackupMedia::Sram(_)));
        assert!(save_path.exists());
        assert_eq!(std::fs::metadata(&save_path).unwrap().len(), 0x8000);
        drop(cartridge);
        std::fs::remove_file(save_path).unwrap();
    }

    #[test]
    fn games_with_sram_create_a_persistent_save_file() {
        let path = test_save_path("sram");
        let _ = std::fs::remove_file(&path);

        {
            let backup = create_backup(BackupType::Sram, Some(path.clone()));
            assert!(matches!(backup, BackupMedia::Sram(_)));
            assert!(path.exists(), "an SRAM game must create its .sav file");
            assert_eq!(std::fs::metadata(&path).unwrap().len(), 0x8000);
        }

        let _ = std::fs::remove_file(path);
    }
}
