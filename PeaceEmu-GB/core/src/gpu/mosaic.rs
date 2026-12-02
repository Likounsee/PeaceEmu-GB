use super::*;

impl Gpu {
    /// Returns whether this background needs a fresh source scanline.
    /// Vertical mosaic reuses the first scanline of each configured block.
    pub(super) fn should_render_bg(&self, bg: usize) -> bool {
        !self.bgcnt[bg].mosaic
            || self.vcount.is_multiple_of(self.mosaic.bg_vsize() as usize + 1)
    }

    /// Apply screen-aligned horizontal mosaic to enabled background layers.
    /// Vertical mosaic is implemented by reusing the previous source row in
    /// should_render_bg, avoiding additional serialized GPU state.
    fn mosaic_bg(&mut self) {
        let horizontal_size = self.mosaic.bg_hsize() as usize + 1;
        for bg in 0..4 {
            if !self.bgcnt[bg].mosaic {
                continue;
            }

            for x in 0..DISPLAY_WIDTH {
                let source_x = (x / horizontal_size) * horizontal_size;
                self.bg_line[bg][x] = self.bg_line[bg][source_x];
            }
        }
    }

    pub fn mosaic_sfx(&mut self) {
        self.mosaic_bg();
        // OBJ mosaic is applied during sprite source-coordinate sampling.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn background_mosaic_repeats_screen_aligned_horizontal_pixels() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        gpu.bgcnt[0].mosaic = true;
        gpu.mosaic = RegMosaic(1); // 2-pixel horizontal blocks.

        for x in 0..DISPLAY_WIDTH {
            gpu.bg_line[0][x] = Rgb15((x + 1) as u16);
        }

        gpu.mosaic_sfx();

        assert_eq!(gpu.bg_line[0][0], gpu.bg_line[0][1]);
        assert_eq!(gpu.bg_line[0][2], gpu.bg_line[0][3]);
        assert_ne!(gpu.bg_line[0][0], gpu.bg_line[0][2]);
        assert_eq!(gpu.bg_line[0][239], gpu.bg_line[0][238]);
    }

    #[test]
    fn vertical_mosaic_renders_only_at_the_start_of_each_block() {
        let mut scheduler = Scheduler::new();
        let mut gpu = Gpu::new(&mut scheduler, Rc::new(Cell::new(Default::default())));
        gpu.bgcnt[0].mosaic = true;
        gpu.mosaic = RegMosaic(1 << 4); // 2 scanlines per vertical block.

        gpu.vcount = 0;
        assert!(gpu.should_render_bg(0));
        gpu.vcount = 1;
        assert!(!gpu.should_render_bg(0));
        gpu.vcount = 2;
        assert!(gpu.should_render_bg(0));

        gpu.bgcnt[0].mosaic = false;
        gpu.vcount = 1;
        assert!(gpu.should_render_bg(0));
    }
}
