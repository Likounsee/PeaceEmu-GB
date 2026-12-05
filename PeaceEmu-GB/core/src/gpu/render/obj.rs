use super::super::regs::*;
use super::super::*;

use num_derive::{FromPrimitive, ToPrimitive};
use rustboyadvance_utils::index2d;

const OVRAM: u32 = 0x0601_0000;
const PALRAM_OFS_FG: u32 = 0x200;
const ATTRS_SIZE: u32 = 2 * 3 + 2;

struct ObjAttrs(Attribute0, Attribute1, Attribute2);

const AFFINE_FILL: u32 = 2 * 3;

impl ObjAttrs {
    fn size(&self) -> (i32, i32) {
        match (self.1.size(), self.0.shape()) {
            (0, 0) /* Square */  => (8, 8),
            (1, 0) /* Square */  => (16, 16),
            (2, 0) /* Square */  => (32, 32),
            (3, 0) /* Square */  => (64, 64),
            (0, 1) /* Wide */  => (16, 8),
            (1, 1) /* Wide */  => (32, 8),
            (2, 1) /* Wide */  => (32, 16),
            (3, 1) /* Wide */  => (64, 32),
            (0, 2) /* Tall */  => (8, 16),
            (1, 2) /* Tall */  => (8, 32),
            (2, 2) /* Tall */  => (16, 32),
            (3, 2) /* Tall */  => (32, 64),
            _ => (8, 8), // according to commit f01016a30b2e8482d06798895ebc674370e81816 in melonDS
        }
    }
    fn coords(&self) -> (i32, i32) {
        let mut y = self.0.y_coord() as i16 as i32;
        let mut x = self.1.x_coord() as i16 as i32;
        if y >= (DISPLAY_HEIGHT as i32) {
            y -= 1 << 8;
        }
        if x >= (DISPLAY_WIDTH as i32) {
            x -= 1 << 9;
        }
        (x, y)
    }
    fn tile_format(&self) -> (usize, PixelFormat) {
        if self.0.is_8bpp() {
            (0x40, PixelFormat::BPP8)
        } else {
            (0x20, PixelFormat::BPP4)
        }
    }

    fn tile_base(&self, mapping: ObjMapping) -> u32 {
        let mut tile_number = self.2.tile() as u32;
        // In 2D mapping, bit 0 of an 8bpp OBJ tile number is ignored.
        // In 1D mapping it remains part of the 32-byte-based address.
        if self.0.is_8bpp() && matches!(mapping, ObjMapping::TwoDimension) {
            tile_number &= !1;
        }
        OVRAM - VRAM_ADDR + 0x20 * tile_number
    }

    fn bounding_box_size(&self) -> (i32, i32) {
        let (obj_w, obj_h) = self.size();
        if matches!(self.0.objtype(), ObjType::AffineDoubleSize) {
            (2 * obj_w, 2 * obj_h)
        } else {
            (obj_w, obj_h)
        }
    }

    fn intersects_scanline(&self, scanline: i32) -> bool {
        let (_, ref_y) = self.coords();
        let (_, bbox_h) = self.bounding_box_size();
        scanline >= ref_y && scanline < ref_y + bbox_h
    }

    fn rendering_cycles(&self) -> Option<u32> {
        let (obj_w, _) = self.size();
        match self.0.objtype() {
            ObjType::Hidden => None,
            ObjType::Normal => Some(obj_w as u32),
            ObjType::Affine => Some(10 + 2 * obj_w as u32),
            ObjType::AffineDoubleSize => Some(10 + 4 * obj_w as u32),
        }
    }
    fn affine_index(&self) -> u32 {
        let attr1 = (self.1).0;
        ((attr1 >> 9) & 0x1f) as u32
    }
    fn is_obj_window(&self) -> bool {
        self.0.objmode() == ObjMode::Window
    }
}

