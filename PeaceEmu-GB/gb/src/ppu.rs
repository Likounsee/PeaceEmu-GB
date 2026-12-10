//! Dot-stepped DMG/CGB background/window fetcher and object fetch sequencer.
//! BG and OBJ pixels use independent bounded FIFOs and are composed at pixel output.
use serde::{Deserialize, Serialize};
use crate::{HardwareMode, MemoryBus, SCREEN_HEIGHT, SCREEN_WIDTH};

const WHITE:u32=0xFFFF_FFFF;
const LIGHT:u32=0xFFAA_AAAA;
const DARK:u32=0xFF55_5555;
const BLACK:u32=0xFF00_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PpuMode { HBlank=0, VBlank=1, OamSearch=2, Transfer=3 }

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct Sprite { y:i16, x:i16, tile:u8, attr:u8, index:u8 }

/// One decoded background/window pixel waiting in the PPU's hardware-style FIFO.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct BgFifoPixel {
    color:u8,
    palette:u8,
    priority:bool,
    window:bool,
}

/// One non-transparent object pixel waiting to be composed with the BG pixel.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct ObjFifoPixel {
    color:u8,
    palette:u8,
    behind_bg:bool,
    index:u8,
    priority_x:i16,
    valid:bool,
}

fn default_obj_line()->[ObjFifoPixel;16] {
    [ObjFifoPixel::default();16]
}

/// One selected object decoded for the current scanline's render pass.
#[derive(Debug, Clone, Copy)]
struct SpriteLineFetch {
    x:i16,
    index:u8,
    attr:u8,
    low:u8,
    high:u8,
}

/// Pixel-producing PPU. tick consumes LCD dots, not CPU machine cycles.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ppu {
    dot:u16,
    line:u8,
    mode:PpuMode,
    stat_line:bool,
    window_line:u8,
    line_rendered:bool,
    frame_count:u64,
    framebuffer:Box<[u32]>,
    bg_ids:Box<[u8]>,
    bg_priority:Box<[bool]>,
    /// End-exclusive mode-3 dot; 456 means the FIFO has not emitted pixel 160 yet.
    transfer_end:u16,
    lcd_enabled:bool,
    /// First ten Y-matching OAM entries sampled during this line's mode-2 scan.
    selected_sprites:[Sprite;10],
    selected_sprite_count:u8,
    /// Two-tile ring buffer shared by the BG and window fetcher.
    bg_fifo:[BgFifoPixel;16],
    bg_fifo_head:u8,
    bg_fifo_len:u8,
    /// Fetcher phases: map, low byte, high byte, FIFO push.
    bg_fetch_phase:u8,
    bg_fetch_phase_dots:u8,
    bg_fetch_tile_x:u8,
    bg_fetch_tile:u8,
    bg_fetch_attr:u8,
    bg_fetch_low:u8,
    bg_fetch_high:u8,
    bg_fetch_row:u8,
    bg_fetch_bank:u8,
    bg_fetch_data_address:u16,
    bg_fetch_pixel_offset:u8,
    bg_fetch_window:bool,
    bg_fetch_initialized:bool,
    bg_startup_dots:u8,
    bg_discard_pixels:u8,
    bg_output_x:u16,
    window_started:bool,
    window_used_this_line:bool,
    /// Fixed-size OBJ shift FIFO, ordered from the next pixel to leave the LCD pipeline.
    #[serde(default="default_obj_line")]
    obj_line:[ObjFifoPixel;16],
    #[serde(default)] obj_fetched_mask:u16,
    #[serde(default)] obj_fetch_active:bool,
    #[serde(default)] obj_fetch_slot:u8,
    #[serde(default)] obj_fetch_elapsed:u8,
    #[serde(default)] obj_fetch_stall:u8,
    #[serde(default)] obj_fetch_attr:u8,
    #[serde(default)] obj_fetch_bank:u8,
    #[serde(default)] obj_fetch_address:u16,
    #[serde(default)] obj_fetch_low:u8,
    #[serde(default)] obj_fetch_high:u8,
}

/// Exact version-eight PPU payload, whose OBJ overlay was indexed by absolute screen X.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PpuSaveStateV8 {
    dot:u16,line:u8,mode:PpuMode,stat_line:bool,window_line:u8,line_rendered:bool,
    frame_count:u64,framebuffer:Box<[u32]>,bg_ids:Box<[u8]>,bg_priority:Box<[bool]>,
    transfer_end:u16,lcd_enabled:bool,selected_sprites:[Sprite;10],selected_sprite_count:u8,
    bg_fifo:[BgFifoPixel;16],bg_fifo_head:u8,bg_fifo_len:u8,
    bg_fetch_phase:u8,bg_fetch_phase_dots:u8,bg_fetch_tile_x:u8,
    bg_fetch_tile:u8,bg_fetch_attr:u8,bg_fetch_low:u8,bg_fetch_high:u8,
    bg_fetch_row:u8,bg_fetch_bank:u8,bg_fetch_data_address:u16,bg_fetch_pixel_offset:u8,
    bg_fetch_window:bool,bg_fetch_initialized:bool,bg_startup_dots:u8,bg_discard_pixels:u8,
    bg_output_x:u16,window_started:bool,window_used_this_line:bool,
    obj_line:Box<[ObjFifoPixel]>,obj_fetched_mask:u16,obj_fetch_active:bool,
    obj_fetch_slot:u8,obj_fetch_elapsed:u8,obj_fetch_stall:u8,obj_fetch_attr:u8,
    obj_fetch_bank:u8,obj_fetch_address:u16,obj_fetch_low:u8,obj_fetch_high:u8,
}

impl PpuSaveStateV8 {
    pub(crate) fn from_current(ppu:&Ppu)->Self {
        let mut obj_line=vec![ObjFifoPixel::default();SCREEN_WIDTH].into_boxed_slice();
        let start=usize::from(ppu.bg_output_x);
        for offset in 0..16 {
            if let Some(pixel)=obj_line.get_mut(start+offset) {
                *pixel=ppu.obj_line[offset];
            }
        }
        Self {
            dot:ppu.dot,line:ppu.line,mode:ppu.mode,stat_line:ppu.stat_line,
            window_line:ppu.window_line,line_rendered:ppu.line_rendered,frame_count:ppu.frame_count,
            framebuffer:ppu.framebuffer.clone(),bg_ids:ppu.bg_ids.clone(),bg_priority:ppu.bg_priority.clone(),
            transfer_end:if ppu.transfer_end==456 {252} else {ppu.transfer_end},lcd_enabled:ppu.lcd_enabled,
            selected_sprites:ppu.selected_sprites,selected_sprite_count:ppu.selected_sprite_count,
            bg_fifo:ppu.bg_fifo,bg_fifo_head:ppu.bg_fifo_head,bg_fifo_len:ppu.bg_fifo_len,
            bg_fetch_phase:ppu.bg_fetch_phase,bg_fetch_phase_dots:ppu.bg_fetch_phase_dots,
            bg_fetch_tile_x:ppu.bg_fetch_tile_x,bg_fetch_tile:ppu.bg_fetch_tile,
            bg_fetch_attr:ppu.bg_fetch_attr,bg_fetch_low:ppu.bg_fetch_low,bg_fetch_high:ppu.bg_fetch_high,
            bg_fetch_row:ppu.bg_fetch_row,bg_fetch_bank:ppu.bg_fetch_bank,
            bg_fetch_data_address:ppu.bg_fetch_data_address,bg_fetch_pixel_offset:ppu.bg_fetch_pixel_offset,
            bg_fetch_window:ppu.bg_fetch_window,bg_fetch_initialized:ppu.bg_fetch_initialized,
            bg_startup_dots:ppu.bg_startup_dots,bg_discard_pixels:ppu.bg_discard_pixels,
            bg_output_x:ppu.bg_output_x,window_started:ppu.window_started,
            window_used_this_line:ppu.window_used_this_line,obj_line,
            obj_fetched_mask:ppu.obj_fetched_mask,obj_fetch_active:ppu.obj_fetch_active,
            obj_fetch_slot:ppu.obj_fetch_slot,obj_fetch_elapsed:ppu.obj_fetch_elapsed,
            obj_fetch_stall:ppu.obj_fetch_stall,obj_fetch_attr:ppu.obj_fetch_attr,
            obj_fetch_bank:ppu.obj_fetch_bank,obj_fetch_address:ppu.obj_fetch_address,
            obj_fetch_low:ppu.obj_fetch_low,obj_fetch_high:ppu.obj_fetch_high,
        }
    }

    pub(crate) fn into_current(self)->Ppu {
        let mut ppu=Ppu::new();
        ppu.dot=self.dot;ppu.line=self.line;ppu.mode=self.mode;ppu.stat_line=self.stat_line;
        ppu.window_line=self.window_line;ppu.line_rendered=self.line_rendered;ppu.frame_count=self.frame_count;
        ppu.framebuffer=self.framebuffer;ppu.bg_ids=self.bg_ids;ppu.bg_priority=self.bg_priority;
        ppu.transfer_end=self.transfer_end;ppu.lcd_enabled=self.lcd_enabled;
        ppu.selected_sprites=self.selected_sprites;ppu.selected_sprite_count=self.selected_sprite_count;
        ppu.bg_fifo=self.bg_fifo;ppu.bg_fifo_head=self.bg_fifo_head;ppu.bg_fifo_len=self.bg_fifo_len;
        ppu.bg_fetch_phase=self.bg_fetch_phase;ppu.bg_fetch_phase_dots=self.bg_fetch_phase_dots;
        ppu.bg_fetch_tile_x=self.bg_fetch_tile_x;ppu.bg_fetch_tile=self.bg_fetch_tile;
        ppu.bg_fetch_attr=self.bg_fetch_attr;ppu.bg_fetch_low=self.bg_fetch_low;ppu.bg_fetch_high=self.bg_fetch_high;
        ppu.bg_fetch_row=self.bg_fetch_row;ppu.bg_fetch_bank=self.bg_fetch_bank;
        ppu.bg_fetch_data_address=self.bg_fetch_data_address;ppu.bg_fetch_pixel_offset=self.bg_fetch_pixel_offset;
        ppu.bg_fetch_window=self.bg_fetch_window;ppu.bg_fetch_initialized=self.bg_fetch_initialized;
        ppu.bg_startup_dots=self.bg_startup_dots;ppu.bg_discard_pixels=self.bg_discard_pixels;
        ppu.bg_output_x=self.bg_output_x;ppu.window_started=self.window_started;
        ppu.window_used_this_line=self.window_used_this_line;
        if self.line<144 && self.mode==PpuMode::Transfer {
            let start=usize::from(self.bg_output_x);
            for offset in 0..16 {
                if let Some(pixel)=self.obj_line.get(start+offset) {
                    ppu.obj_line[offset]=*pixel;
                }
            }
        }
        ppu.obj_fetched_mask=self.obj_fetched_mask;ppu.obj_fetch_active=self.obj_fetch_active;
        ppu.obj_fetch_slot=self.obj_fetch_slot;ppu.obj_fetch_elapsed=self.obj_fetch_elapsed;
        ppu.obj_fetch_stall=self.obj_fetch_stall;ppu.obj_fetch_attr=self.obj_fetch_attr;
        ppu.obj_fetch_bank=self.obj_fetch_bank;ppu.obj_fetch_address=self.obj_fetch_address;
        ppu.obj_fetch_low=self.obj_fetch_low;ppu.obj_fetch_high=self.obj_fetch_high;
        ppu
    }
}

/// Exact version-4 PPU payload shape, kept solely for save-state migration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PpuSaveStateV4 {
    dot:u16,
    line:u8,
    mode:PpuMode,
    stat_line:bool,
    window_line:u8,
    line_rendered:bool,
    frame_count:u64,
    framebuffer:Box<[u32]>,
    bg_ids:Box<[u8]>,
    bg_priority:Box<[bool]>,
    transfer_end:u16,
    lcd_enabled:bool,
}

impl PpuSaveStateV4 {
    pub(crate) fn from_current(ppu:&Ppu)->Self {
        Self {
            dot:ppu.dot,line:ppu.line,mode:ppu.mode,stat_line:ppu.stat_line,
            window_line:ppu.window_line,line_rendered:ppu.line_rendered,
            frame_count:ppu.frame_count,framebuffer:ppu.framebuffer.clone(),
            bg_ids:ppu.bg_ids.clone(),bg_priority:ppu.bg_priority.clone(),
            transfer_end:if ppu.transfer_end==456 {252} else {ppu.transfer_end},lcd_enabled:ppu.lcd_enabled,
        }
    }

