use num_derive::{FromPrimitive, ToPrimitive};

#[derive(Debug, ToPrimitive, FromPrimitive, PartialEq, Eq, Clone, Copy)]
#[repr(u8)]
pub enum Keys {
    ButtonA = 0,
    ButtonB = 1,
    Select = 2,
    Start = 3,
    Right = 4,
    Left = 5,
    Up = 6,
    Down = 7,
    ButtonR = 8,
    ButtonL = 9,
}

pub const NUM_KEYS: usize = 10;
pub const KEYINPUT_ALL_RELEASED: u16 = 0b1111111111;

#[derive(Debug, ToPrimitive, FromPrimitive, PartialEq, Eq)]
#[repr(u8)]
pub enum KeyState {
    Pressed = 0,
    Released = 1,
}

impl From<KeyState> for bool {
    fn from(val: KeyState) -> Self {
        match val {
            KeyState::Pressed => false,
            KeyState::Released => true,
        }
    }
}

/// Returns whether the currently pressed keys satisfy KEYCNT's selected-key
/// condition. KEYINPUT is active-low; KEYCNT bit 15 selects OR (clear) or AND
/// (set) semantics.
pub fn irq_condition(keyinput: u16, keycnt: u16) -> bool {
    let selected = keycnt & 0x03ff;
    if selected == 0 {
        return false;
    }

    let pressed = !keyinput & selected;
    if keycnt & (1 << 15) != 0 {
        pressed == selected
    } else {
        pressed != 0
    }
}

/// Returns true when an enabled KEYCNT condition changes from false to true.
pub fn irq_triggered(
    previous_keyinput: u16,
    current_keyinput: u16,
    keycnt: u16,
    interrupt_enabled: bool,
) -> bool {
    keycnt & (1 << 14) != 0
        && interrupt_enabled
        && !irq_condition(previous_keyinput, keycnt)
        && irq_condition(current_keyinput, keycnt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_irq_or_condition_matches_any_selected_pressed_key() {
        let keycnt = (1 << 14) | (1 << Keys::ButtonA as u16) | (1 << Keys::ButtonB as u16);
        assert!(!irq_condition(KEYINPUT_ALL_RELEASED, keycnt));
        assert!(irq_condition(KEYINPUT_ALL_RELEASED & !(1 << Keys::ButtonA as u16), keycnt));
        assert!(irq_condition(KEYINPUT_ALL_RELEASED & !(1 << Keys::ButtonB as u16), keycnt));
    }

    #[test]
    fn key_irq_and_condition_requires_every_selected_key() {
        let keycnt = (1 << 15) | (1 << Keys::ButtonA as u16) | (1 << Keys::ButtonB as u16);
        let only_a = KEYINPUT_ALL_RELEASED & !(1 << Keys::ButtonA as u16);
        let both = only_a & !(1 << Keys::ButtonB as u16);
        assert!(!irq_condition(only_a, keycnt));
        assert!(irq_condition(both, keycnt));
    }

    #[test]
    fn keypad_irq_requires_enable_bits_and_a_rising_condition_edge() {
        let keycnt = (1 << 14) | (1 << Keys::ButtonA as u16);
        let pressed = KEYINPUT_ALL_RELEASED & !(1 << Keys::ButtonA as u16);

        assert!(!irq_triggered(KEYINPUT_ALL_RELEASED, pressed, keycnt, false));
        assert!(irq_triggered(KEYINPUT_ALL_RELEASED, pressed, keycnt, true));
        assert!(!irq_triggered(pressed, pressed, keycnt, true));
        assert!(!irq_triggered(pressed, KEYINPUT_ALL_RELEASED, keycnt, true));
    }

    #[test]
    fn key_irq_with_no_selected_keys_never_matches() {
        assert!(!irq_condition(0, 1 << 14));
        assert!(!irq_condition(KEYINPUT_ALL_RELEASED, 1 << 15));
    }
}
