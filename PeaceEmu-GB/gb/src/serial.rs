//! Serial shift register for the GB link port.
use serde::{Deserialize, Serialize};
#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
pub struct SerialPort {
    sb:u8, sc:u8, shift:u8, bits_left:u8, clock:u16, active:bool,
    #[serde(skip)] transmitted:u8,
    #[serde(skip)] completed_byte:Option<u8>,
}
impl Default for SerialPort {
    fn default()->Self {Self{sb:0,sc:0x7E,shift:0,bits_left:0,clock:0,active:false,transmitted:0,completed_byte:None}}
}
impl SerialPort {
    pub fn new()->Self{Self::default()}
    #[inline] pub fn read_sb(&self)->u8{self.sb}
    #[inline] pub fn read_sc(&self,cgb:bool)->u8{0x7C|(self.sc&0x81)|if cgb{self.sc&0x02}else{0x02}}
    #[inline] pub fn active(&self)->bool{self.active}
    /// Take the most recently completed transmitted byte, if any.
    pub fn take_completed_byte(&mut self)->Option<u8>{self.completed_byte.take()}
    #[inline] pub fn output_bit(&self)->u8{self.shift>>7}
    pub fn write_sb(&mut self,value:u8){self.sb=value;if self.active{self.shift=value;}}
    pub fn write_sc(&mut self,value:u8,cgb:bool){
        self.sc=value&if cgb{0x83}else{0x81};
        if value&0x80!=0 {
            self.active=true;self.bits_left=8;self.clock=0;self.shift=self.sb;self.transmitted=0;
        } else {self.active=false;self.bits_left=0;}
    }
    #[inline] fn period(&self,cgb:bool)->u16{if cgb&&self.sc&2!=0{16}else{512}}
    fn shift_bit(&mut self,incoming:u8)->bool {
        if !self.active{return false;}
        self.transmitted=(self.transmitted<<1)|(self.shift>>7);
        self.shift=(self.shift<<1)|(incoming&1);
        self.bits_left-=1;
        self.sb=self.shift;
        if self.bits_left==0 {self.active=false;self.sc&=!0x80;self.completed_byte=Some(self.transmitted);true}else{false}
    }
    /// Advance internal-clock transfers. Incoming cable level is high when disconnected.
    pub fn tick(&mut self,t_cycles:u32,cgb:bool)->bool {
        if !self.active||self.sc&1==0{return false;}
        self.clock=self.clock.saturating_add(t_cycles.min(u32::from(u16::MAX)) as u16);
        let period=self.period(cgb);
        let mut complete=false;
        while self.active&&self.clock>=period {
            self.clock-=period;
            complete|=self.shift_bit(1);
        }
        complete
    }
    /// Supply one external clock edge; returns true when the byte completes.
    pub fn external_clock(&mut self,incoming_bit:u8)->bool {
        if self.active&&self.sc&1==0 {self.shift_bit(incoming_bit)}else{false}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn internal_clock_shifts_eight_bits_and_finishes(){
        let mut s=SerialPort::new();s.write_sb(0xA5);s.write_sc(0x81,false);
        assert!(s.active());assert!(!s.tick(4095,false));assert!(s.tick(1,false));
        assert_eq!(s.read_sb(),0xFF);assert!(!s.active());
    }
    #[test] fn completed_byte_reports_the_actual_outgoing_serial_data(){
        let mut s=SerialPort::new();s.write_sb(0xA5);s.write_sc(0x81,false);
        assert_eq!(s.take_completed_byte(),None);
        assert!(s.tick(4096,false));
        assert_eq!(s.take_completed_byte(),Some(0xA5));
        assert_eq!(s.take_completed_byte(),None);
    }
    #[test] fn cgb_fast_clock_and_external_clock_are_supported(){
        let mut fast=SerialPort::new();fast.write_sb(0x00);fast.write_sc(0x83,true);
        assert!(fast.tick(128,true));assert_eq!(fast.read_sb(),0xFF);
        let mut external=SerialPort::new();external.write_sb(0x80);external.write_sc(0x80,false);
        for bit in [1,0,1,0,1,0,1] {assert!(!external.external_clock(bit));}
        assert!(external.external_clock(0));assert_eq!(external.read_sb(),0xAA);
    }
}
