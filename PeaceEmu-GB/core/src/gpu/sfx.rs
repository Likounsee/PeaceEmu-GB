use std::cmp;

use arrayvec::ArrayVec;

use super::regs::*;

use super::layer::*;
use super::*;

/// Exchange the green channel of each even/odd output pixel pair.
/// Applied after BG/OBJ composition, at the final display output stage.
fn swap_green_channels(pixels: &mut [u32]) {
    // Rgb15::to_rgb24 expands 5-bit channels by shifting them left three bits.
    // Green therefore occupies bits 11..15; bits 8..10 belong to blue.
    const GREEN_MASK: u32 = 0x0000_f800;
    for pair in pixels.chunks_exact_mut(2) {
        let left_green = pair[0] & GREEN_MASK;
        let right_green = pair[1] & GREEN_MASK;
        pair[0] = (pair[0] & !GREEN_MASK) | right_green;
        pair[1] = (pair[1] & !GREEN_MASK) | left_green;
    }
}

impl Rgb15 {
    fn blend_with(self, other: Rgb15, my_weight: u16, other_weight: u16) -> Rgb15 {
        let r = cmp::min(31, (self.r() * my_weight + other.r() * other_weight) >> 4);
        let g = cmp::min(31, (self.g() * my_weight + other.g() * other_weight) >> 4);
        let b = cmp::min(31, (self.b() * my_weight + other.b() * other_weight) >> 4);
        Rgb15::from_rgb(r, g, b)
    }
}

/// Filters a background indexes array by whether they're active
fn filter_window_backgrounds(
    backgrounds: &[usize],
    window_flags: WindowFlags,
) -> ArrayVec<usize, 4> {
    backgrounds
        .iter()
        .copied()
        .filter(|bg| window_flags.bg_enabled(*bg))
        .collect()
}

impl Gpu {
    #[allow(unused)]
    fn layer_to_pixel(&mut self, x: usize, y: usize, layer: &RenderLayer) -> Rgb15 {
        match layer.kind {
            RenderLayerKind::Background0 => self.bg_line[0][x],
            RenderLayerKind::Background1 => self.bg_line[1][x],
            RenderLayerKind::Background2 => self.bg_line[2][x],
            RenderLayerKind::Background3 => self.bg_line[3][x],
            RenderLayerKind::Objects => self.obj_buffer_get(x, y).color,
            RenderLayerKind::Backdrop => Rgb15(self.palette_ram.read_16(0)),
        }
    }

    /// Composes the render layers into a final scanline while applying needed special effects, and render it to the frame buffer
    pub fn finalize_scanline(&mut self, bg_start: usize, bg_end: usize) {
        let backdrop_color = Rgb15(self.palette_ram.read_16(0));

        // filter out disabled backgrounds and sort by priority
        // the backgrounds are sorted once for the entire scanline
        let mut sorted_backgrounds: ArrayVec<usize, 4> = (bg_start..=bg_end)
            .filter(|bg| self.dispcnt.enable_bg[*bg])
            .collect();
        sorted_backgrounds.sort_by_key(|bg| (self.bgcnt[*bg].priority, *bg));

        let y = self.vcount;

        let output = unsafe {
            let ptr = self.frame_buffer[y * DISPLAY_WIDTH..].as_mut_ptr();
            std::slice::from_raw_parts_mut(ptr, DISPLAY_WIDTH)
        };

        if !self.dispcnt.is_using_windows() {
            for (x, pixel) in output.iter_mut().enumerate() {
                let win = WindowInfo::new(WindowType::WinNone, WindowFlags::all());
                *pixel = self
                    .finalize_pixel(x, y, &win, &sorted_backgrounds, backdrop_color)
                    .to_rgb24();
            }
        } else {
            let mut occupied = [false; DISPLAY_WIDTH];
            let mut occupied_count = 0;
            if self.dispcnt.enable_window0 && self.win0.contains_y(y) {
                let win = WindowInfo::new(WindowType::Win0, self.win0.flags);
                let backgrounds = filter_window_backgrounds(&sorted_backgrounds, win.flags);
                for (x, is_occupid) in occupied
                    .iter_mut()
                    .enumerate()
                    .take(self.win0.right())
                    .skip(self.win0.left())
                {
                    output[x] = self
                        .finalize_pixel(x, y, &win, &backgrounds, backdrop_color)
                        .to_rgb24();
                    *is_occupid = true;
                    occupied_count += 1;
                }
            }
            if occupied_count == DISPLAY_WIDTH {
                if self.green_swap {
                    swap_green_channels(output);
                }
                return;
            }
            if self.dispcnt.enable_window1 && self.win1.contains_y(y) {
                let win = WindowInfo::new(WindowType::Win1, self.win1.flags);
                let backgrounds = filter_window_backgrounds(&sorted_backgrounds, win.flags);
                for (x, is_occupid) in occupied
                    .iter_mut()
                    .enumerate()
                    .take(self.win1.right())
                    .skip(self.win1.left())
                {
                    if *is_occupid {
                        continue;
                    }
                    output[x] = self
                        .finalize_pixel(x, y, &win, &backgrounds, backdrop_color)
                        .to_rgb24();
                    *is_occupid = true;
                    occupied_count += 1;
                }
            }
            if occupied_count == DISPLAY_WIDTH {
                if self.green_swap { swap_green_channels(output); }
                return;
            }
            let win_out = WindowInfo::new(WindowType::WinOut, self.winout_flags);
            let win_out_backgrounds = filter_window_backgrounds(&sorted_backgrounds, win_out.flags);
            if self.dispcnt.enable_obj_window {
                let win_obj = WindowInfo::new(WindowType::WinObj, self.winobj_flags);
                let win_obj_backgrounds =
                    filter_window_backgrounds(&sorted_backgrounds, win_obj.flags);
                for (x, is_occupied) in occupied.iter().enumerate().take(DISPLAY_WIDTH) {
                    if *is_occupied {
                        continue;
                    }
                    let obj_entry = self.obj_buffer_get(x, y);
                    if obj_entry.window {
                        // WinObj
                        output[x] = self
                            .finalize_pixel(x, y, &win_obj, &win_obj_backgrounds, backdrop_color)
                            .to_rgb24();
                    } else {
                        // WinOut
                        output[x] = self
                            .finalize_pixel(x, y, &win_out, &win_out_backgrounds, backdrop_color)
                            .to_rgb24();
                    }
                }
            } else {
                for (x, is_occupied) in occupied.iter().enumerate() {
                    if *is_occupied {
                        continue;
                    }
                    output[x] = self
                        .finalize_pixel(x, y, &win_out, &win_out_backgrounds, backdrop_color)
                        .to_rgb24();
                }
            }
        }
        if self.green_swap {
            swap_green_channels(output);
        }
    }

