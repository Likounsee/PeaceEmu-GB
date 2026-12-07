//! Four-channel Game Boy audio synthesis and 44.1 kHz sample queue.
use serde::{Deserialize, Serialize};
const CLOCK:u32=4_194_304;
const SAMPLE_RATE:u32=44_100;
const DUTY:[[u8;8];4]=[
    [0,0,0,0,0,0,0,1],
    [1,0,0,0,0,0,0,1],
    [1,0,0,0,0,1,1,1],
    [0,1,1,1,1,1,1,0],
];

#[derive(Debug,Clone,Copy,Default,Serialize,Deserialize)]
struct Envelope { volume:u8, initial:u8, period:u8, timer:u8, increase:bool, dac:bool }
impl Envelope {
    fn configure(&mut self,value:u8){self.initial=value>>4;self.increase=value&8!=0;self.period=value&7;self.dac=value&0xF8!=0;}
    fn trigger(&mut self){self.volume=self.initial;self.timer=if self.period==0{8}else{self.period};}
    fn clock(&mut self){if self.period==0{return;}if self.timer>0{self.timer-=1;}if self.timer==0{self.timer=self.period;if self.increase{if self.volume<15{self.volume+=1;}}else if self.volume>0{self.volume-=1;}}}
}
#[derive(Debug,Clone,Copy,Default,Serialize,Deserialize)]
struct Square { enabled:bool,duty:u8,position:u8,length:u8,length_enable:bool,frequency:u16,timer:u16,envelope:Envelope }
impl Square {
    fn period(&self)->u16{(2048-self.frequency.min(2047))*4}
    fn trigger(&mut self){if self.length==0{self.length=64;}self.timer=self.period();self.position=0;self.envelope.trigger();self.enabled=self.envelope.dac;}
    fn tick(&mut self){if self.timer>0{self.timer-=1;}if self.timer==0{self.timer=self.period();self.position=(self.position+1)&7;}}
    fn clock_length(&mut self){if self.length_enable&&self.length>0{self.length-=1;if self.length==0{self.enabled=false;}}}
    fn output(&self)->u8{if self.enabled&&self.envelope.dac&&DUTY[self.duty as usize][self.position as usize]!=0{self.envelope.volume}else{0}}
}
#[derive(Debug,Clone,Copy,Default,Serialize,Deserialize)]
struct Wave {enabled:bool,dac:bool,length:u16,length_enable:bool,frequency:u16,timer:u16,position:u8,volume_code:u8,ram:[u8;16]}
impl Wave {
    fn period(&self)->u16{(2048-self.frequency.min(2047))*2}
    fn trigger(&mut self){if self.length==0{self.length=256;}self.timer=self.period();self.position=0;self.enabled=self.dac;}
    fn tick(&mut self){if self.timer>0{self.timer-=1;}if self.timer==0{self.timer=self.period();self.position=(self.position+1)&31;}}
    fn clock_length(&mut self){if self.length_enable&&self.length>0{self.length-=1;if self.length==0{self.enabled=false;}}}
    fn output(&self)->u8{if !self.enabled||!self.dac||self.volume_code==0{return 0;}let byte=self.ram[(self.position/2) as usize];let sample=if self.position&1==0{byte>>4}else{byte&0x0F};sample>>(self.volume_code-1)}
}
#[derive(Debug,Clone,Copy,Default,Serialize,Deserialize)]
struct Noise {enabled:bool,length:u8,length_enable:bool,timer:u16,lfsr:u16,divisor:u8,shift:u8,width7:bool,envelope:Envelope}
impl Noise {
    fn period(&self)->u16{let base=match self.divisor{0=>8,n=>u16::from(n)*16};((u32::from(base)<<u32::from(self.shift)).min(u32::from(u16::MAX)) as u16).max(1)}
    fn trigger(&mut self){if self.length==0{self.length=64;}self.timer=self.period();self.lfsr=0x7FFF;self.envelope.trigger();self.enabled=self.envelope.dac;}
    fn tick(&mut self){if self.timer>0{self.timer-=1;}if self.timer==0{self.timer=self.period();let bit=(self.lfsr^(self.lfsr>>1))&1;self.lfsr=(self.lfsr>>1)|(bit<<14);if self.width7{self.lfsr=(self.lfsr&!(1<<6))|(bit<<6);}}}
    fn clock_length(&mut self){if self.length_enable&&self.length>0{self.length-=1;if self.length==0{self.enabled=false;}}}
    fn output(&self)->u8{if self.enabled&&self.envelope.dac&&self.lfsr&1==0{self.envelope.volume}else{0}}
}