impl Gpu {
    fn get_affine_matrix(&mut self, affine_index: u32) -> AffineMatrix {
        let mut offset = AFFINE_FILL + affine_index * 16 * 2;
        let pa = self.oam.read_16(offset) as i16 as i32;
        offset += 2 + AFFINE_FILL;
        let pb = self.oam.read_16(offset) as i16 as i32;
        offset += 2 + AFFINE_FILL;
        let pc = self.oam.read_16(offset) as i16 as i32;
        offset += 2 + AFFINE_FILL;
        let pd = self.oam.read_16(offset) as i16 as i32;

        AffineMatrix { pa, pb, pc, pd }
    }

    fn read_obj_attrs(&mut self, obj: usize) -> ObjAttrs {
        let addr = ATTRS_SIZE * (obj as u32);
        let attr0 = Attribute0(self.oam.read_16(addr));
        let attr1 = Attribute1(self.oam.read_16(addr + 2));
        let attr2 = Attribute2(self.oam.read_16(addr + 4));
        ObjAttrs(attr0, attr1, attr2)
    }

    fn render_affine_obj(&mut self, attrs: ObjAttrs, _obj_num: usize) {
        let screen_y = self.vcount as i32;

        let (ref_x, ref_y) = attrs.coords();

        let (obj_w, obj_h) = attrs.size();

        let (bbox_w, bbox_h) = attrs.bounding_box_size();

        // skip this obj if not within its vertical bounds.
        if !(screen_y >= ref_y && screen_y < ref_y + bbox_h) {
            return;
        }

        if attrs.0.objmode() == ObjMode::Forbidden {
            return;
        }

        let tile_base = attrs.tile_base(self.dispcnt.obj_mapping());
        if tile_base < self.vram_obj_tiles_start {
            return;
        }

        let (tile_size, pixel_format) = attrs.tile_format();
        let palette_bank = match pixel_format {
            PixelFormat::BPP4 => attrs.2.palette(),
            _ => 0u32,
        };

        let tile_array_width = match self.dispcnt.obj_mapping() {
            ObjMapping::OneDimension => obj_w / 8,
            ObjMapping::TwoDimension => {
                if attrs.0.is_8bpp() {
                    16
                } else {
                    32
                }
            }
        };

        let affine_matrix = self.get_affine_matrix(attrs.affine_index());

        let half_width = bbox_w / 2;
        let half_height = bbox_h / 2;
        let screen_width = DISPLAY_WIDTH as i32;
        let iy = screen_y - (ref_y + half_height);
        let mosaic_enabled = attrs.0.mosaic();
        let mosaic_width = self.mosaic.obj_hsize() as i32 + 1;
        let mosaic_height = self.mosaic.obj_vsize() as i32 + 1;
        let sample_iy = if mosaic_enabled {
            ((iy + half_height) / mosaic_height) * mosaic_height - half_height
        } else {
            iy
        };

        macro_rules! render_loop {
            ($read_pixel_index_fn:ident) => {
                for ix in (-half_width)..(half_width) {
                    let screen_x = ref_x + half_width + ix;
                    if screen_x < 0 {
                        continue;
                    }
                    if screen_x >= screen_width {
                        break;
                    }
                    if self
                        .obj_buffer_get(screen_x as usize, screen_y as usize)
                        .priority
                        <= attrs.2.priority()
                        && !attrs.is_obj_window()
                    {
                        continue;
                    }

                    let sample_ix = if mosaic_enabled {
                        ((ix + half_width) / mosaic_width) * mosaic_width - half_width
                    } else {
                        ix
                    };
                    let transformed_x =
                        (affine_matrix.pa * sample_ix + affine_matrix.pb * sample_iy) >> 8;
                    let transformed_y =
                        (affine_matrix.pc * sample_ix + affine_matrix.pd * sample_iy) >> 8;
                    let texture_x = transformed_x + obj_w / 2;
                    let texture_y = transformed_y + obj_h / 2;
                    if texture_x >= 0 && texture_x < obj_w && texture_y >= 0 && texture_y < obj_h {
                        let tile_x = texture_x % 8;
                        let tile_y = texture_y % 8;
                        let tile_addr = tile_base
                            + index2d!(u32, texture_x / 8, texture_y / 8, tile_array_width)
                                * (tile_size as u32);
                        let pixel_index =
                            self.$read_pixel_index_fn(tile_addr, tile_x as u32, tile_y as u32);
                        let pixel_color =
                            self.get_palette_color(pixel_index as u32, palette_bank, PALRAM_OFS_FG);
                        if pixel_color != Rgb15::TRANSPARENT {
                            self.write_obj_pixel(
                                screen_x as usize,
                                screen_y as usize,
                                pixel_color,
                                &attrs,
                            );
                        }
                    }
                }
            };
        }

        match pixel_format {
            PixelFormat::BPP4 => render_loop!(read_pixel_index_bpp4),
            PixelFormat::BPP8 => render_loop!(read_pixel_index_bpp8),
        }
    }