    pub(crate) fn into_current(self)->Ppu {
        Ppu {
            dot:self.dot,line:self.line,mode:self.mode,stat_line:self.stat_line,
            window_line:self.window_line,line_rendered:self.line_rendered,
            frame_count:self.frame_count,framebuffer:self.framebuffer,bg_ids:self.bg_ids,
            bg_priority:self.bg_priority,transfer_end:self.transfer_end,lcd_enabled:self.lcd_enabled,
            selected_sprites:[Sprite::default();10],selected_sprite_count:0,
            bg_fifo:[BgFifoPixel::default();16],bg_fifo_head:0,bg_fifo_len:0,
            bg_fetch_phase:0,bg_fetch_phase_dots:0,bg_fetch_tile_x:0,
            bg_fetch_tile:0,bg_fetch_attr:0,bg_fetch_low:0,bg_fetch_high:0,
            bg_fetch_row:0,bg_fetch_bank:0,bg_fetch_data_address:0,bg_fetch_pixel_offset:0,
            bg_fetch_window:false,bg_fetch_initialized:false,bg_startup_dots:0,
            bg_discard_pixels:0,bg_output_x:0,window_started:false,window_used_this_line:false,
            obj_line:default_obj_line(),obj_fetched_mask:0,obj_fetch_active:false,
            obj_fetch_slot:0,obj_fetch_elapsed:0,obj_fetch_stall:0,obj_fetch_attr:0,
            obj_fetch_bank:0,obj_fetch_address:0,obj_fetch_low:0,obj_fetch_high:0,
        }
    }
}

/// Exact pre-FIFO PPU payload shape used by save-state versions 5 and 6.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PpuSaveStateV5 {
    dot:u16,line:u8,mode:PpuMode,stat_line:bool,window_line:u8,line_rendered:bool,
    frame_count:u64,framebuffer:Box<[u32]>,bg_ids:Box<[u8]>,bg_priority:Box<[bool]>,
    transfer_end:u16,lcd_enabled:bool,selected_sprites:[Sprite;10],selected_sprite_count:u8,
}

impl PpuSaveStateV5 {
    pub(crate) fn from_current(ppu:&Ppu)->Self {
        Self {
            dot:ppu.dot,line:ppu.line,mode:ppu.mode,stat_line:ppu.stat_line,
            window_line:ppu.window_line,line_rendered:ppu.line_rendered,
            frame_count:ppu.frame_count,framebuffer:ppu.framebuffer.clone(),
            bg_ids:ppu.bg_ids.clone(),bg_priority:ppu.bg_priority.clone(),
            transfer_end:if ppu.transfer_end==456 {252} else {ppu.transfer_end},lcd_enabled:ppu.lcd_enabled,
            selected_sprites:ppu.selected_sprites,selected_sprite_count:ppu.selected_sprite_count,
        }
    }

    pub(crate) fn into_current(self)->Ppu {
        let mut ppu=Ppu::new();
        ppu.dot=self.dot;ppu.line=self.line;ppu.mode=self.mode;ppu.stat_line=self.stat_line;
        ppu.window_line=self.window_line;ppu.line_rendered=self.line_rendered;ppu.frame_count=self.frame_count;
        ppu.framebuffer=self.framebuffer;ppu.bg_ids=self.bg_ids;ppu.bg_priority=self.bg_priority;
        ppu.transfer_end=self.transfer_end;ppu.lcd_enabled=self.lcd_enabled;
        ppu.selected_sprites=self.selected_sprites;ppu.selected_sprite_count=self.selected_sprite_count;
        ppu
    }
}

/// Exact version-seven PPU payload shape, before the dot-scheduled OBJ fetcher.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PpuSaveStateV6 {
    dot:u16,line:u8,mode:PpuMode,stat_line:bool,window_line:u8,line_rendered:bool,
    frame_count:u64,framebuffer:Box<[u32]>,bg_ids:Box<[u8]>,bg_priority:Box<[bool]>,
    transfer_end:u16,lcd_enabled:bool,selected_sprites:[Sprite;10],selected_sprite_count:u8,
    bg_fifo:[BgFifoPixel;16],bg_fifo_head:u8,bg_fifo_len:u8,
    bg_fetch_phase:u8,bg_fetch_phase_dots:u8,bg_fetch_tile_x:u8,
    bg_fetch_tile:u8,bg_fetch_attr:u8,bg_fetch_low:u8,bg_fetch_high:u8,
    bg_fetch_row:u8,bg_fetch_bank:u8,bg_fetch_data_address:u16,bg_fetch_pixel_offset:u8,
    bg_fetch_window:bool,bg_fetch_initialized:bool,bg_startup_dots:u8,bg_discard_pixels:u8,
    bg_output_x:u16,window_started:bool,window_used_this_line:bool,
}

impl PpuSaveStateV6 {
    pub(crate) fn from_current(ppu:&Ppu)->Self {
        Self {
            dot:ppu.dot,line:ppu.line,mode:ppu.mode,stat_line:ppu.stat_line,
            window_line:ppu.window_line,line_rendered:ppu.line_rendered,
            frame_count:ppu.frame_count,framebuffer:ppu.framebuffer.clone(),
            bg_ids:ppu.bg_ids.clone(),bg_priority:ppu.bg_priority.clone(),
            transfer_end:if ppu.transfer_end==456 {252} else {ppu.transfer_end},lcd_enabled:ppu.lcd_enabled,
            selected_sprites:ppu.selected_sprites,selected_sprite_count:ppu.selected_sprite_count,
            bg_fifo:ppu.bg_fifo,bg_fifo_head:ppu.bg_fifo_head,bg_fifo_len:ppu.bg_fifo_len,
            bg_fetch_phase:ppu.bg_fetch_phase,bg_fetch_phase_dots:ppu.bg_fetch_phase_dots,
            bg_fetch_tile_x:ppu.bg_fetch_tile_x,bg_fetch_tile:ppu.bg_fetch_tile,
            bg_fetch_attr:ppu.bg_fetch_attr,bg_fetch_low:ppu.bg_fetch_low,bg_fetch_high:ppu.bg_fetch_high,
            bg_fetch_row:ppu.bg_fetch_row,bg_fetch_bank:ppu.bg_fetch_bank,
            bg_fetch_data_address:ppu.bg_fetch_data_address,bg_fetch_pixel_offset:ppu.bg_fetch_pixel_offset,
            bg_fetch_window:ppu.bg_fetch_window,bg_fetch_initialized:ppu.bg_fetch_initialized,
            bg_startup_dots:ppu.bg_startup_dots,bg_discard_pixels:ppu.bg_discard_pixels,
            bg_output_x:ppu.bg_output_x,window_started:ppu.window_started,
            window_used_this_line:ppu.window_used_this_line,
        }
    }

    pub(crate) fn into_current(self)->Ppu {
        let mut ppu=Ppu::new();
        ppu.dot=self.dot;ppu.line=self.line;ppu.mode=self.mode;ppu.stat_line=self.stat_line;
        ppu.window_line=self.window_line;ppu.line_rendered=self.line_rendered;ppu.frame_count=self.frame_count;
        ppu.framebuffer=self.framebuffer;ppu.bg_ids=self.bg_ids;ppu.bg_priority=self.bg_priority;
        ppu.transfer_end=self.transfer_end;ppu.lcd_enabled=self.lcd_enabled;
        ppu.selected_sprites=self.selected_sprites;ppu.selected_sprite_count=self.selected_sprite_count;
        ppu.bg_fifo=self.bg_fifo;ppu.bg_fifo_head=self.bg_fifo_head;ppu.bg_fifo_len=self.bg_fifo_len;
        ppu.bg_fetch_phase=self.bg_fetch_phase;ppu.bg_fetch_phase_dots=self.bg_fetch_phase_dots;
        ppu.bg_fetch_tile_x=self.bg_fetch_tile_x;ppu.bg_fetch_tile=self.bg_fetch_tile;
        ppu.bg_fetch_attr=self.bg_fetch_attr;ppu.bg_fetch_low=self.bg_fetch_low;ppu.bg_fetch_high=self.bg_fetch_high;
        ppu.bg_fetch_row=self.bg_fetch_row;ppu.bg_fetch_bank=self.bg_fetch_bank;
        ppu.bg_fetch_data_address=self.bg_fetch_data_address;ppu.bg_fetch_pixel_offset=self.bg_fetch_pixel_offset;
        ppu.bg_fetch_window=self.bg_fetch_window;ppu.bg_fetch_initialized=self.bg_fetch_initialized;
        ppu.bg_startup_dots=self.bg_startup_dots;ppu.bg_discard_pixels=self.bg_discard_pixels;
        ppu.bg_output_x=self.bg_output_x;ppu.window_started=self.window_started;
        ppu.window_used_this_line=self.window_used_this_line;
        // A v7 state has no OBJ fetch cursor. Finish an in-flight line through
        // the compatibility renderer rather than dropping already-passed OBJ pixels.
        if ppu.line<144 && ppu.mode==PpuMode::Transfer {
            ppu.bg_fetch_initialized=false;
        }
        ppu
    }
}
impl Default for Ppu {
    fn default()->Self { Self::new() }
}
impl Ppu {
    pub fn new()->Self {
        Self { dot:0,line:0,mode:PpuMode::VBlank,stat_line:false,window_line:0,
            line_rendered:false,frame_count:0,framebuffer:Box::new([WHITE;SCREEN_WIDTH*SCREEN_HEIGHT]),
            bg_ids:Box::new([0;SCREEN_WIDTH]),bg_priority:Box::new([false;SCREEN_WIDTH]),transfer_end:252,lcd_enabled:true,
            selected_sprites:[Sprite::default();10],selected_sprite_count:0,
            bg_fifo:[BgFifoPixel::default();16],bg_fifo_head:0,bg_fifo_len:0,
            bg_fetch_phase:0,bg_fetch_phase_dots:0,bg_fetch_tile_x:0,
            bg_fetch_tile:0,bg_fetch_attr:0,bg_fetch_low:0,bg_fetch_high:0,
            bg_fetch_row:0,bg_fetch_bank:0,bg_fetch_data_address:0,bg_fetch_pixel_offset:0,
            bg_fetch_window:false,bg_fetch_initialized:false,bg_startup_dots:0,
            bg_discard_pixels:0,bg_output_x:0,window_started:false,window_used_this_line:false,
            obj_line:default_obj_line(),obj_fetched_mask:0,obj_fetch_active:false,
            obj_fetch_slot:0,obj_fetch_elapsed:0,obj_fetch_stall:0,obj_fetch_attr:0,
            obj_fetch_bank:0,obj_fetch_address:0,obj_fetch_low:0,obj_fetch_high:0 }
    }
    /// Construct the LCD state left by the selected hardware boot ROM.
    pub(crate) fn post_boot(mode: HardwareMode, bus: &mut MemoryBus) -> Self {
        let (line, dot) = mode.post_boot_ppu_position();
        let visible_ly = if line == 153 && dot >= 4 { 0 } else { line };
        let stat = if mode.has_cgb_hardware() { 0x81 } else { 0x85 };
        let mut ppu = Self::new();
        ppu.dot = dot;
        ppu.line = line;
        ppu.mode = PpuMode::VBlank;
        ppu.stat_line = false;
        ppu.window_line = 0;
        ppu.line_rendered = false;
        ppu.transfer_end = 252;
        ppu.lcd_enabled = true;
        ppu.selected_sprites=[Sprite::default();10];
        ppu.selected_sprite_count=0;
        ppu.reset_background_pipeline();
        bus.ppu_set_ly(visible_ly);
        bus.ppu_set_stat(stat);
        ppu
    }

