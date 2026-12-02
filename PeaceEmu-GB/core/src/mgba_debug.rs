/// mGBA 0.8.1 Debug peripheral support
use std::str;

use log::Level;
use log::log;

use super::arm7tdmi::memory::BusIO;
use crate::iodev::consts::{REG_DEBUG_ENABLE, REG_DEBUG_FLAGS, REG_DEBUG_STRING};

pub const DEBUG_STRING_SIZE: usize = 0x100;

#[derive(Clone, Serialize, Deserialize)]
pub struct DebugPort {
    enable: bool,
    flags: DebugFlags,
    debug_string: Box<[u8]>,
}

impl Default for DebugPort {
    fn default() -> Self {
        DebugPort {
            enable: false,
            flags: DebugFlags(0),
            debug_string: vec![0; DEBUG_STRING_SIZE].into_boxed_slice(),
        }
    }
}

impl DebugPort {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn is_debug_access(x: u32) -> bool {
        x == REG_DEBUG_ENABLE
            || x == REG_DEBUG_FLAGS
            || (x >= REG_DEBUG_STRING && x < REG_DEBUG_STRING + (DEBUG_STRING_SIZE as u32))
    }

    pub fn read(&mut self, addr: u32) -> u16 {
        if !self.enable {
            return 0;
        }
        match addr {
            REG_DEBUG_ENABLE => 0x1DEA,
            REG_DEBUG_FLAGS => self.flags.0,
            x if x >= REG_DEBUG_STRING && x < REG_DEBUG_STRING + (DEBUG_STRING_SIZE as u32) => {
                self.debug_string.read_16(addr - REG_DEBUG_STRING)
            }
            _ => 0,
        }
    }

    pub fn write(&mut self, addr: u32, value: u16) {
        match addr {
            REG_DEBUG_ENABLE => {
                self.enable = value == 0xC0DE;
                info!("mGBA log enabled: {}", self.enable);
            }
            REG_DEBUG_FLAGS => {
                if self.enable {
                    self.flags.0 = value;
                    self.debug();
                }
            }
            x if x >= REG_DEBUG_STRING && x <= REG_DEBUG_STRING + (DEBUG_STRING_SIZE as u32) => {
                if self.enable {
                    self.debug_string.write_16(addr - REG_DEBUG_STRING, value);
                }
            }
            _ => trace!("ignored invalid mGBA debug write at {addr:#010x}"),
        }
    }

    fn debug(&mut self) {
        if self.flags.send() {
            let message = String::from_utf8_lossy(&self.debug_string);

            let level: Level = match self.flags.level() {
                0 | 1 => Level::Error,
                2 => Level::Warn,
                3 => Level::Info,
                4 => Level::Debug,
                invalid => {
                    warn!("mGBA debug port requested invalid log level {invalid}; using warning");
                    Level::Warn
                }
            };

            log!(level, "[mGBA mLOG]: {}", message);

            for i in self.debug_string.iter_mut() {
                *i = 0;
            }

            self.flags.set_send(false);
        }
    }
}

bitfield! {
    #[derive(Clone, Serialize, Deserialize)]
    pub struct DebugFlags(u16);
    impl Debug;
    u16;
    pub into usize, level, _: 3, 0;
    pub send, set_send: 8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_debug_message_and_level_do_not_crash() {
        let mut port = DebugPort::new();
        port.enable = true;
        port.flags = DebugFlags((1 << 8) | 0x0f);
        port.debug_string[0] = 0xff;

        port.debug();

        assert!(!port.flags.send());
        assert!(port.debug_string.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn debug_string_end_address_is_exclusive() {
        assert!(DebugPort::is_debug_access(
            REG_DEBUG_STRING + DEBUG_STRING_SIZE as u32 - 2
        ));
        assert!(!DebugPort::is_debug_access(
            REG_DEBUG_STRING + DEBUG_STRING_SIZE as u32
        ));
    }

    #[test]
    fn invalid_debug_write_is_ignored() {
        let mut port = DebugPort::new();
        port.write(REG_DEBUG_STRING + DEBUG_STRING_SIZE as u32, 0xffff);
        assert!(port.debug_string.iter().all(|byte| *byte == 0));
    }
}
