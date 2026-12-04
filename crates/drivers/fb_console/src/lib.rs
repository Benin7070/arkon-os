//! Linear RGB framebuffer text console driver (`no_std`, zero heap allocation).

#![cfg_attr(not(test), no_std)]

mod font8x16;

use core::fmt;
use font8x16::{GLYPH_HEIGHT, GLYPH_WIDTH, glyph_rows};

/// Pixel format and geometry descriptor provided by the bootloader.
#[derive(Debug, Clone, Copy)]
pub struct FramebufferInfo {
    pub addr: usize,
    pub width: usize,
    pub height: usize,
    pub pitch: usize,
    pub bpp: u16,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EscState {
    Normal,
    Esc,
    Csi,
}

/// Linear GOP/UEFI framebuffer text console.
pub struct FramebufferConsole {
    info: FramebufferInfo,
    cols: usize,
    rows: usize,
    col: usize,
    row: usize,
    fg_pixel: u32,
    bg_pixel: u32,
    esc: EscState,
    csi_num: usize,
    csi_has_num: bool,
}

impl FramebufferConsole {
    /// Construct and clear a new console over `info` (returns `None` on unsupported geometry).
    pub fn new(info: FramebufferInfo) -> Option<Self> {
        if info.addr == 0
            || info.width < GLYPH_WIDTH
            || info.height < GLYPH_HEIGHT
            || !matches!(info.bpp, 24 | 32)
        {
            return None;
        }
        let cols = info.width / GLYPH_WIDTH;
        let rows = info.height / GLYPH_HEIGHT;
        let fg_pixel = pack_rgb(&info, 226, 232, 240); // slate-200
        let bg_pixel = pack_rgb(&info, 15, 23, 42); // slate-900

        let mut fb = Self {
            info,
            cols,
            rows,
            col: 0,
            row: 0,
            fg_pixel,
            bg_pixel,
            esc: EscState::Normal,
            csi_num: 0,
            csi_has_num: false,
        };
        fb.clear();
        Some(fb)
    }

    pub fn geometry(&self) -> (usize, usize, u16, usize, usize) {
        (
            self.info.width,
            self.info.height,
            self.info.bpp,
            self.cols,
            self.rows,
        )
    }

    /// Clear the screen to background color and reset cursor to `(0, 0)`.
    pub fn clear(&mut self) {
        self.fill_rect(0, 0, self.info.width, self.info.height, self.bg_pixel);
        self.col = 0;
        self.row = 0;
        self.esc = EscState::Normal;
    }

    fn draw_cursor(&mut self, visible: bool) {
        let color = if visible {
            self.fg_pixel
        } else {
            self.bg_pixel
        };
        let x = self.col * GLYPH_WIDTH;
        let y = self.row * GLYPH_HEIGHT + (GLYPH_HEIGHT - 2);
        self.fill_rect(x, y, GLYPH_WIDTH, 2, color);
    }

    /// Render a single byte (`\n`, `\r`, `\x08`, printable ASCII, or basic ANSI CSI).
    pub fn write_byte(&mut self, byte: u8) {
        match self.esc {
            EscState::Esc => {
                if byte == b'[' {
                    self.esc = EscState::Csi;
                    self.csi_num = 0;
                    self.csi_has_num = false;
                } else {
                    self.esc = EscState::Normal;
                }
                return;
            }
            EscState::Csi => {
                if byte.is_ascii_digit() {
                    self.csi_has_num = true;
                    self.csi_num = self
                        .csi_num
                        .saturating_mul(10)
                        .saturating_add((byte - b'0') as usize);
                    return;
                }
                if byte == b'?' || byte == b';' {
                    return;
                }
                self.draw_cursor(false);
                let count = if self.csi_has_num {
                    self.csi_num.max(1)
                } else {
                    1
                };
                match byte {
                    b'J' if self.csi_num == 2 => self.clear(),
                    b'H' => {
                        self.col = 0;
                        self.row = 0;
                    }
                    b'K' => {
                        let px_x = self.col * GLYPH_WIDTH;
                        let px_y = self.row * GLYPH_HEIGHT;
                        self.fill_rect(
                            px_x,
                            px_y,
                            self.info.width.saturating_sub(px_x),
                            GLYPH_HEIGHT,
                            self.bg_pixel,
                        );
                    }
                    b'C' => self.col = (self.col + count).min(self.cols.saturating_sub(1)),
                    b'D' => self.col = self.col.saturating_sub(count),
                    _ => {}
                }
                self.esc = EscState::Normal;
                if !(byte == b'J' && self.csi_num == 2) {
                    self.draw_cursor(true);
                }
                return;
            }
            EscState::Normal => {}
        }

        if byte == 0x1B {
            self.esc = EscState::Esc;
            return;
        }

        self.draw_cursor(false);
        match byte {
            b'\r' => self.col = 0,
            b'\n' => {
                self.col = 0;
                self.advance_row();
            }
            0x08 | 0x7f => {
                if self.col > 0 {
                    self.col -= 1;
                    self.draw_glyph(b' ', self.col, self.row);
                }
            }
            0x20..=0x7E => {
                self.draw_glyph(byte, self.col, self.row);
                self.col += 1;
                if self.col >= self.cols {
                    self.col = 0;
                    self.advance_row();
                }
            }
            _ => {}
        }
        self.draw_cursor(true);
    }