    pub(crate) fn reset_for_boot(&mut self){self.dot=0;self.line=0;self.mode=PpuMode::HBlank;self.stat_line=false;self.window_line=0;self.line_rendered=false;self.transfer_end=252;self.lcd_enabled=false;self.selected_sprites=[Sprite::default();10];self.selected_sprite_count=0;self.reset_background_pipeline();}
        pub(crate) fn is_valid(&self)->bool {
            self.dot<456&&self.line<154
                &&self.framebuffer.len()==SCREEN_WIDTH*SCREEN_HEIGHT
                &&self.bg_ids.len()==SCREEN_WIDTH&&self.bg_priority.len()==SCREEN_WIDTH
                &&self.window_line<=144&&(252..=456).contains(&self.transfer_end)
                &&self.selected_sprite_count<=10&&self.bg_fifo_head<16&&self.bg_fifo_len<=16
                &&self.obj_fetched_mask&!0x03FF==0
                &&self.obj_fetch_slot<10&&self.obj_fetch_elapsed<=11&&self.obj_fetch_bank<2
                &&{
                    let selected_mask=if self.selected_sprite_count==10 {
                        0x03FF
                    } else {
                        (1u16<<self.selected_sprite_count)-1
                    };
                    self.obj_fetched_mask&!selected_mask==0
                }
                &&(!self.obj_fetch_active
                    ||(self.bg_fetch_initialized&&self.mode==PpuMode::Transfer
                        &&self.obj_fetch_stall>=6&&self.obj_fetch_stall<=11
                        &&self.obj_fetch_elapsed>0&&self.obj_fetch_elapsed<self.obj_fetch_stall
                        &&self.obj_fetch_slot<self.selected_sprite_count
                        &&self.obj_fetched_mask&(1u16<<self.obj_fetch_slot)!=0
                        &&(0x8000..=0x8FFF).contains(&self.obj_fetch_address)
                        &&self.obj_fetch_address&1==0))
                &&self.bg_fetch_phase<4&&self.bg_fetch_phase_dots<2&&self.bg_fetch_tile_x<32
                &&self.bg_fetch_row<8&&self.bg_fetch_bank<2&&self.bg_fetch_pixel_offset<8
                &&self.bg_startup_dots<=12&&self.bg_discard_pixels<=7
                &&self.bg_output_x<=SCREEN_WIDTH as u16
                &&(!self.window_used_this_line||self.window_started)
                &&(!self.bg_fetch_window||self.window_started)
                &&(!self.bg_fetch_initialized
                    ||(self.line<144&&self.mode==PpuMode::Transfer
                        &&self.dot>=80&&self.dot<=self.transfer_end
                        &&if self.bg_output_x==SCREEN_WIDTH as u16 {
                            self.transfer_end!=456&&self.transfer_end==self.dot
                        } else {
                            self.transfer_end==456
                        }))
        }
    /// Convert a pre-dynamic-mode-3 save state to the FIFO completion contract.
    /// Older versions stored a predicted HBlank dot; the live pipeline now owns
    /// that edge, so incomplete transfers resume with the sentinel and completed
    /// transfers enter HBlank on the next dot.
    pub(crate) fn migrate_legacy_mode3_timing(&mut self) {
        if self.bg_fetch_initialized && self.line<144 && self.mode==PpuMode::Transfer {
            self.transfer_end=if self.bg_output_x>=SCREEN_WIDTH as u16 {self.dot} else {456};
        }
    }

    #[inline] pub fn lcd_enabled(&self)->bool { self.lcd_enabled }
    #[inline] pub fn dot(&self)->u16 { self.dot }
    #[inline] pub fn line(&self)->u8 { self.line }
    #[inline] pub fn mode(&self)->PpuMode { self.mode }
    #[inline] pub fn frame_count(&self)->u64 { self.frame_count }
    #[cfg(test)]
    pub(crate) fn bg_fifo_len(&self)->u8 { self.bg_fifo_len }
    #[cfg(test)]
    pub(crate) fn bg_output_x(&self)->u16 { self.bg_output_x }
    #[cfg(test)]
    pub(crate) fn obj_fetch_active(&self)->bool { self.obj_fetch_active }
    #[cfg(test)]
    pub(crate) fn obj_fetch_address(&self)->u16 { self.obj_fetch_address }
    #[cfg(test)]
    pub(crate) fn obj_fifo_valid(&self,index:usize)->bool {
        self.obj_line.get(index).is_some_and(|pixel|pixel.valid)
    }
    #[cfg(test)]
    pub(crate) fn selected_sprite_count(&self)->u8 { self.selected_sprite_count }
    #[cfg(test)]
    pub(crate) fn selected_sprite_x(&self,index:usize)->Option<i16> {
        self.selected_sprites.get(index).filter(|_|index<usize::from(self.selected_sprite_count)).map(|sprite|sprite.x)
    }
    #[inline] pub fn framebuffer(&self)->&[u32] { &self.framebuffer[..] }

    #[cfg(test)]
    pub(crate) fn seed_obj_fifo_pixel(&mut self,index:usize) {
        if let Some(pixel)=self.obj_line.get_mut(index) {
            *pixel=ObjFifoPixel {
                color:1,palette:0,behind_bg:false,index:0,priority_x:0,valid:true,
            };
        }
    }

    /// Rebuild the scanline selection when restoring a pre-v5 save state.
    /// Older payloads did not retain the mode-2 OAM sampling latch.
    pub(crate) fn migrate_legacy_oam_scan(&mut self,bus:&MemoryBus) {
        self.selected_sprites=[Sprite::default();10];
        self.selected_sprite_count=0;
        if self.line>=144 || !self.lcd_enabled {return;}
        let scanned=usize::from(self.dot.div_ceil(2)).min(40);
        for index in 0..scanned {self.scan_oam_entry(bus,index);}
        if self.dot>=80 {self.transfer_end=self.calculate_transfer_end(bus,bus.read(0xFF40));}
    }

    fn reset_background_pipeline(&mut self) {
        self.bg_fifo=[BgFifoPixel::default();16];
        self.bg_fifo_head=0;self.bg_fifo_len=0;
        self.bg_fetch_phase=0;self.bg_fetch_phase_dots=0;self.bg_fetch_tile_x=0;
        self.bg_fetch_tile=0;self.bg_fetch_attr=0;self.bg_fetch_low=0;self.bg_fetch_high=0;
        self.bg_fetch_row=0;self.bg_fetch_bank=0;self.bg_fetch_data_address=0;self.bg_fetch_pixel_offset=0;
        self.bg_fetch_window=false;self.bg_fetch_initialized=false;self.bg_startup_dots=0;
        self.bg_discard_pixels=0;self.bg_output_x=0;self.window_started=false;
        self.window_used_this_line=false;
        self.obj_line.fill(ObjFifoPixel::default());
        self.obj_fetched_mask=0;self.obj_fetch_active=false;
        self.obj_fetch_slot=0;self.obj_fetch_elapsed=0;self.obj_fetch_stall=0;
        self.obj_fetch_attr=0;self.obj_fetch_bank=0;self.obj_fetch_address=0;
        self.obj_fetch_low=0;self.obj_fetch_high=0;
    }

    fn begin_background_transfer(&mut self,bus:&MemoryBus) {
        self.reset_background_pipeline();
        self.bg_fetch_initialized=true;
        // Mode 3 has no fixed duration: its end is determined by the dot on
        // which the 160th pixel leaves the BG/OBJ pipelines. 456 is a safe
        // in-line sentinel until that completion edge is observed.
        self.transfer_end=456;
        self.bg_startup_dots=12;
        self.bg_discard_pixels=bus.read(0xFF43)&7;
        self.bg_fetch_tile_x=0;
    }

    #[inline]
    fn push_bg_fifo(&mut self,pixel:BgFifoPixel) {
        if self.bg_fifo_len>=16 {return;}
        let index=(self.bg_fifo_head+self.bg_fifo_len)&15;
        self.bg_fifo[usize::from(index)]=pixel;
        self.bg_fifo_len+=1;
    }

    #[inline]
    fn pop_bg_fifo(&mut self)->Option<BgFifoPixel> {
        if self.bg_fifo_len==0 {return None;}
        let pixel=self.bg_fifo[usize::from(self.bg_fifo_head)];
        self.bg_fifo_head=(self.bg_fifo_head+1)&15;
        self.bg_fifo_len-=1;
        Some(pixel)
    }

    fn fetch_bg_map_entry(&mut self,bus:&MemoryBus,lcdc:u8) {
        let (px,py,map_base)=if self.bg_fetch_window {
            (u16::from(self.bg_fetch_tile_x)*8,u16::from(self.window_line),
             if lcdc&0x40!=0 {0x9C00u16}else{0x9800u16})
        } else {
            let px=(u16::from(bus.read(0xFF43)&0xF8)
                +u16::from(self.bg_fetch_tile_x)*8)&0xFF;
            let py=(u16::from(self.line)+u16::from(bus.read(0xFF42)))&0xFF;
            (px,py,if lcdc&0x08!=0 {0x9C00u16}else{0x9800u16})
        };
        let map_address=map_base+((py/8)&31)*32+((px/8)&31);
        self.bg_fetch_tile=bus.ppu_read_vram(0,map_address);
        self.bg_fetch_attr=if bus.ppu_color_features_enabled() {
            bus.ppu_read_vram(1,map_address)
        } else {0};
        self.bg_fetch_row=if self.bg_fetch_attr&0x40!=0 {
            7-(py as u8&7)
        } else {py as u8&7};
        self.bg_fetch_bank=(self.bg_fetch_attr>>3)&1;
        self.bg_fetch_data_address=if lcdc&0x10!=0 {
            0x8000+u16::from(self.bg_fetch_tile)*16
        } else {
            (0x9000i32+(self.bg_fetch_tile as i8 as i32)*16) as u16
        };
    }

    fn tick_background_fetcher(&mut self,bus:&MemoryBus,lcdc:u8) {
        if self.bg_fetch_phase==3 && self.bg_fifo_len>8 {return;}
        self.bg_fetch_phase_dots+=1;
        if self.bg_fetch_phase_dots<2 {return;}
        self.bg_fetch_phase_dots=0;
        match self.bg_fetch_phase {
            0 => self.fetch_bg_map_entry(bus,lcdc),
            1 => {
                self.bg_fetch_low=bus.ppu_read_vram(
                    self.bg_fetch_bank,
                    self.bg_fetch_data_address+u16::from(self.bg_fetch_row)*2,
                );
            }
            2 => {
                self.bg_fetch_high=bus.ppu_read_vram(
                    self.bg_fetch_bank,
                    self.bg_fetch_data_address+u16::from(self.bg_fetch_row)*2+1,
                );
            }
            3 => {
                for pixel_x in self.bg_fetch_pixel_offset..8 {
                    let bit=if self.bg_fetch_attr&0x20!=0 {pixel_x}else{7-pixel_x};
                    let color=((self.bg_fetch_high>>bit)&1)*2+((self.bg_fetch_low>>bit)&1);
                    self.push_bg_fifo(BgFifoPixel {
                        color,
                        palette:self.bg_fetch_attr&7,
                        priority:self.bg_fetch_attr&0x80!=0,
                        window:self.bg_fetch_window,
                    });
                }
                self.bg_fetch_pixel_offset=0;
                self.bg_fetch_tile_x=self.bg_fetch_tile_x.wrapping_add(1)&31;
            }
            _ => {}
        }
        self.bg_fetch_phase=(self.bg_fetch_phase+1)&3;
    }

    fn maybe_start_window(&mut self,bus:&MemoryBus,lcdc:u8) {
        // SCX fine-scroll pixels belong to the BG stream and must be consumed
        // before a WX=0 window can flush/restart that stream.
        if self.window_started || self.bg_fetch_window || self.line>=144 || self.bg_discard_pixels!=0 {return;}
        let wx=bus.read(0xFF4B);
        let wy=bus.read(0xFF4A);
        let enabled=lcdc&0x20!=0
            &&(bus.ppu_color_features_enabled()||lcdc&1!=0)
            &&self.line>=wy&&wx<=166;
        if !enabled {return;}
        let start=wx.saturating_sub(7);
        if self.bg_output_x<u16::from(start) {return;}

        self.window_started=true;
        self.bg_fetch_window=true;
        self.bg_fetch_tile_x=0;
        self.bg_fifo_head=0;self.bg_fifo_len=0;
        self.bg_fetch_phase=1; // The window map entry is sampled on the trigger dot.
        self.bg_fetch_phase_dots=0;
        self.fetch_bg_map_entry(bus,lcdc);
        // The trigger dot itself is the first of the six restart dots.
        self.bg_startup_dots=6;
        self.bg_discard_pixels=7u8.saturating_sub(wx);
    }

    fn resolve_bg_pixel(&self,bus:&MemoryBus,lcdc:u8,pixel:BgFifoPixel)->u32 {
        if lcdc&1==0 && !bus.ppu_color_features_enabled() {
            let bgp=bus.read(0xFF47);
            return if bus.mode().uses_compatibility_palette_ram() {
                bus.ppu_palette_color(false,0,bgp&3)
            } else {self.dmg_color(0,bgp)};
        }
        if bus.ppu_color_features_enabled() {
            bus.ppu_palette_color(false,pixel.palette,pixel.color)
        } else if bus.mode().uses_compatibility_palette_ram() {
            let bgp=bus.read(0xFF47);
            let shade=(bgp>>(pixel.color*2))&3;
            bus.ppu_palette_color(false,0,shade)
        } else {
            self.dmg_color(pixel.color,bus.read(0xFF47))
        }
    }