/// APU with four channels, frame sequencer and fixed-capacity stereo sample queue.
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Apu {
    regs:[u8;0x16],wave:Wave,square1:Square,square2:Square,noise:Noise,
    power:bool,frame_cycles:u16,frame_step:u8,sample_phase:u32,
    samples:Box<[[i16;2]]>,read_index:usize,write_index:usize,sample_count:usize,
    sweep_shadow:u16,sweep_timer:u8,sweep_enabled:bool,sweep_negate_used:bool,
}
impl Default for Apu {fn default()->Self{Self::new()}}
impl Apu {
    pub fn new()->Self{Self{regs:[0;0x16],wave:Wave::default(),square1:Square::default(),square2:Square::default(),noise:Noise::default(),
        power:false,frame_cycles:0,frame_step:0,sample_phase:0,samples:Box::new([[0;2];2048]),read_index:0,write_index:0,sample_count:0,
        sweep_shadow:0,sweep_timer:0,sweep_enabled:false,sweep_negate_used:false}}
    pub(crate) fn is_valid(&self)->bool { self.samples.len()==2048&&self.read_index<2048&&self.write_index<2048&&self.sample_count<=2048&&self.frame_cycles<8192&&self.frame_step<8&&self.sample_phase<CLOCK&&self.square1.duty<4&&self.square2.duty<4&&self.square1.position<8&&self.square2.position<8&&self.wave.position<32&&self.wave.volume_code<4&&self.wave.length<=256&&self.noise.shift<=15&&self.noise.lfsr<=0x7FFF }
    /// Approximate documented post-boot register state when the boot ROM is skipped.
    pub fn post_boot()->Self {
        let mut a=Self::new();
        a.power=true;
        a.regs[0]=0x80;a.regs[1]=0xBF;a.regs[2]=0xF3;a.regs[3]=0xFF;a.regs[4]=0xBF;
        a.regs[6]=0x3F;a.regs[7]=0x00;a.regs[8]=0xFF;a.regs[9]=0xBF;
        a.regs[10]=0x7F;a.regs[11]=0xFF;a.regs[12]=0x9F;a.regs[13]=0xFF;a.regs[14]=0xBF;
        a.regs[16]=0xFF;a.regs[17]=0x00;a.regs[18]=0x00;a.regs[19]=0xBF;
        a.regs[20]=0x77;a.regs[21]=0xF3;
        a.square1.duty=2;a.square1.length=1;a.square1.frequency=2047;
        a.square1.envelope.configure(0xF3);a.square1.envelope.trigger();
        a.square1.enabled=true;a.square1.timer=a.square1.period();
        a.square2.duty=0;a.square2.length=1;
        a.wave.length=1;a.wave.dac=false;a.wave.enabled=false;
        a.noise.length=1;
        a
    }
    #[inline] pub fn powered(&self)->bool{self.power}
    #[inline] pub fn sample_count(&self)->usize{self.sample_count}
    pub fn read(&self,address:u16)->u8{
        match address{
            0xFF26=>0x70|(if self.power{0x80}else{0})|u8::from(self.square1.enabled)|(u8::from(self.square2.enabled)<<1)|(u8::from(self.wave.enabled)<<2)|(u8::from(self.noise.enabled)<<3),
            0xFF30..=0xFF3F=>self.wave.ram[(address-0xFF30) as usize],
            0xFF10..=0xFF25=>{let i=(address-0xFF10) as usize;let mask=match address{0xFF10=>0x80,0xFF11|0xFF16=>0x3F,0xFF14|0xFF19|0xFF1E|0xFF23=>0xBF,0xFF1A=>0x7F,0xFF1C=>0x9F,0xFF20=>0xC0,_=>0};self.regs[i]|mask},
            _=>0xFF
        }
    }
    pub fn write(&mut self,address:u16,value:u8){
        if address==0xFF26{
            let on=value&0x80!=0;
            if self.power&&!on{self.regs=[0;0x16];self.square1=Square::default();self.square2=Square::default();self.wave.enabled=false;self.noise=Noise::default();self.frame_step=0;}
            self.power=on;return;
        }
        if (0xFF30..=0xFF3F).contains(&address){self.wave.ram[(address-0xFF30) as usize]=value;return;}
        if !(0xFF10..=0xFF25).contains(&address)||!self.power{return;}
        self.regs[(address-0xFF10) as usize]=value;
        match address{
            0xFF10=>{self.sweep_negate_used=false;},
            0xFF11=>{self.square1.duty=value>>6;self.square1.length=64-(value&0x3F);},
            0xFF12=>{self.square1.envelope.configure(value);if !self.square1.envelope.dac{self.square1.enabled=false;}},
            0xFF13=>self.square1.frequency=(self.square1.frequency&0x700)|u16::from(value),
            0xFF14=>{self.square1.frequency=(self.square1.frequency&0xFF)|(u16::from(value&7)<<8);self.square1.length_enable=value&0x40!=0;if value&0x80!=0{self.trigger_square1();}},
            0xFF16=>{self.square2.duty=value>>6;self.square2.length=64-(value&0x3F);},
            0xFF17=>{self.square2.envelope.configure(value);if !self.square2.envelope.dac{self.square2.enabled=false;}},
            0xFF18=>self.square2.frequency=(self.square2.frequency&0x700)|u16::from(value),
            0xFF19=>{self.square2.frequency=(self.square2.frequency&0xFF)|(u16::from(value&7)<<8);self.square2.length_enable=value&0x40!=0;if value&0x80!=0{self.square2.trigger();}},
            0xFF1A=>{self.wave.dac=value&0x80!=0;if !self.wave.dac{self.wave.enabled=false;}},
            0xFF1B=>self.wave.length=256-u16::from(value),
            0xFF1C=>self.wave.volume_code=(value>>5)&3,
            0xFF1D=>self.wave.frequency=(self.wave.frequency&0x700)|u16::from(value),
            0xFF1E=>{self.wave.frequency=(self.wave.frequency&0xFF)|(u16::from(value&7)<<8);self.wave.length_enable=value&0x40!=0;if value&0x80!=0{self.wave.trigger();}},
            0xFF20=>self.noise.length=64-(value&0x3F),
            0xFF21=>{self.noise.envelope.configure(value);if !self.noise.envelope.dac{self.noise.enabled=false;}},
            0xFF22=>{self.noise.shift=value>>4;self.noise.width7=value&8!=0;self.noise.divisor=value&7;},
            0xFF23=>{self.noise.length_enable=value&0x40!=0;if value&0x80!=0{self.noise.trigger();}},
            _=>{}
        }
    }
    fn trigger_square1(&mut self){
        self.square1.trigger();self.sweep_shadow=self.square1.frequency;
        let nr10=self.regs[0];let period=(nr10>>4)&7;let shift=nr10&7;
        self.sweep_timer=if period==0{8}else{period};self.sweep_enabled=period!=0||shift!=0;self.sweep_negate_used=false;
        if shift!=0&&self.sweep_calculate().is_none(){self.square1.enabled=false;}
    }
    fn sweep_calculate(&mut self)->Option<u16>{
        let nr10=self.regs[0];let shift=nr10&7;let delta=self.sweep_shadow>>shift;
        let next=if nr10&8!=0{self.sweep_negate_used=true;self.sweep_shadow.checked_sub(delta)?}else{self.sweep_shadow.checked_add(delta)?};
        if next>2047{None}else{Some(next)}
    }
    fn clock_sweep(&mut self){
        if self.sweep_timer>0{self.sweep_timer-=1;}
        if self.sweep_timer==0{
            let nr10=self.regs[0];let period=(nr10>>4)&7;self.sweep_timer=if period==0{8}else{period};
            if self.sweep_enabled&&period!=0{
                if let Some(next)=self.sweep_calculate(){if nr10&7!=0{self.sweep_shadow=next;self.square1.frequency=next;self.regs[3]=next as u8;self.regs[4]=(self.regs[4]&!7)|((next>>8) as u8&7);if self.sweep_calculate().is_none(){self.square1.enabled=false;}}}
                else{self.square1.enabled=false;}
            }
        }
        if self.regs[0]&8==0&&self.sweep_negate_used{self.square1.enabled=false;}
    }
    fn clock_frame_sequencer(&mut self){
        if self.frame_step&1==0{self.square1.clock_length();self.square2.clock_length();self.wave.clock_length();self.noise.clock_length();}
        if self.frame_step==2||self.frame_step==6{self.clock_sweep();}
        if self.frame_step==7{self.square1.envelope.clock();self.square2.envelope.clock();self.noise.envelope.clock();}
        self.frame_step=(self.frame_step+1)&7;
    }
    fn mixed_sample(&self)->[i16;2]{
        if !self.power{return [0,0];}
        let channels=[self.square1.output(),self.square2.output(),self.wave.output(),self.noise.output()];
        let active=[self.square1.enabled&&self.square1.envelope.dac,self.square2.enabled&&self.square2.envelope.dac,self.wave.enabled&&self.wave.dac,self.noise.enabled&&self.noise.envelope.dac];
        let nr51=self.regs[0x15];let nr50=self.regs[0x14];
        let mut left=0i32;let mut right=0i32;
        for (i,sample) in channels.into_iter().enumerate(){if !active[i]{continue;}let centered=i32::from(sample)*2-15;if nr51&(1<<i)!=0{right+=centered;}if nr51&(1<<(i+4))!=0{left+=centered;}}
        left=left*((i32::from((nr50>>4)&7)+1))/8;
        right=right*(i32::from(nr50&7)+1)/8;
        [(left*256).clamp(i16::MIN as i32,i16::MAX as i32) as i16,(right*256).clamp(i16::MIN as i32,i16::MAX as i32) as i16]
    }
    fn push_sample(&mut self,sample:[i16;2]){
        if self.sample_count==self.samples.len(){self.read_index=(self.read_index+1)%self.samples.len();self.sample_count-=1;}
        self.samples[self.write_index]=sample;self.write_index=(self.write_index+1)%self.samples.len();self.sample_count+=1;
    }
    /// Advance master-clock dots and synthesize samples without allocating.
    pub fn tick(&mut self,dots:u32){
        if !self.power{return;}
        for _ in 0..dots{
            self.square1.tick();self.square2.tick();self.wave.tick();self.noise.tick();
            self.frame_cycles+=1;
            if self.frame_cycles==8192{self.frame_cycles=0;self.clock_frame_sequencer();}
            self.sample_phase+=SAMPLE_RATE;
            if self.sample_phase>=CLOCK{self.sample_phase-=CLOCK;let sample=self.mixed_sample();self.push_sample(sample);}
        }
    }
    /// Drain up to output.len() stereo frames into caller-owned storage.
    pub fn drain_samples(&mut self,output:&mut [[i16;2]])->usize{
        let count=output.len().min(self.sample_count);
        for slot in output.iter_mut().take(count){*slot=self.samples[self.read_index];self.read_index=(self.read_index+1)%self.samples.len();}
        self.sample_count-=count;count
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn powered_off_apu_is_silent_and_wave_ram_is_accessible(){
        let mut a=Apu::new();a.write(0xFF30,0xAB);a.write(0xFF12,0xF0);a.tick(100_000);
        assert_eq!(a.read(0xFF30),0xAB);assert_eq!(a.sample_count(),0);
    }
    #[test]fn square_channel_triggers_and_generates_stereo_samples(){
        let mut a=Apu::new();a.write(0xFF26,0x80);a.write(0xFF11,0x80);a.write(0xFF12,0xF0);
        a.write(0xFF13,0x00);a.write(0xFF14,0x80);a.write(0xFF24,0x77);a.write(0xFF25,0x11);
        a.tick(20_000);assert!(a.sample_count()>100);
        let mut out=[[0;2];32];assert_eq!(a.drain_samples(&mut out),32);
        assert!(out.iter().any(|sample|sample[0]!=0&&sample[1]!=0));
        assert_eq!(a.read(0xFF26)&1,1);
    }
    #[test]fn wave_and_noise_channels_trigger_and_report_status(){
        let mut a=Apu::new();a.write(0xFF26,0x80);
        a.write(0xFF30,0xF0);a.write(0xFF1A,0x80);a.write(0xFF1C,0x20);a.write(0xFF1E,0x80);
        a.write(0xFF21,0xF0);a.write(0xFF22,0x00);a.write(0xFF23,0x80);
        assert_eq!(a.read(0xFF26)&0x0C,0x0C);
        a.write(0xFF24,0x77);a.write(0xFF25,0xCC);a.tick(20_000);
        let mut out=[[0i16;2];64];assert_eq!(a.drain_samples(&mut out),64);
        assert!(out.iter().any(|frame|frame[0]!=0||frame[1]!=0));
    }
    #[test]fn serializable_register_state_exposes_channel_status(){
        let mut a=Apu::new();a.write(0xFF26,0x80);a.write(0xFF12,0xF0);a.write(0xFF14,0x80);
        assert_ne!(a.read(0xFF26)&1,0);
        a.write(0xFF26,0);assert_eq!(a.read(0xFF26)&0x80,0);
    }
}