    #[must_use]
    fn finalize_pixel(
        &mut self,
        x: usize,
        y: usize,
        win: &WindowInfo,
        backgrounds: &[usize],
        backdrop_color: Rgb15,
    ) -> Rgb15 {
        // The backdrop layer is the default
        let backdrop_layer = RenderLayer::backdrop(backdrop_color);

        // Backgrounds are already sorted
        // lets start by taking the first 2 backgrounds that have an opaque pixel at x
        let mut it = backgrounds
            .iter()
            .filter(|i| !self.bg_line[**i][x].is_transparent())
            .take(2);

        let mut top_layer = it.next().map_or(backdrop_layer, |bg| {
            RenderLayer::background(*bg, self.bg_line[*bg][x], self.bgcnt[*bg].priority)
        });

        let mut bot_layer = it.next().map_or(backdrop_layer, |bg| {
            RenderLayer::background(*bg, self.bg_line[*bg][x], self.bgcnt[*bg].priority)
        });

        drop(it);

        // Now that backgrounds are taken care of, we need to check if there is an object pixel that takes priority of one of the layers
        let obj_entry = self.obj_buffer_get(x, y);
        if win.flags.obj_enabled() && self.dispcnt.enable_obj && !obj_entry.color.is_transparent() {
            let obj_layer = RenderLayer::objects(obj_entry.color, obj_entry.priority);
            if obj_layer.priority <= top_layer.priority {
                bot_layer = top_layer;
                top_layer = obj_layer;
            } else if obj_layer.priority <= bot_layer.priority {
                bot_layer = obj_layer;
            }
        }

        let top_flags = self.bldcnt.target1;
        let bot_flags = self.bldcnt.target2;

        let sfx_enabled =
            self.bldcnt.mode != BlendMode::BldNone && top_flags.contains_render_layer(&top_layer); // sfx must at least have a first target configured

        if win.flags.sfx_enabled()
            && top_layer.is_object()
            && obj_entry.alpha
            && bot_flags.contains_render_layer(&bot_layer)
        {
            self.do_alpha(top_layer.pixel, bot_layer.pixel)
        } else if win.flags.sfx_enabled() && sfx_enabled {
            let (top_layer, bot_layer) = (top_layer, bot_layer);
            match self.bldcnt.mode {
                BlendMode::BldAlpha => {
                    if bot_flags.contains_render_layer(&bot_layer) {
                        self.do_alpha(top_layer.pixel, bot_layer.pixel)
                    } else {
                        // alpha blending must have a 2nd target
                        top_layer.pixel
                    }
                }
                BlendMode::BldWhite => self.do_brighten(top_layer.pixel),

                BlendMode::BldBlack => self.do_darken(top_layer.pixel),

                BlendMode::BldNone => top_layer.pixel,
            }
        } else {
            // no blending, just use the top pixel
            top_layer.pixel
        }
    }