    fn tick_object_fetcher(&mut self,bus:&MemoryBus,lcdc:u8)->bool {
        if !self.obj_fetch_active {
            if lcdc&0x02==0 || self.bg_discard_pixels!=0 {return false;}
            let output_x=i16::try_from(self.bg_output_x).unwrap_or(i16::MAX);
            let mut selected=None;
            for slot in 0..usize::from(self.selected_sprite_count) {
                if self.obj_fetched_mask&(1u16<<slot)!=0 {continue;}
                let sprite=self.selected_sprites[slot];
                let trigger_x=sprite.x.max(0);
                if sprite.x<=-8 || sprite.x>=SCREEN_WIDTH as i16 || trigger_x>output_x {continue;}
                selected=Some(slot);
                break;
            }
            let Some(slot)=selected else {return false;};
            let sprite=self.selected_sprites[slot];
            let base=usize::from(sprite.index)*4;
            let tile=bus.ppu_read_oam_for_sprite_fetch(base+2);
            let attr=bus.ppu_read_oam_for_sprite_fetch(base+3);
            let height=if lcdc&0x04!=0 {16i16}else{8i16};
            let mut row=i16::from(self.line)-sprite.y;
            if attr&0x40!=0 {row=height-1-row;}
            let mut tile=tile;
            if height==16 {
                tile&=0xFE;
                if row>=8 {tile=tile.wrapping_add(1);row-=8;}
            }
            let raw_x=(sprite.x+8) as u8;
            let phase=raw_x.wrapping_add(bus.read(0xFF43))&7;
            self.obj_fetch_stall=11-phase.min(5);
            self.obj_fetch_slot=slot as u8;
            self.obj_fetch_elapsed=0;
            self.obj_fetch_attr=attr;
            self.obj_fetch_bank=if bus.ppu_color_features_enabled(){(attr>>3)&1}else{0};
            self.obj_fetch_address=0x8000+u16::from(tile)*16+u16::from(row as u8)*2;
            self.obj_fetch_low=0;
            self.obj_fetch_high=0;
            self.obj_fetch_active=true;
            self.obj_fetched_mask|=1u16<<slot;
        }

        self.obj_fetch_elapsed=self.obj_fetch_elapsed.saturating_add(1);
        if self.obj_fetch_elapsed==2 {
            self.obj_fetch_low=bus.ppu_read_vram(self.obj_fetch_bank,self.obj_fetch_address);
        } else if self.obj_fetch_elapsed==4 {
            self.obj_fetch_high=bus.ppu_read_vram(self.obj_fetch_bank,self.obj_fetch_address+1);
        }
        if self.obj_fetch_elapsed>=self.obj_fetch_stall {
            self.finish_object_fetch(bus);
            self.obj_fetch_active=false;
        }
        true
    }

    fn finish_object_fetch(&mut self,bus:&MemoryBus) {
        let sprite=self.selected_sprites[usize::from(self.obj_fetch_slot)];
        let cgb=bus.ppu_color_features_enabled();
        for pixel_x in 0..8i16 {
            let screen_x=sprite.x+pixel_x;
            if !(0..SCREEN_WIDTH as i16).contains(&screen_x) {continue;}
            let bit=if self.obj_fetch_attr&0x20!=0 {pixel_x as u8}else{7-pixel_x as u8};
            let color=((self.obj_fetch_high>>bit)&1)*2+((self.obj_fetch_low>>bit)&1);
            if color==0 {continue;}
            let fifo_offset=screen_x-i16::try_from(self.bg_output_x).unwrap_or(i16::MAX);
            if !(0..16).contains(&fifo_offset) {continue;}
            let fifo_offset=fifo_offset as usize;
            let candidate_priority=if cgb {
                (i16::from(sprite.index),sprite.index)
            } else {
                (sprite.x,sprite.index)
            };
            let current=self.obj_line[fifo_offset];
            let current_priority=if cgb {
                (i16::from(current.index),current.index)
            } else {
                (current.priority_x,current.index)
            };
            if current.valid && candidate_priority>=current_priority {continue;}
            self.obj_line[fifo_offset]=ObjFifoPixel {
                color,
                palette:if cgb {self.obj_fetch_attr&7}else{(self.obj_fetch_attr>>4)&1},
                behind_bg:self.obj_fetch_attr&0x80!=0,
                index:sprite.index,
                priority_x:sprite.x,
                valid:true,
            };
        }
    }

    #[inline]
    fn shift_object_fifo(&mut self) {
        self.obj_line.copy_within(1..16,0);
        self.obj_line[15]=ObjFifoPixel::default();
    }

    fn composite_object_pixel(&self,bus:&MemoryBus,lcdc:u8,x:usize)->Option<u32> {
        let object=*self.obj_line.first()?;
        if !object.valid {return None;}
        let cgb=bus.ppu_color_features_enabled();
        let bg_nonzero=self.bg_ids[x]!=0;
        let visible=if cgb {
            !bg_nonzero || lcdc&1==0 || !(self.bg_priority[x] || object.behind_bg)
        } else {
            !object.behind_bg || !bg_nonzero
        };
        if !visible {return None;}
        Some(if cgb {
            bus.ppu_palette_color(true,object.palette,object.color)
        } else if bus.mode().uses_compatibility_palette_ram() {
            let palette=if object.palette!=0 {bus.read(0xFF49)}else{bus.read(0xFF48)};
            let shade=(palette>>(object.color*2))&3;
            bus.ppu_palette_color(true,object.palette,shade)
        } else {
            let palette=if object.palette!=0 {bus.read(0xFF49)}else{bus.read(0xFF48)};
            self.dmg_color(object.color,palette)
        })
    }

    fn tick_background_pipeline(&mut self,bus:&MemoryBus,lcdc:u8) {
        if self.bg_startup_dots!=0 {
            self.tick_background_fetcher(bus,lcdc);
            self.bg_startup_dots-=1;
            return;
        }
        if self.bg_output_x>=SCREEN_WIDTH as u16 {return;}
        self.maybe_start_window(bus,lcdc);
        if self.bg_startup_dots!=0 {
            self.tick_background_fetcher(bus,lcdc);
            self.bg_startup_dots-=1;
            return;
        }
        if self.tick_object_fetcher(bus,lcdc) {return;}
        self.tick_background_fetcher(bus,lcdc);
        let Some(pixel)=self.pop_bg_fifo() else {return;};
        if self.bg_discard_pixels!=0 {
            self.bg_discard_pixels-=1;
            return;
        }
        let x=usize::from(self.bg_output_x);
        let y=usize::from(self.line);
        if pixel.window {self.window_used_this_line=true;}
        self.bg_ids[x]=if lcdc&1==0&&!bus.ppu_color_features_enabled(){0}else{pixel.color};
        self.bg_priority[x]=pixel.priority;
        self.framebuffer[y*SCREEN_WIDTH+x]=self.resolve_bg_pixel(bus,lcdc,pixel);
        if lcdc&0x02!=0 {
            if let Some(object)=self.composite_object_pixel(bus,lcdc,x) {
                self.framebuffer[y*SCREEN_WIDTH+x]=object;
            }
        }
        self.shift_object_fifo();
        self.bg_output_x+=1;
        if self.bg_output_x==SCREEN_WIDTH as u16 {
            // The current dot emitted the final visible pixel. HBlank starts
            // on the following dot, after all SCX, window and OBJ stalls.
            self.transfer_end=self.dot.saturating_add(1);
        }
    }

    /// Advance the PPU by LCD dots. Returns true once when a new VBlank frame begins.
    /// Interrupts are committed immediately for standalone callers.
    pub fn tick(&mut self,bus:&mut MemoryBus,dots:u32)->bool {
        let mut interrupt_requests = 0;
        let frame_ready = self.tick_with_interrupts(bus, dots, &mut interrupt_requests);
        bus.commit_interrupt_requests(interrupt_requests);
        frame_ready
    }

    /// Advance PPU state while collecting interrupt requests for the scheduler's
    /// shared T-cycle arbitration point.
    pub(crate) fn tick_with_interrupts(
        &mut self,
        bus: &mut MemoryBus,
        dots: u32,
        interrupt_requests: &mut u8,
    ) -> bool {
        let mut frame_ready=false;
        for _ in 0..dots {
            let lcdc=bus.read(0xFF40);
            if lcdc&0x80==0 {
                if self.lcd_enabled {self.framebuffer.fill(WHITE);}
                self.lcd_enabled=false;
                self.dot=0;self.line=0;self.mode=PpuMode::HBlank;self.window_line=0;
                self.line_rendered=false;self.stat_line=false;self.transfer_end=252;
                self.selected_sprites=[Sprite::default();10];self.selected_sprite_count=0;
                self.reset_background_pipeline();
                bus.ppu_set_ly(0);
                let stat=(bus.read(0xFF41)&0x78)|0x80;
                bus.ppu_set_stat(stat);
                continue;
            }
            self.lcd_enabled=true;
            if self.dot==0 && self.line<144 {
                self.selected_sprites=[Sprite::default();10];
                self.selected_sprite_count=0;
                self.reset_background_pipeline();
            }
            if self.line<144 && self.dot<80 && self.dot&1==0 {
                self.scan_oam_entry(bus,usize::from(self.dot/2));
            }
            if self.line<144 && self.dot==80 {
                self.begin_background_transfer(bus);
            }
            let next_mode=if self.line>=144 {PpuMode::VBlank}
                else if self.dot<80 {PpuMode::OamSearch}
                else if self.dot<self.transfer_end {PpuMode::Transfer}
                else {PpuMode::HBlank};
            if next_mode==PpuMode::Transfer && self.bg_fetch_initialized {
                self.tick_background_pipeline(bus,lcdc);
            }
            if self.mode==PpuMode::Transfer && next_mode==PpuMode::HBlank {
                if !self.line_rendered { self.render_scanline(bus,lcdc); self.line_rendered=true; }
                bus.hblank_dma_transfer();
                self.reset_background_pipeline();
            }
            self.mode=next_mode;
            self.update_stat(bus, interrupt_requests);
            self.dot+=1;
            // LY reads as zero from dot 4 of line 153 until the frame wraps.
            // Re-evaluate the combined STAT line on this same dot: a late
            // coincidence edge must not be postponed until the next LCD dot.
            if self.line==153 && self.dot==4 {
                bus.ppu_set_ly(0);
                self.update_stat(bus,interrupt_requests);
            }
            if self.dot>=456 {
                self.dot=0;
                self.line=self.line.wrapping_add(1);
                self.line_rendered=false;
                self.selected_sprites=[Sprite::default();10];
                self.selected_sprite_count=0;
                if self.line>=154 {self.line=0;self.window_line=0;}
                bus.ppu_set_ly(self.line);
                if self.line==144 {
                    *interrupt_requests |= 1 << 0;
                    self.frame_count=self.frame_count.wrapping_add(1);
                    frame_ready=true;
                }

                // The new line's mode is observable at dot 0, not one dot
                // later. Update STAT after LY so mode/coincidence sources are
                // combined at the actual line boundary.
                self.mode=if self.line>=144 {PpuMode::VBlank}else{PpuMode::OamSearch};
                self.update_stat(bus,interrupt_requests);
            }
        }
        frame_ready
    }

    fn scan_oam_entry(&mut self,bus:&MemoryBus,index:usize) {
        if index>=40 {return;}
        let base=index*4;

        // Mode 2 spends one two-dot slot on every OAM entry, even after the
        // ten-object line limit has been reached. Sample the Y/X pair on each
        // slot; only the selection latch stops accepting additional matches.
        let y=bus.ppu_read_oam(base);
        let x=bus.ppu_read_oam(base+1);
        if self.selected_sprite_count>=10 {return;}

        let top=i16::from(y)-16;
        let height=if bus.read(0xFF40)&0x04!=0 {16i16}else{8i16};
        if (self.line as i16)<top || (self.line as i16)>=top+height {return;}
        // Tile and attributes are sampled later by the sprite fetch path in
        // mode 3; OAM DMA may still be changing those words after selection.
        let sprite=Sprite {
            y:top,x:i16::from(x)-8,
            tile:0,attr:0,index:index as u8,
        };
        let slot=usize::from(self.selected_sprite_count);
        self.selected_sprites[slot]=sprite;
        self.selected_sprite_count+=1;
    }

    fn calculate_transfer_end(&self,bus:&MemoryBus,lcdc:u8)->u16 {
        let scx=bus.read(0xFF43);
        let mut end=252+u16::from(scx&7);
        if lcdc&0x02!=0 {
            for sprite in self.selected_sprites.iter().take(usize::from(self.selected_sprite_count)) {
                let raw_x=(sprite.x+8) as u8;
                if raw_x>0&&raw_x<168 {
                    let phase=raw_x.wrapping_add(scx)&7;
                    end+=u16::from(11-phase.min(5));
                }
            }
        }
        let wx=bus.read(0xFF4B);let wy=bus.read(0xFF4A);
        let window_enabled=lcdc&0x20!=0
            &&(bus.ppu_color_features_enabled()||lcdc&1!=0)
            &&self.line>=wy&&wx<=166;
        if window_enabled {
            end+=6+u16::from(7u8.saturating_sub(wx));
        }
        end.min(455)
    }