    fn advance_row(&mut self) {
        if self.row + 1 < self.rows {
            self.row += 1;
            return;
        }
        let scroll_px = GLYPH_HEIGHT;
        let active_h = self.rows * GLYPH_HEIGHT;
        let copy_bytes = (active_h - scroll_px) * self.info.pitch;
        let base = self.info.addr as *mut u8;
        // SAFETY: framebuffer span `active_h * pitch` is valid mapped video RAM.
        unsafe {
            core::ptr::copy(base.add(scroll_px * self.info.pitch), base, copy_bytes);
        }
        self.fill_rect(
            0,
            active_h - scroll_px,
            self.info.width,
            self.info.height - (active_h - scroll_px),
            self.bg_pixel,
        );
    }

    fn draw_glyph(&mut self, ch: u8, col: usize, row: usize) {
        let rows = glyph_rows(ch);
        let px_x = col * GLYPH_WIDTH;
        let px_y = row * GLYPH_HEIGHT;
        for (ry, &bits) in rows.iter().enumerate() {
            let y0 = px_y + ry * 2;
            for cx in 0..GLYPH_WIDTH {
                let on = (bits & (0x80 >> cx)) != 0;
                let color = if on { self.fg_pixel } else { self.bg_pixel };
                self.put_pixel(px_x + cx, y0, color);
                self.put_pixel(px_x + cx, y0 + 1, color);
            }
        }
    }

    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, pixel: u32) {
        for dy in 0..h {
            for dx in 0..w {
                self.put_pixel(x + dx, y + dy, pixel);
            }
        }
    }

    #[inline(always)]
    fn put_pixel(&mut self, x: usize, y: usize, pixel: u32) {
        if x >= self.info.width || y >= self.info.height {
            return;
        }
        let bytes_pp = (self.info.bpp / 8) as usize;
        let off = y * self.info.pitch + x * bytes_pp;
        let dst = (self.info.addr + off) as *mut u8;
        // SAFETY: `(x, y)` is strictly inside `width x height` of mapped framebuffer memory.
        unsafe {
            if bytes_pp == 4 {
                dst.cast::<u32>().write_volatile(pixel);
            } else {
                dst.write_volatile(pixel as u8);
                dst.add(1).write_volatile((pixel >> 8) as u8);
                dst.add(2).write_volatile((pixel >> 16) as u8);
            }
        }
    }
}

impl fmt::Write for FramebufferConsole {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            self.write_byte(b);
        }
        Ok(())
    }
}

fn pack_channel(val: u8, mask_size: u8, mask_shift: u8) -> u32 {
    if mask_size == 0 || mask_shift >= 32 {
        return 0;
    }
    let scaled = if mask_size >= 8 {
        val as u32
    } else {
        (val as u32) >> (8 - mask_size)
    };
    let mask = (1u32.checked_shl(mask_size as u32).unwrap_or(0)).wrapping_sub(1);
    (scaled & mask) << mask_shift
}

fn pack_rgb(info: &FramebufferInfo, r: u8, g: u8, b: u8) -> u32 {
    pack_channel(r, info.red_mask_size, info.red_mask_shift)
        | pack_channel(g, info.green_mask_size, info.green_mask_shift)
        | pack_channel(b, info.blue_mask_size, info.blue_mask_shift)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::fmt::Write;

    #[test]
    fn renders_characters_scrolls_and_clears_buffer() {
        let mut buf = vec![0u8; 64 * 32 * 4];
        let info = FramebufferInfo {
            addr: buf.as_mut_ptr() as usize,
            width: 64,
            height: 32,
            pitch: 64 * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        };
        let mut fb = FramebufferConsole::new(info).expect("valid framebuffer");
        writeln!(fb, "Hi").unwrap();
        writeln!(fb, "OK").unwrap();
        writeln!(fb, "Scroll").unwrap();
        assert_ne!(buf, vec![0u8; buf.len()]);
        fb.clear();
        let bg = pack_rgb(&info, 15, 23, 42).to_le_bytes();
        assert!(buf.as_chunks::<4>().0.iter().all(|px| *px == bg));
    }
}