    #[inline]
    fn do_alpha(&self, upper: Rgb15, lower: Rgb15) -> Rgb15 {
        let eva = self.bldalpha.eva.min(16);
        let evb = self.bldalpha.evb.min(16);
        upper.blend_with(lower, eva, evb)
    }

    #[inline]
    fn do_brighten(&self, c: Rgb15) -> Rgb15 {
        let evy = self.bldy.min(16);
        c.blend_with(Rgb15::WHITE, 16 - evy, evy)
    }

    #[inline]
    fn do_darken(&self, c: Rgb15) -> Rgb15 {
        let evy = self.bldy.min(16);
        c.blend_with(Rgb15::BLACK, 16 - evy, evy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn green_swap_exchanges_only_green_channels_in_adjacent_pairs() {
        let mut pixels = [0x0011_2233, 0x0044_5566, 0x0077_8899, 0x00aa_bbcc];
        swap_green_channels(&mut pixels);
        assert_eq!(pixels, [0x0011_5233, 0x0044_2566, 0x0077_b899, 0x00aa_8bcc]);
    }

    #[test]
    fn alpha_blend_coefficients_are_clamped_to_sixteen() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        gpu.bldalpha.eva = 31;
        gpu.bldalpha.evb = 0;

        let result = gpu.do_alpha(Rgb15::from_rgb(16, 0, 0), Rgb15::BLACK);
        assert_eq!(result, Rgb15::from_rgb(16, 0, 0));

        gpu.bldalpha.eva = 0;
        gpu.bldalpha.evb = 31;
        let result = gpu.do_alpha(Rgb15::BLACK, Rgb15::from_rgb(0, 16, 0));
        assert_eq!(result, Rgb15::from_rgb(0, 16, 0));
    }

    #[test]
    fn brightness_coefficients_above_sixteen_are_clamped_for_both_effects() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        let source = Rgb15::from_rgb(7, 15, 23);

        gpu.bldy = 16;
        let full_brighten = gpu.do_brighten(source);
        let full_darken = gpu.do_darken(source);
        assert_eq!(full_brighten, Rgb15::WHITE);
        assert_eq!(full_darken, Rgb15::BLACK);

        for evy in 17..=31 {
            gpu.bldy = evy;
            assert_eq!(gpu.do_brighten(source), full_brighten, "EVY={evy}");
            assert_eq!(gpu.do_darken(source), full_darken, "EVY={evy}");
        }
    }

    #[test]
    fn semi_transparent_obj_blending_respects_window_effect_enable() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        gpu.dispcnt.enable_bg[0] = true;
        gpu.dispcnt.enable_obj = true;
        gpu.bgcnt[0].priority = 1;
        gpu.bg_line[0][0] = Rgb15::from_rgb(0, 0, 31);

        let obj = gpu.obj_buffer_get_mut(0, 0);
        obj.color = Rgb15::from_rgb(31, 0, 0);
        obj.priority = 0;
        obj.alpha = true;

        gpu.bldcnt.target2 = BlendFlags::BG0;
        gpu.bldalpha.eva = 8;
        gpu.bldalpha.evb = 8;

        let enabled = WindowInfo::new(
            WindowType::WinNone,
            WindowFlags::OBJ | WindowFlags::BG0 | WindowFlags::SFX,
        );
        let disabled = WindowInfo::new(
            WindowType::WinNone,
            WindowFlags::OBJ | WindowFlags::BG0,
        );

        let blended = gpu.finalize_pixel(0, 0, &enabled, &[0], Rgb15::BLACK);
        let unblended = gpu.finalize_pixel(0, 0, &disabled, &[0], Rgb15::BLACK);

        assert_eq!(blended, Rgb15::from_rgb(15, 0, 15));
        assert_eq!(unblended, Rgb15::from_rgb(31, 0, 0));
    }

    #[test]
    fn window1_uses_its_own_horizontal_bounds() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        gpu.dispcnt.enable_bg[0] = true;
        gpu.dispcnt.enable_window1 = true;

        gpu.win0.left = 0;
        gpu.win0.right = 10;
        gpu.win1.left = 20;
        gpu.win1.right = 30;
        gpu.win1.top = 0;
        gpu.win1.bottom = DISPLAY_HEIGHT as u8;
        gpu.win1.flags = WindowFlags::empty();
        gpu.winout_flags = WindowFlags::BG0;

        let bg_color = Rgb15::from_rgb(31, 0, 0);
        for x in 0..DISPLAY_WIDTH {
            gpu.bg_line[0][x] = bg_color;
        }

        gpu.finalize_scanline(0, 0);

        assert_eq!(gpu.frame_buffer[5], bg_color.to_rgb24());
        assert_eq!(gpu.frame_buffer[25], Rgb15(0).to_rgb24());
    }
}