    fn update_stat(&mut self,bus:&mut MemoryBus, interrupt_requests: &mut u8) {
        let old=bus.read(0xFF41);
        let coincidence=bus.read(0xFF44)==bus.read(0xFF45);
        let mode=self.mode as u8;
        let stat=(old&0x78)|0x80|mode|if coincidence{4}else{0};
        bus.ppu_set_stat(stat);
        let signal=(mode==0 && old&0x08!=0)
            ||(mode==1 && old&0x10!=0)
            ||(mode==2 && old&0x20!=0)
            ||(coincidence && old&0x40!=0);
        if signal&&!self.stat_line {*interrupt_requests |= 1 << 1;}
        self.stat_line=signal;
    }

    fn render_scanline(&mut self,bus:&MemoryBus,lcdc:u8) {
        if self.line as usize>=SCREEN_HEIGHT {return;}
        let y=usize::from(self.line);
        // Versions 1-6 did not serialize fetcher/FIFO state. If such a state
        // resumes in mode 3, finish that one line with the legacy renderer.
        if !self.bg_fetch_initialized {
            let mut used_window=false;
            for x in 0..SCREEN_WIDTH {
                let (bg_id,bg_color,window,bg_priority)=self.background_pixel(bus,lcdc,x,y);
                self.bg_ids[x]=bg_id;self.bg_priority[x]=bg_priority;
                used_window|=window;
                self.framebuffer[y*SCREEN_WIDTH+x]=bg_color;
            }
            if used_window {self.window_line=self.window_line.wrapping_add(1);}
            if lcdc&0x02!=0 {
                let count=usize::from(self.selected_sprite_count);
                let selected=self.selected_sprites;
                self.render_sprites_from_selection(bus,lcdc,y,&selected[..count]);
            }
        } else if self.window_used_this_line {
            self.window_line=self.window_line.wrapping_add(1);
        }
    }

    fn background_pixel(&self,bus:&MemoryBus,lcdc:u8,x:usize,y:usize)->(u8,u32,bool,bool) {
        if lcdc&1==0 && !bus.ppu_color_features_enabled() {
            let bgp = bus.read(0xFF47);
            let color = if bus.mode().uses_compatibility_palette_ram() {
                bus.ppu_palette_color(false, 0, bgp & 3)
            } else {
                self.dmg_color(0, bgp)
            };
            return (0, color, false, false);
        }
        let wx=bus.read(0xFF4B);
        let wy=bus.read(0xFF4A);
        let window=lcdc&0x20!=0 && self.line>=wy && wx<=166 && x+7>=usize::from(wx);
        let (px,py,map_base)=if window {
            (x+7-usize::from(wx),usize::from(self.window_line),if lcdc&0x40!=0{0x9C00}else{0x9800})
        } else {
            ((x+usize::from(bus.read(0xFF43)))&0xFF,(y+usize::from(bus.read(0xFF42)))&0xFF,
             if lcdc&0x08!=0{0x9C00}else{0x9800})
        };
        let map_addr=map_base+((py/8)&31)*32+((px/8)&31);
        let tile=bus.ppu_read_vram(0,map_addr as u16);
        let attr=if bus.ppu_color_features_enabled() {bus.ppu_read_vram(1,map_addr as u16)} else {0};
        let tile_y=if attr&0x40!=0 {7-(py&7)} else {py&7};
        let tile_x=if attr&0x20!=0 {7-(px&7)} else {px&7};
        let row=if lcdc&0x10!=0 {0x8000u16+u16::from(tile)*16}
            else {(0x9000i32+(tile as i8 as i32)*16) as u16};
        let bank=(attr>>3)&1;
        let low=bus.ppu_read_vram(bank,row+(tile_y as u16)*2);
        let high=bus.ppu_read_vram(bank,row+(tile_y as u16)*2+1);
        let bit=7-tile_x;
        let color=((high>>bit)&1)*2+((low>>bit)&1);
        let pixel_color = if bus.ppu_color_features_enabled() {
            bus.ppu_palette_color(false, attr & 7, color)
        } else if bus.mode().uses_compatibility_palette_ram() {
            let bgp = bus.read(0xFF47);
            let shade = (bgp >> (color * 2)) & 3;
            bus.ppu_palette_color(false, 0, shade)
        } else {
            self.dmg_color(color, bus.read(0xFF47))
        };
        (color,pixel_color,window,attr&0x80!=0)
    }

    #[cfg(test)]
    fn render_sprites(&mut self,bus:&MemoryBus,lcdc:u8,y:usize) {
        let mut sprites=[Sprite::default();10];
        let mut count=0usize;
        let height=if lcdc&0x04!=0 {16i16}else{8i16};
        for index in 0..40usize {
            let top=i16::from(bus.ppu_read_oam(index*4))-16;
            if (y as i16)>=top && (y as i16)<top+height && count<10 {
                let base=index*4;
                sprites[count]=Sprite {y:top,x:i16::from(bus.ppu_read_oam(base+1))-8,
                    tile:bus.ppu_read_oam(base+2),attr:bus.ppu_read_oam(base+3),index:index as u8};
                count+=1;
            }
        }
        self.render_sprites_from_selection(bus,lcdc,y,&sprites[..count]);
    }

