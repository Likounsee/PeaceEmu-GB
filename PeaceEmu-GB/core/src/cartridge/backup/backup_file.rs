use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use serde::de::{self, Deserialize, Deserializer, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeStruct, Serializer};

use super::BackupMemoryInterface;

#[derive(Debug)]
pub struct BackupFile {
    size: usize,
    path: Option<PathBuf>,
    file: Option<File>,
    buffer: Vec<u8>,
}

impl Clone for BackupFile {
    fn clone(&self) -> Self {
        // Clone the already-open handle instead of reopening its path. This
        // preserves the exact active file even if the directory entry is
        // replaced after the cartridge was loaded, and never flushes a stale
        // buffer as a side effect of cloning.
        let file = self.file.as_ref().and_then(|file| {
            file.try_clone()
                .map_err(|error| {
                    log::error!("failed to clone active cartridge save handle: {error}");
                    error
                })
                .ok()
        });

        Self {
            size: self.size,
            path: self.path.clone(),
            file,
            buffer: self.buffer.clone(),
        }
    }
}

impl Serialize for BackupFile {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("BackupFile", 2)?;
        state.serialize_field("size", &self.size)?;
        state.serialize_field("path", &self.path)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for BackupFile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BackupFileVisitor;

        impl<'de> Visitor<'de> for BackupFileVisitor {
            type Value = BackupFile;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("struct BackupFile")
            }

            fn visit_seq<V>(self, mut seq: V) -> Result<BackupFile, V::Error>
            where
                V: SeqAccess<'de>,
            {
                let size = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                // Validate the allocation size before decoding the serialized
                // path, which is also untrusted and may otherwise allocate.
                const MAX_BACKUP_MEMORY_SIZE: usize = 0x2_0000;
                if size == 0 || size > MAX_BACKUP_MEMORY_SIZE {
                    return Err(de::Error::custom("invalid cartridge backup memory size"));
                }
                // A save-state path is never opened or trusted. Consume it only
                // to preserve the legacy serialized struct layout.
                let _serialized_path: Option<PathBuf> = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                Ok(BackupFile {
                    size,
                    path: None,
                    file: None,
                    buffer: vec![0xff; size],
                })
            }
        }

        const FIELDS: &[&str] = &["size", "path"];
        deserializer.deserialize_struct("BackupFile", FIELDS, BackupFileVisitor)
    }
}

impl BackupFile {
    /// Opens a persistent cartridge save, or creates an in-memory save when no path is supplied.
    ///
    /// Disk failures are reported through the logger and do not crash emulation. In that case,
    /// the in-memory save remains usable for the current session, but cannot survive a restart.
    pub fn new(size: usize, path: Option<PathBuf>) -> BackupFile {
        let mut file = None;
        let mut buffer = vec![0xff; size];

        if let Some(save_path) = path.as_ref() {
            if let Some(parent) = save_path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                if let Err(error) = fs::create_dir_all(parent) {
                    log::error!("failed to create save directory {}: {error}", parent.display());
                }
            }

            match OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .open(save_path)
            {
                Ok(mut opened) => {
                    let mut existing = Vec::new();
                    match opened.read_to_end(&mut existing) {
                        Ok(_) => {
                            let copy_len = existing.len().min(size);
                            buffer[..copy_len].copy_from_slice(&existing[..copy_len]);
                            if existing.len() != size {
                                log::debug!(
                                    "resizing cartridge save {} from {} to {} bytes",
                                    save_path.display(),
                                    existing.len(),
                                    size
                                );
                            }
                            if let Err(error) = persist_buffer(&mut opened, &buffer) {
                                log::error!(
                                    "failed to initialize cartridge save {}: {error}",
                                    save_path.display()
                                );
                            }
                            file = Some(opened);
                        }
                        Err(error) => {
                            log::error!(
                                "failed to read cartridge save {}: {error}",
                                save_path.display()
                            );
                        }
                    }
                }
                Err(error) => {
                    log::error!(
                        "failed to open cartridge save {}: {error}",
                        save_path.display()
                    );
                }
            }
        }