    fn render_normal_obj(&mut self, attrs: ObjAttrs, _obj_num: usize) {
        let screen_y = self.vcount as i32;

        let (ref_x, ref_y) = attrs.coords();
        let (obj_w, obj_h) = attrs.size();

        // skip this obj if not within its vertical bounds.
        if !(screen_y >= ref_y && screen_y < ref_y + obj_h) {
            return;
        }

        if attrs.0.objmode() == ObjMode::Forbidden {
            return;
        }

        let tile_base = attrs.tile_base(self.dispcnt.obj_mapping());
        if tile_base < self.vram_obj_tiles_start {
            return;
        }

        let (tile_size, pixel_format) = attrs.tile_format();
        let palette_bank = match pixel_format {
            PixelFormat::BPP4 => attrs.2.palette(),
            _ => 0u32,
        };

        let tile_array_width = match self.dispcnt.obj_mapping() {
            ObjMapping::OneDimension => obj_w / 8,
            ObjMapping::TwoDimension => {
                if attrs.0.is_8bpp() {
                    16
                } else {
                    32
                }
            }
        };
        let mosaic_enabled = attrs.0.mosaic();
        let mosaic_width = self.mosaic.obj_hsize() as i32 + 1;
        let mosaic_height = self.mosaic.obj_vsize() as i32 + 1;

        // render the pixels
        let screen_width = DISPLAY_WIDTH as i32;
        let end_x = ref_x + obj_w;

        macro_rules! render_loop {
            ($read_pixel_index_fn:ident) => {
                for screen_x in ref_x..end_x {
                    if screen_x < 0 {
                        continue;
                    }
                    if screen_x >= screen_width {
                        break;
                    }
                    if self
                        .obj_buffer_get(screen_x as usize, screen_y as usize)
                        .priority
                        <= attrs.2.priority()
                        && !attrs.is_obj_window()
                    {
                        continue;
                    }
                    let mut sprite_y = screen_y - ref_y;
                    let mut sprite_x = screen_x - ref_x;
                    if mosaic_enabled {
                        sprite_x = (sprite_x / mosaic_width) * mosaic_width;
                        sprite_y = (sprite_y / mosaic_height) * mosaic_height;
                    }
                    sprite_y = if attrs.1.v_flip() {
                        obj_h - sprite_y - 1
                    } else {
                        sprite_y
                    };
                    sprite_x = if attrs.1.h_flip() {
                        obj_w - sprite_x - 1
                    } else {
                        sprite_x
                    };
                    let tile_x = sprite_x % 8;
                    let tile_y = sprite_y % 8;
                    let tile_addr = tile_base
                        + index2d!(u32, sprite_x / 8, sprite_y / 8, tile_array_width)
                            * (tile_size as u32);
                    let pixel_index =
                        self.$read_pixel_index_fn(tile_addr, tile_x as u32, tile_y as u32);
                    let pixel_color =
                        self.get_palette_color(pixel_index as u32, palette_bank, PALRAM_OFS_FG);
                    if pixel_color != Rgb15::TRANSPARENT {
                        self.write_obj_pixel(
                            screen_x as usize,
                            screen_y as usize,
                            pixel_color,
                            &attrs,
                        );
                    }
                }
            };
        }

        match pixel_format {
            PixelFormat::BPP4 => render_loop!(read_pixel_index_bpp4),
            PixelFormat::BPP8 => render_loop!(read_pixel_index_bpp8),
        }
    }