    fn render_sprites_from_selection(&mut self,bus:&MemoryBus,lcdc:u8,y:usize,sprites:&[Sprite]) {
        let height=if lcdc&0x04!=0 {16i16}else{8i16};
        let cgb=bus.ppu_color_features_enabled();

        // This scanline renderer has no object FIFO yet. Sample each selected
        // object's live OAM bytes once at the mode-3 render boundary, then
        // cache its decoded tile row. This keeps the known boundary
        // approximation while avoiding repeated OAM/VRAM reads for every X.
        let mut fetched:[Option<SpriteLineFetch>;10]=[None;10];
        for (slot,sprite) in sprites.iter().enumerate() {
            let oam_base=usize::from(sprite.index)*4;
            let tile=bus.ppu_read_oam_for_sprite_fetch(oam_base+2);
            let attr=bus.ppu_read_oam_for_sprite_fetch(oam_base+3);
            let mut row=y as i16-sprite.y;
            if attr&0x40!=0 {row=height-1-row;}
            let mut tile=tile;
            if height==16 {tile&=0xFE;if row>=8 {tile=tile.wrapping_add(1);row-=8;}}
            let address=0x8000u16+u16::from(tile)*16+(row as u16)*2;
            let bank=if cgb {(attr>>3)&1}else{0};
            fetched[slot]=Some(SpriteLineFetch {
                x:sprite.x,index:sprite.index,attr,
                low:bus.ppu_read_vram(bank,address),
                high:bus.ppu_read_vram(bank,address+1),
            });
        }

        for x in 0..SCREEN_WIDTH {
            let mut winner: Option<(i16,u8,u8,u8)> = None;
            for sprite in fetched.iter().flatten() {
                let sx=x as i16-sprite.x;
                if !(0..8).contains(&sx) {continue;}
                let bit=if sprite.attr&0x20!=0 {sx as u8}else{7-sx as u8};
                let color=((sprite.high>>bit)&1)*2+((sprite.low>>bit)&1);
                if color==0 {continue;}
                let priority=if cgb {i16::from(sprite.index)} else {sprite.x};
                let candidate=(priority,sprite.index,color,sprite.attr);
                if winner.is_none_or(|current| (candidate.0,candidate.1)<(current.0,current.1)) {winner=Some(candidate);}
            }
            if let Some((_,_,color,attr))=winner {
                let bg_nonzero=self.bg_ids[x]!=0;
                let show=if cgb {
                    !bg_nonzero || lcdc&1==0 || !(self.bg_priority[x] || attr&0x80!=0)
                } else {attr&0x80==0 || !bg_nonzero};
                if show {
                    let pixel = if cgb {
                        bus.ppu_palette_color(true, attr & 7, color)
                    } else {
                        let palette = if attr & 0x10 != 0 { bus.read(0xFF49) } else { bus.read(0xFF48) };
                        if bus.mode().uses_compatibility_palette_ram() {
                            let shade = (palette >> (color * 2)) & 3;
                            let palette_index = u8::from(attr & 0x10 != 0);
                            bus.ppu_palette_color(true, palette_index, shade)
                        } else {
                            self.dmg_color(color, palette)
                        }
                    };
                    self.framebuffer[y*SCREEN_WIDTH+x]=pixel;
                }
            }
        }
    }
    #[inline] fn dmg_color(&self,index:u8,palette:u8)->u32 {
        match (palette>>(index*2))&3 {0=>WHITE,1=>LIGHT,2=>DARK,_=>BLACK}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cartridge,HardwareMode};
    fn bus()->MemoryBus {
        let mut rom=vec![0;0x8000];rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        MemoryBus::new(HardwareMode::Dmg,Cartridge::from_bytes(rom).unwrap())
    }
    #[test]
    fn legacy_mode3_save_states_migrate_to_the_live_fifo_end_edge() {
        let mut partial=Ppu::new();
        partial.line=0;
        partial.dot=120;
        partial.mode=PpuMode::Transfer;
        partial.bg_fetch_initialized=true;
        partial.bg_output_x=24;
        partial.transfer_end=260; // Legacy predicted end.
        partial.migrate_legacy_mode3_timing();
        assert_eq!(partial.transfer_end,456);
        assert!(partial.is_valid());

        let mut completed=Ppu::new();
        completed.line=0;
        completed.dot=252;
        completed.mode=PpuMode::Transfer;
        completed.bg_fetch_initialized=true;
        completed.bg_output_x=SCREEN_WIDTH as u16;
        completed.transfer_end=263; // Legacy estimate outlived pixel 159.
        completed.migrate_legacy_mode3_timing();
        assert_eq!(completed.transfer_end,252);
        assert!(completed.is_valid());
    }

    #[test]
    fn ppu_state_validation_tracks_dynamic_mode3_completion_boundary() {
        let mut ppu=Ppu::new();
        ppu.line=0;
        ppu.dot=80;
        ppu.mode=PpuMode::Transfer;
        ppu.bg_fetch_initialized=true;
        ppu.transfer_end=456;
        assert!(ppu.is_valid(),"an unfinished FIFO uses the dynamic end sentinel");

        ppu.bg_output_x=SCREEN_WIDTH as u16;
        ppu.dot=252;
        ppu.transfer_end=252;
        assert!(ppu.is_valid(),"the final pixel and end-exclusive HBlank edge are consistent");

        ppu.dot=253;
        assert!(!ppu.is_valid(),"a transfer cursor cannot pass its recorded HBlank edge");
        ppu.dot=252;
        ppu.transfer_end=456;
        assert!(!ppu.is_valid(),"a completed scanline cannot retain the unfinished sentinel");
    }

    #[test]
    fn ppu_state_validation_rejects_inconsistent_active_obj_fetch_cursor() {
        let mut ppu=Ppu::new();
        assert!(ppu.is_valid());

        ppu.line=0;
        ppu.dot=80;
        ppu.mode=PpuMode::Transfer;
        ppu.bg_fetch_initialized=true;
        ppu.transfer_end=456;
        ppu.selected_sprite_count=1;
        ppu.obj_fetch_active=true;
        ppu.obj_fetch_slot=0;
        ppu.obj_fetch_elapsed=1;
        ppu.obj_fetch_stall=6;
        ppu.obj_fetched_mask=1;
        ppu.obj_fetch_address=0x8000;
        assert!(ppu.is_valid(),"a coherent in-flight OBJ fetch is valid");

        ppu.obj_fetch_slot=1;
        assert!(!ppu.is_valid(),"an active fetch cannot reference an unselected sprite");
        ppu.obj_fetch_slot=0;
        ppu.obj_fetched_mask=0;
        assert!(!ppu.is_valid(),"the active fetch must be represented in the fetched mask");
        ppu.obj_fetched_mask=1;
        ppu.obj_fetch_address=0x9000;
        assert!(!ppu.is_valid(),"OBJ fetch addresses must stay in the unsigned tile region");
        ppu.obj_fetch_address=0x8001;
        assert!(!ppu.is_valid(),"OBJ tile-row addresses must be byte-pair aligned");
        ppu.obj_fetch_address=0x8000;
        ppu.obj_fetch_bank=2;
        assert!(!ppu.is_valid(),"OBJ fetch bank must be a physical VRAM bank");
    }

    #[test]
    fn ppu_state_validation_rejects_orphaned_obj_and_window_pipeline_state() {
        let mut ppu=Ppu::new();
        ppu.selected_sprite_count=1;
        ppu.obj_fetched_mask=1<<1;
        assert!(!ppu.is_valid(),"the fetched mask cannot reference an unselected sprite");
        ppu.obj_fetched_mask=0;
        assert!(ppu.is_valid());

        ppu.obj_fetch_active=true;
        ppu.obj_fetch_slot=0;
        ppu.obj_fetch_elapsed=1;
        ppu.obj_fetch_stall=6;
        ppu.obj_fetched_mask=1;
        ppu.obj_fetch_address=0x8000;
        assert!(!ppu.is_valid(),"an OBJ fetch cannot exist without an active BG/OBJ transfer");

        ppu.obj_fetch_active=false;
        ppu.obj_fetched_mask=0;
        ppu.window_used_this_line=true;
        assert!(!ppu.is_valid(),"window output requires a started window");
        ppu.window_used_this_line=false;
        ppu.bg_fetch_window=true;
        assert!(!ppu.is_valid(),"window fetch state requires the window trigger latch");
        ppu.bg_fetch_window=false;

        ppu.line=0;
        ppu.dot=80;
        ppu.mode=PpuMode::Transfer;
        ppu.bg_fetch_initialized=true;
        ppu.transfer_end=456;
        ppu.bg_fetch_phase_dots=2;
        assert!(!ppu.is_valid(),"fetch subphase dots must remain inside their two-dot phase");
    }

    #[test]
    fn post_boot_lcd_position_matches_each_hardware_profile() {
        let profiles = [
            (HardwareMode::Dmg, (153, 405), 0x00),
            (HardwareMode::CgbCompatibility, (148, 361), 0x00),
            (HardwareMode::Cgb, (144, 173), 0x80),
            (HardwareMode::GbaCompatibilityDmg, (148, 365), 0x00),
            (HardwareMode::GbaCompatibilityCgb, (144, 177), 0x80),
        ];
        for (mode, expected, cgb_flag) in profiles {
            let mut rom = vec![0; 0x8000];
            rom[0x143] = cgb_flag;
            rom[0x147] = 0;
            rom[0x148] = 0;
            rom[0x149] = 0;
            let cartridge = Cartridge::from_bytes(rom).unwrap();
            let mut bus = MemoryBus::new(mode, cartridge);
            let ppu = Ppu::post_boot(mode, &mut bus);
            assert_eq!((ppu.line(), ppu.dot()), expected, "{mode:?}");
            assert_eq!(ppu.mode(), PpuMode::VBlank, "{mode:?}");
            assert_eq!(bus.read(0xFF44), if expected.0 == 153 { 0 } else { expected.0 }, "{mode:?}");
        }
    }

    #[test] fn scanline_renderer_draws_background_tiles() {
        let mut bus=bus();let mut ppu=Ppu::new();
        bus.write(0xFF40,0x91);bus.write(0xFF43,0);bus.write(0xFF47,0xE4);
        bus.write(0x8000,0xFF);bus.write(0x8001,0x00);
        assert_eq!(bus.read(0xFF40),0x91);assert_eq!(bus.read(0xFF43),0);assert_eq!(bus.read(0xFF47),0xE4);
        assert_eq!(bus.ppu_read_vram(0,0x8000),0xFF);assert_eq!(bus.ppu_read_vram(0,0x9800),0);
        assert_eq!(ppu.background_pixel(&bus,0x91,0,0).0,1);
        assert!(!ppu.tick(&mut bus,92));
        assert_eq!(ppu.bg_output_x,0,"the FIFO startup delay has not emitted a pixel yet");
        assert_eq!(ppu.framebuffer()[0],WHITE);
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.bg_output_x,1);
        assert_eq!(ppu.framebuffer()[0],LIGHT,"the first BG pixel is emitted during mode 3");
        ppu.tick(&mut bus,159);
        assert_eq!(ppu.bg_output_x,160);
        assert_eq!(ppu.mode(),PpuMode::Transfer);
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.mode(),PpuMode::HBlank);
    }
    #[test]
    fn bg_fifo_discards_fine_scroll_pixels_before_emitting_screen_x_zero() {
        let mut bus=bus();
        bus.write(0xFF40,0x91);bus.write(0xFF43,1);bus.write(0xFF47,0xE4);
        bus.write(0x8000,0b0100_0000); // source pixel 1 is color 1
        bus.write(0x8001,0);
        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,93);
        assert_eq!(ppu.bg_output_x,0);
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.bg_output_x,1);
        assert_eq!(ppu.framebuffer()[0],LIGHT,
            "SCX fine-scroll discard advances the FIFO before screen pixel zero");
    }

    #[test]
    fn cgb_bg_fifo_uses_vram_bank_palette_and_horizontal_flip_attributes() {
        let mut rom=vec![0;0x8000];
        rom[0x143]=0x80;rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        let mut bus=MemoryBus::new(HardwareMode::Cgb,Cartridge::from_bytes(rom).unwrap());
        bus.write(0xFF40,0x91);
        // BG palette 1: color 0 black, color 1 green.
        bus.write(0xFF68,0x88);
        for value in [0x00,0x00,0xE0,0x03] { bus.write(0xFF69,value); }
        // Bank 1 tile 0 has color 1 at source X=7 only.
        bus.write(0xFF4F,1);
        bus.write(0x8000,0x01);bus.write(0x8001,0x00);
        bus.write(0x9800,0x29); // palette 1, bank 1, horizontal flip
        bus.write(0xFF4F,0);
        bus.write(0x9800,0); // tile index in bank 0 map
        bus.write(0xFF4F,1);
        bus.write(0x9800,0x29); // CGB attribute in bank 1
        bus.write(0xFF4F,0);

        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,93);
        assert_eq!(ppu.bg_output_x,1);
        assert_eq!(ppu.bg_ids[0],1);
        assert_eq!(ppu.framebuffer()[0],0xFF00FF00,
            "bank 1 and horizontal flip expose source bit 0 through palette 1");
    }

    #[test]
    fn window_switch_flushes_bg_fifo_fetches_window_and_advances_window_line() {
        let mut bus=bus();
        bus.write(0xFF40,0xF1); // LCD, separate window map, unsigned tiles, window and BG enabled
        bus.write(0xFF47,0xE4);
        bus.write(0xFF4A,0);bus.write(0xFF4B,15); // window begins at screen X=8
        bus.write(0x8000,0xFF);bus.write(0x8001,0x00); // BG tile 0: color 1
        bus.write(0x8010,0x00);bus.write(0x8011,0xFF); // window tile 1: color 2
        bus.write(0x9800,0);bus.write(0x9C00,1);
        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,259); // mode 3 includes the six-dot window restart
        assert_eq!(ppu.mode(),PpuMode::HBlank);
        assert_eq!(ppu.framebuffer()[7],LIGHT);
        assert_eq!(ppu.framebuffer()[8],DARK);
        assert_eq!(ppu.window_line,1);
    }

    #[test]
    fn stat_mode_interrupts_are_sampled_at_the_new_line_dot_zero() {
        let mut bus=bus();
        bus.write(0xFF40,0x91);
        bus.write(0xFF41,0x20); // Mode-2 STAT interrupt only.
        let mut ppu=Ppu::new();
        let mut requests=0;

        ppu.tick_with_interrupts(&mut bus,1,&mut requests);
        assert_ne!(requests&0x02,0,"line zero enters mode 2");
        requests=0;
        ppu.tick_with_interrupts(&mut bus,454,&mut requests);
        assert_eq!((ppu.line(),ppu.dot()),(0,456-1));
        assert_eq!(requests&0x02,0,"mode 2 is not active during the previous line's HBlank");

        ppu.tick_with_interrupts(&mut bus,1,&mut requests);
        assert_eq!((ppu.line(),ppu.dot()),(1,0));
        assert_eq!(ppu.mode(),PpuMode::OamSearch);
        assert_ne!(requests&0x02,0,"the new line's mode-2 STAT edge occurs at dot zero");
        assert_eq!(bus.read(0xFF41)&3,PpuMode::OamSearch as u8);
    }

    #[test]
    fn stat_vblank_mode_interrupt_is_raised_at_line_144_dot_zero() {
        let mut bus=bus();
        bus.write(0xFF40,0x91);
        bus.write(0xFF41,0x10); // Mode-1 STAT interrupt only.
        let mut ppu=Ppu::new();
        let mut requests=0;
        ppu.tick_with_interrupts(&mut bus,144*456-1,&mut requests);
        assert_eq!((ppu.line(),ppu.dot()),(143,455));
        requests=0;

        assert!(ppu.tick_with_interrupts(&mut bus,1,&mut requests));
        assert_eq!((ppu.line(),ppu.dot()),(144,0));
        assert_eq!(ppu.mode(),PpuMode::VBlank);
        assert_ne!(requests&0x01,0,"VBlank interrupt is requested at line 144");
        assert_ne!(requests&0x02,0,"mode-1 STAT interrupt shares the line-boundary edge");
        assert_eq!(bus.read(0xFF41)&3,PpuMode::VBlank as u8);
    }

    #[test]
    fn ly153_readback_change_updates_stat_coincidence_on_the_same_dot() {
        let mut bus=bus();
        bus.write(0xFF40,0x91);
        let mut ppu=Ppu::new();
        let mut requests=0;
        ppu.tick_with_interrupts(&mut bus,153*456+3,&mut requests);
        assert_eq!((ppu.line(),ppu.dot()),(153,3));
        assert_eq!(bus.read(0xFF44),153);

        bus.write(0xFF45,0);
        bus.write(0xFF41,0x40); // LYC=LY STAT interrupt only.
        requests=0;
        ppu.tick_with_interrupts(&mut bus,1,&mut requests);
        assert_eq!(bus.read(0xFF44),0);
        assert_ne!(bus.read(0xFF41)&0x04,0,"STAT coincidence follows the dot-4 LY readback");
        assert_ne!(requests&0x02,0,"the coincidence edge is not delayed by one dot");
    }

    #[test] fn ly_readback_wraps_to_zero_during_line_153() {
        let mut bus=bus();bus.write(0xFF40,0x91);
        let mut ppu=Ppu::new();
        assert!(ppu.tick(&mut bus,153*456));
        assert_eq!(ppu.line(),153);assert_eq!(bus.read(0xFF44),153);
        ppu.tick(&mut bus,3);assert_eq!(bus.read(0xFF44),153);
        ppu.tick(&mut bus,1);assert_eq!(bus.read(0xFF44),0);
    }
    #[test] fn disabling_lcd_clears_the_visible_framebuffer_to_white() {
        let mut bus=bus();let mut ppu=Ppu::new();
        ppu.framebuffer[0]=0xFF00_0000;
        bus.write(0xFF40,0);
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.framebuffer()[0],WHITE);
        assert!(!ppu.lcd_enabled());
    }
    #[test]
    fn monochrome_profiles_disable_window_when_lcdc_bg_enable_is_clear() {
        for mode in [
            HardwareMode::Dmg,
            HardwareMode::CgbCompatibility,
            HardwareMode::GbaCompatibilityDmg,
        ] {
            let mut rom=vec![0;0x8000];
            rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
            let mut bus=MemoryBus::new(mode,Cartridge::from_bytes(rom).unwrap());
            bus.write(0xFF40,0xA0); // LCD on, window on, BG/window enable clear
            bus.write(0xFF4A,0);bus.write(0xFF4B,7);
            let mut ppu=Ppu::new();
            assert_eq!(ppu.background_pixel(&bus,0xA0,0,0).2,false,"{mode:?}");
            ppu.tick(&mut bus,93);
            assert!(!ppu.window_started,"monochrome BG-disable semantics also disable the window: {mode:?}");
            assert_eq!(ppu.transfer_end,456,"mode 3 waits for actual pixel completion: {mode:?}");
        }
    }

    #[test]
    fn color_profiles_keep_window_enabled_when_lcdc_priority_bit_is_clear() {
        for mode in [HardwareMode::Cgb,HardwareMode::GbaCompatibilityCgb] {
            let mut rom=vec![0;0x8000];
            rom[0x143]=0x80;rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
            let mut bus=MemoryBus::new(mode,Cartridge::from_bytes(rom).unwrap());
            bus.write(0xFF40,0xA0); // CGB bit 0 controls priority, not BG/window display
            bus.write(0xFF4A,0);bus.write(0xFF4B,7);
            let mut ppu=Ppu::new();
            assert!(ppu.background_pixel(&bus,0xA0,0,0).2,"{mode:?}");
            ppu.tick(&mut bus,93);
            assert!(ppu.window_started,"CGB keeps the window enabled when LCDC bit 0 is clear: {mode:?}");
            assert_eq!(ppu.transfer_end,456,"mode 3 waits for actual pixel completion: {mode:?}");
        }
    }

    #[test]
    fn mode2_samples_oam_progressively_and_keeps_the_selected_snapshot() {
        let mut bus=bus();
        bus.write(0xFF40,0x93);
        for index in 0..2u16 {
            bus.write(0xFE00+index*4,16);
            bus.write(0xFE01+index*4,8+(index as u8));
            bus.write(0xFE02+index*4,index as u8);
        }
        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.selected_sprite_count,1);
        assert_eq!(ppu.selected_sprites[0].x,0);
        bus.write(0xFE01,80);
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.selected_sprite_count,1);
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.selected_sprite_count,2);
        assert_eq!(ppu.selected_sprites[0].x,0);
        assert_eq!(ppu.selected_sprites[1].x,1);
    }

    #[test]
    fn mode2_stops_after_first_ten_matching_entries_and_scans_all_forty() {
        let mut bus=bus();
        bus.write(0xFF40,0x93);
        for index in 0..40u16 {
            bus.write(0xFE00+index*4,16);
            bus.write(0xFE01+index*4,index as u8);
        }
        let mut ppu=Ppu::new();

        // Dot 78 is the start of the final two-dot OAM entry slot.
        ppu.tick(&mut bus,79);
        assert_eq!(ppu.dot(),79);
        assert_eq!(ppu.selected_sprite_count(),10);
        assert_eq!(ppu.selected_sprites[9].index,9);

        // The fortieth entry is sampled on dot 78, and cannot displace
        // an earlier match once the ten-object line limit has been reached.
        assert_eq!(ppu.selected_sprite_count(),10);
        assert_eq!(ppu.selected_sprites[0].index,0);
        assert_eq!(ppu.selected_sprites[9].index,9);

        // Mode 2 is over at dot 80: later OAM edits do not change this line's
        // selected set or its recorded X coordinates.
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.dot(),80);
        bus.write(0xFE00,0);
        bus.write(0xFE01,120);
        ppu.tick(&mut bus,8);
        assert_eq!(ppu.selected_sprite_count(),10);
        assert_eq!(ppu.selected_sprites[0].x,-8);
    }

    #[test]
    fn oam_dma_mode3_sprite_fetch_observes_live_tile_and_attributes() {
        let mut bus=bus();
        bus.write(0xFF40,0x93);
        bus.write(0xFF47,0xE4);
        bus.write(0xFF48,0xE4);
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFE02,1);
        bus.write(0x8000+16,0xFF); // Tile 1: visible color 1.
        bus.write(0x8000+32,0x00); // Tile 2: transparent color 0.
        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,80); // Finish mode-2 selection.
        assert_eq!(ppu.selected_sprite_count,1);
        assert_eq!(ppu.selected_sprites[0].tile,0);

        for index in 0..4u16 {
            bus.write(0xC000+index,0);
        }
        bus.write(0xC000,16);
        bus.write(0xC001,8);
        bus.write(0xC002,2);
        bus.write(0xC003,0);
        bus.write(0xFF46,0xC0); // Start DMA during mode 3.
        for _ in 0..16 {
            bus.tick_oam_dma_t_cycle(); // Commit the first four OAM bytes.
        }
        assert_eq!(bus.ppu_read_oam_for_sprite_fetch(2),2);
        ppu.tick(&mut bus,173); // Reach HBlank and render the line.
        assert_eq!(ppu.framebuffer()[0],WHITE,
            "mode-3 sprite fetch must observe the tile written by active OAM DMA");
    }

    #[test]
    fn object_fetch_stalls_bg_fifo_and_emits_sprite_pixels_during_mode3() {
        let mut bus=bus();
        bus.write(0xFF40,0x93);
        bus.write(0xFF48,0xE4);
        bus.write(0x8000,0x80);
        bus.write(0x8001,0x00);
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFE02,0);
        bus.write(0xFE03,0);
        let mut ppu=Ppu::new();

        ppu.tick(&mut bus,93);
        assert!(ppu.obj_fetch_active,"the object fetch starts at visible X=0");
        assert_eq!(ppu.bg_output_x,0,"the object fetch holds BG pixel output");
        assert_eq!(ppu.obj_fetch_stall,11,"X=0 with SCX=0 uses the eleven-dot fetch phase");

        ppu.tick(&mut bus,10);
        assert!(!ppu.obj_fetch_active,"the scheduled object fetch completes after its phase");
        assert_eq!(ppu.bg_output_x,0,"BG output resumes on the dot after the object fetch");
        assert!(ppu.obj_fifo_valid(0),"the fetched pixel is at the OBJ FIFO head");
        assert!(!ppu.obj_fifo_valid(1),"the next pixel is transparent");
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.bg_output_x,1);
        assert_eq!(ppu.framebuffer()[0],LIGHT,"the fetched OBJ pixel is composed as it leaves the BG FIFO");
        assert!(!ppu.obj_fifo_valid(0),"emitting a BG pixel shifts the OBJ FIFO head");
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.bg_output_x,2);
        assert_eq!(ppu.framebuffer()[1],WHITE,"the transparent next OBJ FIFO pixel does not leak into X=1");
    }

    #[test]
    fn live_obj_fifo_fetches_flipped_8x16_tile_half() {
        let mut bus=bus();
        bus.write(0xFF40,0x97); // LCD, OBJ, unsigned tiles, 8x16 mode.
        bus.write(0xFF48,0xE4);
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFE02,1); // 8x16 mode ignores tile bit 0.
        bus.write(0xFE03,0x40); // Vertical flip: line zero maps to row 15.
        bus.write(0x8000+16+14,0x80); // Tile 1, row 7, source pixel zero.
        bus.write(0x8000+16+15,0x00);

        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,104);
        assert_eq!(ppu.bg_output_x,1);
        assert_eq!(ppu.framebuffer()[0],LIGHT,
            "the live OBJ fetcher must select the lower tile half after vertical flip");
    }

    #[test]
    fn live_cgb_obj_fetch_uses_vram_bank_and_horizontal_flip() {
        let mut rom=vec![0;0x8000];
        rom[0x143]=0x80;rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        let mut bus=MemoryBus::new(HardwareMode::Cgb,Cartridge::from_bytes(rom).unwrap());
        bus.write(0xFF40,0x93);
        // OBJ palette 0: color 1 = blue.
        bus.write(0xFF6A,0x80);
        for value in [0x00,0x00,0x00,0x7C] {bus.write(0xFF6B,value);}
        // Tile 2 in VRAM bank 1 has source pixel 7 set. H-flip moves it to X=0.
        bus.write(0xFF4F,1);
        bus.write(0x8020,0x01);
        bus.write(0x8021,0x00);
        bus.write(0xFF4F,0);
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFE02,2);
        bus.write(0xFE03,0x28); // VRAM bank 1 + horizontal flip.

        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,104);
        assert_eq!(ppu.bg_output_x,1);
        assert_eq!(ppu.framebuffer()[0],0xFF0000FF,
            "the live OBJ fetcher must honor CGB bank selection and horizontal flip");
    }

    #[test]
    fn cgb_fifo_composition_applies_bg_tile_and_obj_behind_priority() {
        fn render(bg_color:u8,bg_priority:bool,obj_behind:bool)->u32 {
            let mut rom=vec![0;0x8000];
            rom[0x143]=0x80;rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
            let mut bus=MemoryBus::new(HardwareMode::Cgb,Cartridge::from_bytes(rom).unwrap());

            // BG palette color 1 = red; OBJ palette color 1 = blue.
            bus.write(0xFF68,0x80);
            for value in [0x00,0x00,0x1F,0x00] {bus.write(0xFF69,value);}
            bus.write(0xFF6A,0x80);
            for value in [0x00,0x00,0x00,0x7C] {bus.write(0xFF6B,value);}

            // BG tile 0 and OBJ tile 2 both use color index 1 when enabled.
            bus.write(0x8000,if bg_color==0 {0x00}else{0xFF});
            bus.write(0x8020,0xFF);
            bus.write(0x9800,0);
            bus.write(0xFF4F,1);
            bus.write(0x9800,if bg_priority {0x80}else{0x00});
            bus.write(0xFF4F,0);

            bus.write(0xFE00,16);
            bus.write(0xFE01,8);
            bus.write(0xFE02,2);
            bus.write(0xFE03,if obj_behind {0x80}else{0x00});
            bus.write(0xFF40,0x93);

            let mut ppu=Ppu::new();
            ppu.tick(&mut bus,104);
            ppu.framebuffer()[0]
        }

        assert_eq!(render(1,true,false),0xFFFF0000,
            "CGB BG tile priority hides OBJ over a nonzero BG pixel");
        assert_eq!(render(1,false,true),0xFFFF0000,
            "the OBJ behind-BG attribute hides OBJ over a nonzero BG pixel");
        assert_eq!(render(0,true,true),0xFF0000FF,
            "BG color index zero never hides an OBJ, even with both priority flags set");
    }

    #[test]
    fn obj_fifo_merges_overlapping_fetches_using_dmg_oam_priority() {
        let mut bus=bus();
        bus.write(0xFF40,0x93);
        bus.write(0xFF48,0xE4);
        bus.write(0x8000,0xFF); // tile 0: color 1 across the row
        bus.write(0x8001,0x00);
        bus.write(0x8010,0x00); // tile 1: color 2 across the row
        bus.write(0x8011,0xFF);
        for (index,tile) in [0u8,1u8].into_iter().enumerate() {
            let base=0xFE00+index as u16*4;
            bus.write(base,16);
            bus.write(base+1,8);
            bus.write(base+2,tile);
            bus.write(base+3,0);
        }
        let mut ppu=Ppu::new();

        ppu.tick(&mut bus,93);
        assert!(ppu.obj_fetch_active);
        ppu.tick(&mut bus,10);
        assert!(!ppu.obj_fetch_active);
        ppu.tick(&mut bus,1);
        assert!(ppu.obj_fetch_active,"the second overlapping sprite fetches at the same output X");
        ppu.tick(&mut bus,10);
        assert!(!ppu.obj_fetch_active);
        assert!(ppu.obj_fifo_valid(0));
        ppu.tick(&mut bus,1);

        assert_eq!(ppu.framebuffer()[0],LIGHT,
            "the first OAM entry wins even though the later fetch overlaps the same FIFO pixels");
        assert!(ppu.obj_fifo_valid(0),"the overlapping sprite FIFO retains the next pixel after shifting");
    }

    #[test]
    fn cached_sprite_rows_preserve_horizontal_and_vertical_flips() {
        let mut bus=bus();
        bus.write(0xFF40,0x93);
        bus.write(0xFF48,0xE4);
        // Pixel zero of row zero and row seven are color 1.
        bus.write(0x8000,0x80);
        bus.write(0x8001,0x00);
        bus.write(0x8000+14,0x80);
        bus.write(0x8000+15,0x00);
        // Adjacent sprites: the first is horizontally flipped, the second vertically.
        bus.write(0xFE00,16);bus.write(0xFE01,8);bus.write(0xFE02,0);bus.write(0xFE03,0x20);
        bus.write(0xFE04,16);bus.write(0xFE05,16);bus.write(0xFE06,0);bus.write(0xFE07,0x40);

        let mut ppu=Ppu::new();
        ppu.render_sprites(&bus,0x93,0);
        assert_eq!(ppu.framebuffer()[0],WHITE);
        assert_eq!(ppu.framebuffer()[7],LIGHT,"horizontal flip moves source bit 7 to screen X=7");
        assert_eq!(ppu.framebuffer()[8],LIGHT,"vertical flip selects source row 7");
        assert_eq!(ppu.framebuffer()[15],WHITE);
    }

    #[test]
    fn cached_8x16_sprite_row_uses_flipped_tile_half() {
        let mut bus=bus();
        bus.write(0xFF40,0x97); // LCD, unsigned tile data, objects, 8x16 objects
        bus.write(0xFF48,0xE4);
        // Vertical flip maps line zero to line fifteen: tile 1, row 7.
        bus.write(0x8000+16+14,0x80);
        bus.write(0x8000+16+15,0x00);
        bus.write(0xFE00,16);bus.write(0xFE01,8);
        bus.write(0xFE02,1);bus.write(0xFE03,0x40);
        let mut ppu=Ppu::new();
        ppu.render_sprites(&bus,0x97,0);
        assert_eq!(ppu.framebuffer()[0],LIGHT);
        assert_eq!(ppu.framebuffer()[1],WHITE);
    }

    #[test]
    fn dmg_sprite_priority_prefers_leftmost_then_oam_order() {
        let mut bus=bus();
        bus.write(0xFF48,0xE4);
        // Sprite 0 is farther right and uses color 1; sprite 1 is leftmost
        // and uses color 2. At X=1 both overlap, so DMG X priority wins.
        bus.write(0x8000,0xFF); // tile 0: color 1
        bus.write(0x8001,0x00);
        bus.write(0x8010,0x00); // tile 1: color 2
        bus.write(0x8011,0xFF);
        bus.write(0xFE00,16);bus.write(0xFE01,9);bus.write(0xFE02,0);
        bus.write(0xFE04,16);bus.write(0xFE05,8);bus.write(0xFE06,1);
        let mut ppu=Ppu::new();
        ppu.render_sprites(&bus,0x93,0);
        assert_eq!(ppu.framebuffer()[1],DARK,"leftmost object wins even when it has a later OAM index");

        // Equal X coordinates fall back to the lower OAM index.
        bus.write(0xFE05,9);
        let mut tied=Ppu::new();
        tied.render_sprites(&bus,0x93,0);
        assert_eq!(tied.framebuffer()[1],LIGHT,"lower OAM index wins an X-coordinate tie");
    }

    #[test]
    fn cgb_sprite_priority_uses_oam_order_and_tile_bank_attribute() {
        let mut rom=vec![0;0x8000];
        rom[0x143]=0x80;rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        let mut bus=MemoryBus::new(HardwareMode::Cgb,Cartridge::from_bytes(rom).unwrap());
        // OBJ palette 0: color 1 red, color 2 blue.
        bus.write(0xFF6A,0x80);
        // Color 0 = black, color 1 = red, color 2 = blue.
        for value in [0x00,0x00,0x1F,0x00,0x00,0x7C] { bus.write(0xFF6B,value); }
        bus.write(0x8000,0xFF);bus.write(0x8001,0x00); // bank 0 tile 0: color 1
        bus.write(0xFF4F,1);
        bus.write(0x8000,0x00);bus.write(0x8001,0xFF); // bank 1 tile 0: color 2
        bus.write(0xFF4F,0);
        // OAM entry 0 is farther right but has higher priority than entry 1.
        bus.write(0xFE00,16);bus.write(0xFE01,9);bus.write(0xFE02,0);
        bus.write(0xFE04,16);bus.write(0xFE05,8);bus.write(0xFE06,0);
        bus.write(0xFE07,0x08); // entry 1 fetches tile data from VRAM bank 1
        let mut ppu=Ppu::new();
        ppu.render_sprites(&bus,0x93,0);
        assert_eq!(ppu.framebuffer()[1],0xFFFF0000,
            "CGB object priority follows OAM order, not screen X");

        // Move entry 0 behind entry 1 in OAM and bank 1's tile becomes visible.
        bus.write(0xFE00,0);
        let mut banked=Ppu::new();
        banked.render_sprites(&bus,0x93,0);
        assert_eq!(banked.framebuffer()[1],0xFF0000FF,
            "CGB OBJ attribute bit 3 selects VRAM bank 1");
    }

    #[test]
    fn cgb_bg_tile_priority_hides_objects_only_behind_nonzero_bg_pixels() {
        let mut rom=vec![0;0x8000];
        rom[0x143]=0x80;rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        let mut bus=MemoryBus::new(HardwareMode::Cgb,Cartridge::from_bytes(rom).unwrap());
        // BG palette color 1 = red; OBJ palette color 1 = blue.
        bus.write(0xFF68,0x80);
        // Color 0 = black, color 1 = red.
        for value in [0x00,0x00,0x1F,0x00] { bus.write(0xFF69,value); }
        bus.write(0xFF6A,0x80);
        // Color 0 = black, color 1 = blue.
        for value in [0x00,0x00,0x00,0x7C] { bus.write(0xFF6B,value); }
        bus.write(0x8000,0xFF); // BG tile 0: color 1
        bus.write(0x8020,0xFF); // OBJ tile 2: color 1
        bus.write(0x9800,0); // BG map tile 0
        bus.write(0xFF4F,1);
        bus.write(0x9800,0x80); // CGB BG attribute: priority over OBJ
        bus.write(0xFF4F,0);
        bus.write(0xFE00,16);bus.write(0xFE01,8);bus.write(0xFE02,2);
        let mut ppu=Ppu::new();
        let (bg_id,bg_color,_,bg_priority)=ppu.background_pixel(&bus,0x93,0,0);
        assert_eq!(bg_id,1);
        assert!(bg_priority);
        ppu.bg_ids[0]=bg_id;
        ppu.bg_priority[0]=bg_priority;
        ppu.framebuffer[0]=bg_color;
        ppu.render_sprites(&bus,0x93,0);
        assert_eq!(ppu.framebuffer()[0],bg_color,
            "a nonzero BG pixel with CGB priority hides the OBJ pixel");

        // A priority-marked BG tile with color index zero does not hide OBJ.
        bus.write(0x8000,0x00);
        let mut transparent_bg=Ppu::new();
        let (bg_id,_,_,bg_priority)=transparent_bg.background_pixel(&bus,0x93,0,0);
        assert_eq!(bg_id,0);
        transparent_bg.bg_ids[0]=bg_id;
        transparent_bg.bg_priority[0]=bg_priority;
        transparent_bg.render_sprites(&bus,0x93,0);
        assert_eq!(transparent_bg.framebuffer()[0],0xFF0000FF);
    }

    #[test]
    fn oam_dma_owns_oam_bus_and_ppu_sees_unavailable_entries() {
        let mut bus=bus();
        bus.write(0xFF40,0x93);
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFF46,0xC0);
        assert_eq!(bus.ppu_read_oam(0),0xFF);
        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,80);
        assert_eq!(ppu.selected_sprite_count,0);
    }

    #[test]
    fn mode3_duration_combines_fine_scroll_and_window_startup_penalty() {
        let mut bus=bus();
        bus.write(0xFF40,0xB1); // LCD, BG, window enabled
        bus.write(0xFF43,5);
        bus.write(0xFF4A,0);
        bus.write(0xFF4B,7); // window starts at screen X=0
        let mut ppu=Ppu::new();
        ppu.tick(&mut bus,81);
        assert_eq!(ppu.transfer_end,456,
            "the PPU must wait for actual FIFO completion instead of predicting mode 3");
        while ppu.mode()==PpuMode::Transfer { ppu.tick(&mut bus,1); }
        assert_eq!(ppu.transfer_end,263,
            "five fine-scroll dots and six window restart dots extend the actual pipeline");
        assert_eq!(ppu.dot(),264);
    }

    #[test]
    fn mode3_sprite_penalty_excludes_hidden_or_disabled_objects() {
        let mut bus=bus();
        bus.write(0xFF40,0x91); // LCD and BG, OBJ disabled
        bus.write(0xFE00,16);bus.write(0xFE01,8);
        let mut disabled=Ppu::new();
        disabled.tick(&mut bus,81);
        assert_eq!(disabled.transfer_end,456);
        while disabled.mode()==PpuMode::Transfer { disabled.tick(&mut bus,1); }
        assert_eq!(disabled.transfer_end,252);

        bus.write(0xFF40,0x93); // enable OBJ
        bus.write(0xFE01,0); // fully left of the visible screen
        let mut hidden=Ppu::new();
        hidden.tick(&mut bus,81);
        assert_eq!(hidden.transfer_end,456);
        hidden.tick(&mut bus,12);
        assert!(!hidden.obj_fetch_active,"a fully clipped sprite must not start an OBJ fetch");
        assert_eq!(hidden.obj_fetched_mask,0);
        while hidden.mode()==PpuMode::Transfer { hidden.tick(&mut bus,1); }
        assert_eq!(hidden.transfer_end,252,"a fully clipped object adds no fetch stall");

        bus.write(0xFE01,1); // one visible pixel at X=0
        let mut visible=Ppu::new();
        visible.tick(&mut bus,81);
        assert_eq!(visible.transfer_end,456);
        while visible.mode()==PpuMode::Transfer { visible.tick(&mut bus,1); }
        assert_eq!(visible.transfer_end,262,
            "the first visible object adds its real ten-dot fetch stall");
    }

    #[test] fn mode3_duration_includes_sprite_fetch_penalty() {
        let mut bus=bus();
        bus.write(0xFF40,0x93);bus.write(0xFF43,0);bus.write(0xFF42,0);
        bus.write(0xFE00,16);bus.write(0xFE01,8);
        let mut ppu=Ppu::new();ppu.tick(&mut bus,80);
        ppu.tick(&mut bus,183);
        assert_eq!(ppu.dot(),263);assert_eq!(ppu.mode(),PpuMode::Transfer);
        ppu.tick(&mut bus,1);
        assert_eq!(ppu.mode(),PpuMode::HBlank);
    }
    #[test] fn cgb_palette_ram_auto_increments_and_renders_rgb555() {
        let mut rom=vec![0;0x8000];rom[0x143]=0x80;rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        let mut bus=MemoryBus::new(HardwareMode::Cgb,Cartridge::from_bytes(rom).unwrap());
        bus.write(0xFF68,0x80);bus.write(0xFF69,0x1F);bus.write(0xFF69,0x00);
        assert_eq!(bus.read(0xFF68)&0x3F,2);
        assert_eq!(bus.ppu_palette_color(false,0,0),0xFFFF0000);
        bus.write(0xFF6A,0x80);bus.write(0xFF6B,0x00);bus.write(0xFF6B,0x7C);
        assert_eq!(bus.ppu_palette_color(true,0,0),0xFF0000FF);
    }
    #[test]
    fn cgb_monochrome_compatibility_renders_boot_loaded_bg_and_obj_palettes() {
        let mut rom = vec![0; 0x8000];
        rom[0x147] = 0;
        rom[0x148] = 0;
        rom[0x149] = 0;
        let cart = Cartridge::from_bytes(rom).unwrap();
        let mut bus = MemoryBus::new(HardwareMode::CgbCompatibility, cart);
        bus.set_boot_rom(vec![0; 0x900]).unwrap();

        // BG palette 0, color 0 = red.
        bus.write(0xFF68, 0x80);
        bus.write(0xFF69, 0x1F);
        bus.write(0xFF69, 0x00);
        // OBJ palette 0, color 1 = green.
        bus.write(0xFF6A, 0x82);
        bus.write(0xFF6B, 0xE0);
        bus.write(0xFF6B, 0x03);
        bus.write(0xFF47, 0xE4);
        bus.write(0xFF48, 0xE4);
        bus.write(0xFF40, 0x93);
        bus.write(0x9800, 1); // Background uses blank tile 1 (color index 0).
        bus.write(0x8000, 0xFF); // Sprite tile 0, first row: color index 1.
        bus.write(0xFE00, 16);
        bus.write(0xFE01, 8);
        bus.write(0xFE02, 0);
        bus.write(0xFE03, 0);
        bus.write(0xFF50, 1);

        let mut ppu = Ppu::new();
        assert_eq!(ppu.background_pixel(&bus, 0x93, 0, 0).1, 0xFFFF0000);
        ppu.render_sprites(&bus, 0x93, 0);
        assert_eq!(ppu.framebuffer()[0], 0xFF00FF00);
        assert_eq!(bus.read(0xFF68), 0xFF, "palette index registers lock after boot");
    }

    #[test]
    fn gba_legacy_dmg_mode_uses_locked_hle_compatibility_palettes() {
        let mut rom=vec![0;0x8000];
        rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        let mut bus=MemoryBus::new(
            HardwareMode::GbaCompatibilityDmg,
            Cartridge::from_bytes(rom).unwrap(),
        );

        // The HLE CGB-system-ROM phase seeds compatibility palettes, but
        // DMG-mode software cannot access the CGB palette index/data ports.
        assert_eq!(bus.ppu_palette_color(false,0,1),0xFFADADAD);
        assert_eq!(bus.ppu_palette_color(true,0,1),0xFFADADAD);
        assert_eq!(bus.read(0xFF68),0xFF);
        assert_eq!(bus.read(0xFF6A),0xFF);
        bus.write(0xFF68,0x80);
        bus.write(0xFF69,0x1F);
        assert_eq!(bus.ppu_palette_color(false,0,1),0xFFADADAD);

        bus.write(0xFF40,0x93);
        bus.write(0xFF47,0xE4);
        bus.write(0xFF48,0xE4);
        bus.write(0x8000,0xFF); // Tile 0 row 0: color index 1.
        bus.write(0xFE00,16);
        bus.write(0xFE01,8);
        bus.write(0xFE02,0);
        bus.write(0xFE03,0);

        let mut ppu=Ppu::new();
        assert_eq!(ppu.background_pixel(&bus,0x93,0,0).1,0xFFADADAD);
        ppu.render_sprites(&bus,0x93,0);
        assert_eq!(ppu.framebuffer()[0],0xFFADADAD);
    }

    #[test]
    fn gba_legacy_cgb_mode_renders_native_cgb_palette_data() {
        let mut rom=vec![0;0x8000];
        rom[0x143]=0x80;rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        let mut bus=MemoryBus::new(
            HardwareMode::GbaCompatibilityCgb,
            Cartridge::from_bytes(rom).unwrap(),
        );
        bus.write(0xFF68,0x80);
        bus.write(0xFF69,0x1F);
        bus.write(0xFF69,0x00);
        assert_eq!(bus.ppu_palette_color(false,0,0),0xFFFF0000);
        let mut ppu=Ppu::new();
        assert_eq!(ppu.background_pixel(&bus,0x91,0,0).1,0xFFFF0000);
    }

    #[test] fn vblank_starts_at_line_144_and_requests_interrupt() {
        let mut bus=bus();let mut ppu=Ppu::new();bus.write(0xFF40,0x80);
        assert!(!ppu.tick(&mut bus,456*143));
        assert!(ppu.tick(&mut bus,456));
        assert_eq!(ppu.line(),144);assert_ne!(bus.interrupt_flags()&1,0);
    }
}