        BackupFile {
            size,
            path,
            file,
            buffer,
        }
    }

    /// Remove host filesystem ownership from a save-state copy while retaining
    /// the in-memory backup bytes.
    pub(crate) fn detach_persistence(&mut self) {
        self.path = None;
        self.file = None;
    }

    /// Reset a decoded backup to bounded in-memory storage with known geometry.
    /// Used by the constructor that restores a save-state without a host save path.
    pub(crate) fn reset_in_memory(&mut self, size: usize) {
        self.size = size;
        self.path = None;
        self.file = None;
        self.buffer = vec![0xff; size];
    }

    /// Rebind decoded save-state memory to the already-open backing file
    /// owned by the currently loaded cartridge. Serialized paths are never
    /// trusted for filesystem access.
    pub(crate) fn rebind_persistence_from(
        &mut self,
        active: &Self,
        preserve_decoded_memory: bool,
    ) {
        if !preserve_decoded_memory {
            // Legacy states have no independent backup snapshot. Keep the
            // decoded geometry, but seed it from the currently active save so
            // older states do not replace user data with deserializer defaults.
            self.buffer.fill(0xff);
            let copy_len = self.buffer.len().min(active.buffer.len());
            self.buffer[..copy_len].copy_from_slice(&active.buffer[..copy_len]);
        }
        self.path = active.path.clone();
        self.file = active.file.as_ref().and_then(|file| {
            file.try_clone()
                .map_err(|error| {
                    log::error!("failed to clone active cartridge save handle: {error}");
                    error
                })
                .ok()
        });
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buffer
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.buffer
    }

    /// Restore a save-state snapshot without changing the configured save geometry.
    /// A mismatched snapshot is rejected so corrupted state data cannot resize or
    /// overwrite a valid cartridge save with an unexpected layout.
    pub(crate) fn restore_snapshot(&mut self, snapshot: &[u8]) -> bool {
        if snapshot.len() != self.buffer.len() {
            log::warn!(
                "ignored cartridge save-state snapshot with size {} (expected {})",
                snapshot.len(),
                self.buffer.len()
            );
            return false;
        }

        self.buffer.copy_from_slice(snapshot);
        self.flush();
        true
    }

    pub fn flush(&mut self) {
        if let Some(file) = &mut self.file {
            if let Err(error) = persist_buffer(file, &self.buffer) {
                let location = self.path.as_deref().map_or_else(
                    || "<unknown>".to_owned(),
                    |path| path.display().to_string(),
                );
                log::error!("failed to flush cartridge save {location}: {error}");
            }
        }
    }
}