    fn write_obj_pixel(&mut self, x: usize, y: usize, pixel_color: Rgb15, attrs: &ObjAttrs) {
        let current_obj = self.obj_buffer_get_mut(x, y);
        let obj_mode = attrs.0.objmode();
        match obj_mode {
            ObjMode::Normal | ObjMode::Sfx => {
                current_obj.color = pixel_color;
                current_obj.priority = attrs.2.priority();
                current_obj.alpha = obj_mode == ObjMode::Sfx;
            }
            ObjMode::Window => {
                current_obj.window = true;
            }
            ObjMode::Forbidden => unreachable!(),
        }
    }

    pub(in super::super) fn render_objs(&mut self) {
        // Nintendo's AGB programming manual specifies 308 horizontal dots of
        // OBJ processing time normally, reduced to 240 when DISPCNT bit 5
        // disables OBJ evaluation during H-Blank. Six cycles are consumed
        // before OBJ evaluation.
        let mut remaining_cycles = if self.dispcnt.hblank_interval_free {
            240 * 4 - 6
        } else {
            308 * 4 - 6
        };

        for obj_num in 0..128 {
            let obj = self.read_obj_attrs(obj_num);
            let Some(rendering_cycles) = obj.rendering_cycles() else {
                continue;
            };
            if !obj.intersects_scanline(self.vcount as i32) {
                continue;
            }
            if rendering_cycles > remaining_cycles {
                // OBJ evaluation is in OAM order. Once the line's rendering
                // budget is exhausted, later objects cannot be displayed.
                break;
            }
            remaining_cycles -= rendering_cycles;

            match obj.0.objtype() {
                ObjType::Hidden => unreachable!(),
                ObjType::Normal => self.render_normal_obj(obj, obj_num),
                ObjType::Affine | ObjType::AffineDoubleSize => self.render_affine_obj(obj, obj_num),
            }
        }
    }
}

#[derive(Debug, FromPrimitive, ToPrimitive, Copy, Clone, PartialEq, Eq)]
#[repr(u16)]
pub enum ObjMode {
    Normal = 0b00,
    Sfx = 0b01,
    Window = 0b10,
    Forbidden = 0b11,
}

impl From<u16> for ObjMode {
    fn from(v: u16) -> ObjMode {
        ObjMode::from_u16(v).unwrap()
    }
}

#[derive(Debug, FromPrimitive, ToPrimitive, Copy, Clone, PartialEq)]
enum ObjType {
    Normal = 0b00,
    Affine = 0b01,
    Hidden = 0b10,
    AffineDoubleSize = 0b11,
}

impl From<u16> for ObjType {
    fn from(v: u16) -> ObjType {
        ObjType::from_u16(v).unwrap()
    }
}

bitfield! {
    pub struct Attribute0(u16);
    u16;
    y_coord, _ : 7, 0;
    into ObjType, objtype, _: 9, 8;
    into ObjMode, objmode, _: 11, 10;
    pub mosaic, _: 12;
    is_8bpp, _: 13;
    shape, _: 15, 14;
}

bitfield! {
    pub struct Attribute1(u16);
    u16;
    x_coord, _ : 8, 0;
    h_flip, _: 12;
    v_flip, _: 13;
    size, _: 15, 14;
}

