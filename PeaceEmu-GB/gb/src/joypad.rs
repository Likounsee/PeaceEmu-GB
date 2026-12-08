//! Active-low eight-button Game Boy joypad matrix.
use serde::{Deserialize, Serialize};
#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[repr(u8)]
pub enum JoypadButton { Right=0,Left=1,Up=2,Down=3,A=4,B=5,Select=6,Start=7 }

#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
pub struct Joypad { select:u8, pressed:u8 }
impl Default for Joypad {fn default()->Self{Self{select:0x30,pressed:0}}}
impl Joypad {
    pub fn new()->Self{Self::default()}
    /// DMG post-boot P1 state (both button groups selected).
    pub fn post_boot()->Self{Self{select:0x00,pressed:0}}
    /// CGB/AGB boot ROMs leave both button groups unselected (P1 reads $FF).
    pub(crate) fn post_boot_for_mode(mode:crate::HardwareMode)->Self {
        Self{select:if mode.has_cgb_hardware(){0x30}else{0x00},pressed:0}
    }
    #[inline] pub fn read(&self)->u8 {
        let mut low=0x0F;
        if self.select&0x10==0 {low&=!(self.pressed as u8)&0x0F;}
        if self.select&0x20==0 {low&=!((self.pressed>>4) as u8)&0x0F;}
        0xC0|self.select|low
    }
    /// Select input rows; returns true if a newly selected held key creates a falling edge.
    pub fn write(&mut self,value:u8)->bool {
        let old=self.read()&0x0F;
        self.select=value&0x30;
        let new=self.read()&0x0F;
        old&!new!=0
    }
    /// Returns true on a selected 1-to-0 input transition (joypad interrupt edge).
    pub fn set_button(&mut self,button:JoypadButton,pressed:bool)->bool {
        let old=self.read()&0x0F;
        let mask=1u8<<(button as u8);
        if pressed {self.pressed|=mask;} else {self.pressed&=!mask;}
        let new=self.read()&0x0F;
        old&!new!=0
    }
    #[inline] pub fn pressed_mask(&self)->u8{self.pressed}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn groups_are_selected_active_low_and_independent(){
        let mut p=Joypad::new();p.set_button(JoypadButton::A,true);
        assert_eq!(p.read()&0x0F,0x0F);
        p.write(0x10);assert_eq!(p.read()&0x0F,0x0E);
        p.write(0x20);assert_eq!(p.read()&0x0F,0x0F);
        p.set_button(JoypadButton::Left,true);assert_eq!(p.read()&0x0F,0x0D);
    }
    #[test] fn selecting_a_row_with_a_held_button_generates_an_edge(){
        let mut p=Joypad::new();p.set_button(JoypadButton::A,true);
        assert!(p.write(0x10));
    }
    #[test] fn interrupt_edge_only_occurs_for_selected_pressed_buttons(){
        let mut p=Joypad::new();p.write(0x10);
        assert!(p.set_button(JoypadButton::A,true));
        assert!(!p.set_button(JoypadButton::A,true));
    }
}