fn persist_buffer(file: &mut File, buffer: &[u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(buffer)?;
    file.set_len(buffer.len() as u64)?;
    file.flush()
}

impl BackupMemoryInterface for BackupFile {
    fn write(&mut self, offset: usize, value: u8) {
        let Some(byte) = self.buffer.get_mut(offset) else {
            log::warn!(
                "ignored out-of-range cartridge save write at {offset} (size {})",
                self.size
            );
            return;
        };

        *byte = value;
        if let Some(file) = &mut self.file {
            if let Err(error) = file
                .seek(SeekFrom::Start(offset as u64))
                .and_then(|_| file.write_all(&[value]))
            {
                let location = self.path.as_deref().map_or_else(
                    || "<unknown>".to_owned(),
                    |path| path.display().to_string(),
                );
                log::error!("failed to write cartridge save {location}: {error}");
            }
        }
    }

    fn read(&self, offset: usize) -> u8 {
        self.buffer.get(offset).copied().unwrap_or(0xff)
    }

    fn resize(&mut self, new_size: usize) {
        self.size = new_size;
        self.buffer.resize(new_size, 0xff);
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEST_FILE: AtomicUsize = AtomicUsize::new(0);

    fn test_save_path() -> PathBuf {
        let id = NEXT_TEST_FILE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "peaceemu-gba-backup-file-{}-{id}.sav",
            std::process::id()
        ))
    }

    #[test]
    fn deserialization_never_opens_or_modifies_the_serialized_path() {
        let path = test_save_path();
        let original = [0x5a; 8];
        fs::write(&path, original).unwrap();

        // Simulate a crafted save-state whose BackupFile path targets an
        // unrelated user file. The serialized path must be consumed but ignored.
        let encoded_state = BackupFile {
            size: 16,
            path: Some(path.clone()),
            file: None,
            buffer: vec![0x42; 16],
        };
        let config = bincode::config::standard();
        let bytes = bincode::serde::encode_to_vec(&encoded_state, config).unwrap();
        let (decoded, consumed): (BackupFile, usize) =
            bincode::serde::decode_from_slice(&bytes, config).unwrap();

        assert_eq!(consumed, bytes.len());
        assert_eq!(decoded.size, 16);
        assert!(decoded.path.is_none());
        assert!(decoded.file.is_none());
        assert_eq!(decoded.bytes(), &[0xff; 16]);
        assert_eq!(fs::read(&path).unwrap(), original);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn deserialization_rejects_untrusted_backup_sizes_before_allocation() {
        let encoded_state = BackupFile {
            size: usize::MAX,
            path: None,
            file: None,
            buffer: Vec::new(),
        };
        let config = bincode::config::standard();
        let bytes = bincode::serde::encode_to_vec(&encoded_state, config).unwrap();

        assert!(bincode::serde::decode_from_slice::<BackupFile, _>(&bytes, config).is_err());
    }

    #[test]
    fn decoded_save_memory_rebinds_only_to_the_active_cartridge_file() {
        let path = test_save_path();
        let mut active = BackupFile::new(16, Some(path.clone()));
        active.bytes_mut().fill(0x37);
        active.flush();
        let mut decoded = BackupFile::new(16, None);

        decoded.rebind_persistence_from(&active, false);
        assert_eq!(decoded.path.as_ref(), Some(&path));
        assert_eq!(decoded.bytes(), active.bytes(), "legacy states without a snapshot must retain the active save contents");
        assert!(decoded.restore_snapshot(&[0xa5; 16]));
        assert_eq!(fs::read(&path).unwrap(), &[0xa5; 16]);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn in_memory_save_does_not_create_a_file() {
        let mut save = BackupFile::new(16, None);
        save.write(3, 0x42);
        assert_eq!(save.read(3), 0x42);
        assert_eq!(save.read(16), 0xff);
    }

    #[test]
    fn cloning_in_memory_save_preserves_its_contents_and_is_independent() {
        let mut original = BackupFile::new(16, None);
        original.write(3, 0x42);
        original.write(12, 0xA5);

        let mut cloned = original.clone();
        assert_eq!(cloned.bytes(), original.bytes());

        cloned.write(3, 0x11);
        assert_eq!(cloned.read(3), 0x11);
        assert_eq!(original.read(3), 0x42);
        assert_eq!(original.read(12), 0xA5);
    }

    #[test]
    fn persistent_save_survives_reopening() {
        let path = test_save_path();
        let _ = fs::remove_file(&path);

        {
            let mut save = BackupFile::new(32, Some(path.clone()));
            save.write(7, 0x5a);
            save.flush();
        }

        let reopened = BackupFile::new(32, Some(path.clone()));
        assert_eq!(reopened.read(7), 0x5a);
        assert_eq!(fs::metadata(&path).unwrap().len(), 32);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn cloning_persistent_save_does_not_flush_a_stale_snapshot() {
        let path = test_save_path();
        let _ = fs::remove_file(&path);

        let mut original = BackupFile::new(16, Some(path.clone()));
        original.bytes_mut()[5] = 0x37;

        let cloned = original.clone();
        assert_eq!(cloned.bytes(), original.bytes());

        // Clone must not persist uncommitted in-memory edits as a side effect.
        let disk_before_write = fs::read(&path).unwrap();
        assert_eq!(disk_before_write[5], 0xff);

        // The clone remains a functional independent view of the same save file.
        let mut cloned = cloned;
        cloned.write(6, 0xA5);
        let disk_after_write = fs::read(&path).unwrap();
        assert_eq!(disk_after_write[5], 0xff);
        assert_eq!(disk_after_write[6], 0xA5);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn restoring_snapshot_updates_memory_and_persistent_storage() {
        let path = test_save_path();
        let _ = fs::remove_file(&path);
        let mut save = BackupFile::new(16, Some(path.clone()));
        save.bytes_mut().fill(0x42);
        save.flush();

        let snapshot = [0xA5; 16];
        assert!(save.restore_snapshot(&snapshot));
        assert_eq!(save.bytes(), &snapshot);

        let reopened = BackupFile::new(16, Some(path.clone()));
        assert_eq!(reopened.bytes(), &snapshot);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn invalid_snapshot_is_rejected_without_mutating_memory_or_disk() {
        let path = test_save_path();
        let _ = fs::remove_file(&path);
        let mut save = BackupFile::new(16, Some(path.clone()));
        save.bytes_mut().fill(0x37);
        save.flush();

        assert!(!save.restore_snapshot(&[0xA5; 15]));
        assert_eq!(save.bytes(), &[0x37; 16]);

        let reopened = BackupFile::new(16, Some(path.clone()));
        assert_eq!(reopened.bytes(), &[0x37; 16]);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn save_file_is_resized_to_the_detected_hardware_size() {
        let path = test_save_path();
        fs::write(&path, [0x12; 8]).unwrap();

        let save = BackupFile::new(16, Some(path.clone()));
        assert_eq!(save.bytes().len(), 16);
        assert_eq!(&save.bytes()[..8], &[0x12; 8]);
        assert_eq!(&save.bytes()[8..], &[0xff; 8]);
        assert_eq!(fs::metadata(&path).unwrap().len(), 16);

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn out_of_range_access_does_not_panic() {
        let mut save = BackupFile::new(4, None);
        save.write(4, 0x11);
        assert_eq!(save.read(4), 0xff);
        assert_eq!(save.bytes(), &[0xff; 4]);
    }
}