bitfield! {
    pub struct Attribute2(u16);
    u16;
    tile, _: 9, 0;
    priority, _: 11, 10;
    into u32, palette, _: 15, 12;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn eight_bpp_obj_tile_number_alignment_depends_on_mapping_mode() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        gpu.dispcnt.enable_obj = true;

        // Sprite 0: 8x8, normal 8bpp, tile number 1.
        gpu.oam[0..6].copy_from_slice(&[0x00, 0x20, 0x00, 0x00, 0x01, 0x00]);
        for sprite in 1..128 {
            let offset = sprite * ATTRS_SIZE as usize;
            gpu.oam[offset..offset + 2].copy_from_slice(&0x0200u16.to_le_bytes());
        }

        // Distinct colors at tile 0 and tile 1 addresses.
        gpu.vram[0x1_0000] = 1;
        gpu.vram[0x1_0020] = 2;
        for (index, color) in [(1usize, 0x001f_u16), (2usize, 0x03e0_u16)] {
            let offset = 0x200 + index * 2;
            gpu.palette_ram[offset..offset + 2].copy_from_slice(&color.to_le_bytes());
        }

        // 2D mapping ignores bit 0 for 8bpp tile numbers.
        gpu.dispcnt.obj_character_vram_mapping = false;
        gpu.render_objs();
        assert_eq!(gpu.obj_buffer_get(0, 0).color, Rgb15(0x001f));

        // 1D mapping uses the supplied 32-byte tile number as the base.
        gpu.obj_buffer_reset();
        gpu.dispcnt.obj_character_vram_mapping = true;
        gpu.render_objs();
        assert_eq!(gpu.obj_buffer_get(0, 0).color, Rgb15(0x03e0));
    }

    #[test]
    fn obj_rendering_cycles_match_nintendo_hardware_cost_table() {
        let make_attrs = |attr0: u16, size: u16| {
            ObjAttrs(
                Attribute0(attr0),
                Attribute1(size << 14),
                Attribute2(0),
            )
        };

        assert_eq!(make_attrs(0, 0).rendering_cycles(), Some(8));
        assert_eq!(make_attrs(0x0100, 0).rendering_cycles(), Some(26));
        assert_eq!(make_attrs(0, 3).rendering_cycles(), Some(64));
        assert_eq!(make_attrs(0x0100, 3).rendering_cycles(), Some(138));
        assert_eq!(make_attrs(0x0300, 3).rendering_cycles(), Some(266));
        assert_eq!(make_attrs(0x0200, 3).rendering_cycles(), None);
    }

    #[test]
    fn obj_scanline_cycle_budget_counts_offscreen_objects_and_hblank_mode() {
        fn setup_gpu(offscreen_objects: usize, hblank_interval_free: bool) -> Gpu {
            let mut scheduler = Scheduler::new();
            let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
            gpu.dispcnt.enable_obj = true;
            gpu.dispcnt.hblank_interval_free = hblank_interval_free;

            // Offscreen 64x64 normal OBJs still consume their OAM-order
            // rendering budget. X=300 wraps to -212, fully left of screen.
            for sprite in 0..offscreen_objects {
                let offset = sprite * ATTRS_SIZE as usize;
                gpu.oam[offset..offset + 2].copy_from_slice(&0u16.to_le_bytes());
                gpu.oam[offset + 2..offset + 4]
                    .copy_from_slice(&(300u16 | (3 << 14)).to_le_bytes());
                gpu.oam[offset + 4..offset + 6].copy_from_slice(&1u16.to_le_bytes());
            }

            // The next 64x64 sprite is visible at x=0.
            let offset = offscreen_objects * ATTRS_SIZE as usize;
            gpu.oam[offset..offset + 2].copy_from_slice(&0u16.to_le_bytes());
            gpu.oam[offset + 2..offset + 4]
                .copy_from_slice(&(3u16 << 14).to_le_bytes());
            gpu.oam[offset + 4..offset + 6].copy_from_slice(&1u16.to_le_bytes());

            for sprite in offscreen_objects + 1..128 {
                let offset = sprite * ATTRS_SIZE as usize;
                gpu.oam[offset..offset + 2].copy_from_slice(&0x0200u16.to_le_bytes());
            }

            gpu.vram[0x1_0020] = 1;
            gpu.palette_ram[0x202..0x204].copy_from_slice(&0x001fu16.to_le_bytes());
            gpu
        }

        // 14 offscreen 64-pixel sprites cost 896 cycles. With H-Blank
        // reserved, only 954 cycles are available, leaving 58 after those
        // 14 sprites; the next 64-cycle sprite cannot be evaluated.
        let mut hblank_free_gpu = setup_gpu(14, true);
        hblank_free_gpu.render_objs();
        assert_eq!(
            hblank_free_gpu.obj_buffer_get(0, 0).color,
            Rgb15::TRANSPARENT
        );

        // Without reserving H-Blank, the same object fits in the larger
        // 308-dot budget.
        let mut normal_gpu = setup_gpu(14, false);
        normal_gpu.render_objs();
        assert_eq!(normal_gpu.obj_buffer_get(0, 0).color, Rgb15(0x001f));

        // 19 offscreen sprites consume 1216 cycles. Only ten remain from
        // the normal 1226-cycle budget, so the next sprite is dropped.
        let mut exhausted_gpu = setup_gpu(19, false);
        exhausted_gpu.render_objs();
        assert_eq!(
            exhausted_gpu.obj_buffer_get(0, 0).color,
            Rgb15::TRANSPARENT
        );
    }

    #[test]
    fn affine_eight_bpp_obj_tile_number_alignment_depends_on_mapping_mode() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        gpu.dispcnt.enable_obj = true;

        // Sprite 0: 8x8, affine 8bpp, tile number 1, identity matrix 0.
        gpu.oam[0..6].copy_from_slice(&[0x00, 0x21, 0x00, 0x00, 0x01, 0x00]);
        for sprite in 1..128 {
            let offset = sprite * ATTRS_SIZE as usize;
            gpu.oam[offset..offset + 2].copy_from_slice(&0x0200u16.to_le_bytes());
        }
        // PA, PB, PC and PD for affine matrix 0.
        for (offset, value) in [(6usize, 0x0100u16), (14, 0), (22, 0), (30, 0x0100)] {
            gpu.oam[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }

        // Distinct colors at tile 0 and tile 1 addresses.
        gpu.vram[0x1_0000] = 1;
        gpu.vram[0x1_0020] = 2;
        for (index, color) in [(1usize, 0x001f_u16), (2usize, 0x03e0_u16)] {
            let offset = 0x200 + index * 2;
            gpu.palette_ram[offset..offset + 2].copy_from_slice(&color.to_le_bytes());
        }

        gpu.dispcnt.obj_character_vram_mapping = false;
        gpu.render_objs();
        assert_eq!(gpu.obj_buffer_get(0, 0).color, Rgb15(0x001f));

        gpu.obj_buffer_reset();
        gpu.dispcnt.obj_character_vram_mapping = true;
        gpu.render_objs();
        assert_eq!(gpu.obj_buffer_get(0, 0).color, Rgb15(0x03e0));
    }

    #[test]
    fn normal_obj_mosaic_repeats_horizontal_and_vertical_source_pixels() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        gpu.dispcnt.enable_obj = true;
        gpu.mosaic = RegMosaic((1 << 8) | (1 << 12)); // 2x2 OBJ mosaic.

        // Sprite 0: 8x8, normal 4bpp, mosaic enabled, at (0, 0).
        gpu.oam[0..6].copy_from_slice(&[0x00, 0x10, 0x00, 0x00, 0x00, 0x00]);
        // Hide every other sprite.
        for sprite in 1..128 {
            let offset = sprite * ATTRS_SIZE as usize;
            gpu.oam[offset..offset + 2].copy_from_slice(&0x0200u16.to_le_bytes());
        }

        // First row contains palette indices 1..8; second row is index 9.
        gpu.vram[0x1_0000..0x1_0004]
            .copy_from_slice(&[0x21, 0x43, 0x65, 0x87]);
        gpu.vram[0x1_0004..0x1_0008].fill(0x99);
        for index in 1..=9usize {
            let color = (index as u16) | ((index as u16) << 5);
            let offset = 0x200 + index * 2;
            gpu.palette_ram[offset..offset + 2].copy_from_slice(&color.to_le_bytes());
        }

        gpu.vcount = 0;
        gpu.render_objs();
        let row_zero_left = gpu.obj_buffer_get(0, 0).color;
        let row_zero_right = gpu.obj_buffer_get(2, 0).color;
        assert_eq!(gpu.obj_buffer_get(1, 0).color, row_zero_left);
        assert_eq!(gpu.obj_buffer_get(3, 0).color, row_zero_right);
        assert_ne!(row_zero_left, row_zero_right);

        gpu.obj_buffer_reset();
        gpu.vcount = 1;
        gpu.render_objs();
        assert_eq!(gpu.obj_buffer_get(0, 1).color, row_zero_left);
        assert_eq!(gpu.obj_buffer_get(2, 1).color, row_zero_right);
    }
}

