//! SM83 programmable divider and timer. One tick is one CPU T-cycle.
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timer {
    divider: u16,
    tima: u8,
    tma: u8,
    tac: u8,
    reload_delay: u8,
}
impl Default for Timer {
    fn default()->Self { Self { divider:0, tima:0, tma:0, tac:0, reload_delay:0 } }
}
impl Timer {
    pub fn new()->Self { Self::default() }
    pub fn with_divider(divider:u16)->Self { Self { divider,tima:0,tma:0,tac:0,reload_delay:0 } }
    #[inline] pub fn divider(&self)->u16 { self.divider }
    #[inline] pub fn tima(&self)->u8 { self.tima }
    #[inline] pub fn tma(&self)->u8 { self.tma }
    #[inline] pub fn tac(&self)->u8 { self.tac|0xF8 }
    #[inline] fn timer_signal(&self)->bool {
        if self.tac&4==0 { return false; }
        let bit=match self.tac&3 {0=>9,1=>3,2=>5,_=>7};
        self.divider&(1<<bit)!=0
    }
    #[inline] fn increment_tima(&mut self) {
        if self.reload_delay!=0 { return; }
        let (next,overflow)=self.tima.overflowing_add(1);
        self.tima=next;
        if overflow { self.reload_delay=4; }
    }
    #[inline] fn edge_transition(&mut self,old:bool,new:bool) {
        if old&&!new { self.increment_tima(); }
    }
    /// Advance exactly t_cycles; returns true when the timer requests IF bit 2.
    pub fn tick(&mut self,t_cycles:u32)->bool {
        let mut interrupt=false;
        for _ in 0..t_cycles {
            if self.reload_delay>0 {
                self.reload_delay-=1;
                if self.reload_delay==0 { self.tima=self.tma; interrupt=true; }
            }
            let old=self.timer_signal();
            self.divider=self.divider.wrapping_add(1);
            let new=self.timer_signal();
            self.edge_transition(old,new);
        }
        interrupt
    }
    pub fn read(&self,address:u16)->u8 {
        match address {0xFF04=>(self.divider>>8) as u8,0xFF05=>self.tima,0xFF06=>self.tma,0xFF07=>self.tac(),_=>0xFF}
    }
    pub fn write(&mut self,address:u16,value:u8) {
        match address {
            0xFF04=>{let old=self.timer_signal();self.divider=0;let new=self.timer_signal();self.edge_transition(old,new);}
            0xFF05=>{self.tima=value;if self.reload_delay>1{self.reload_delay=0;}},
            0xFF06=>self.tma=value,
            0xFF07=>{let old=self.timer_signal();self.tac=value&7;let new=self.timer_signal();self.edge_transition(old,new);},
            _=>{}
        }
    }
    pub fn reset(&mut self){*self=Self::default();}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn divider_increments_at_cpu_clock_rate(){let mut t=Timer::new();assert!(!t.tick(255));assert_eq!(t.read(0xFF04),0);t.tick(1);assert_eq!(t.read(0xFF04),1);}
    #[test] fn tima_frequency_selection_uses_falling_edges(){
        let mut t=Timer::new();t.write(0xFF07,0b101);t.tick(15);assert_eq!(t.tima(),0);t.tick(1);assert_eq!(t.tima(),1);
    }
    #[test] fn overflow_reloads_tma_and_requests_interrupt_after_four_cycles(){
        let mut t=Timer::new();t.write(0xFF06,0xA7);t.write(0xFF05,0xFF);t.write(0xFF07,0b101);
        t.tick(16);assert_eq!(t.tima(),0);assert!(!t.tick(3));assert_eq!(t.tima(),0);assert!(t.tick(1));assert_eq!(t.tima(),0xA7);
    }
    #[test] fn writing_divider_can_cause_a_falling_edge(){
        let mut t=Timer::new();t.write(0xFF07,0b101);t.tick(8);assert_eq!(t.tima(),0);t.write(0xFF04,0);assert_eq!(t.tima(),1);
    }
}
