//! HAL-bounded i8042 PS/2 keyboard scancode decoder (`no_std`, zero heap allocation).

#![cfg_attr(not(test), no_std)]

use hal::io::PortIo;

const DATA_PORT: u16 = 0x60;
const STATUS_PORT: u16 = 0x64;
const CMD_PORT: u16 = 0x64;

const STATUS_OUT_FULL: u8 = 1 << 0;
const STATUS_IN_FULL: u8 = 1 << 1;
const STATUS_AUX_DATA: u8 = 1 << 5;

/// Decoded input sequence produced from a PS/2 key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySequence {
    Byte(u8),
    Bytes3([u8; 3]),
    Bytes4([u8; 4]),
}

impl KeySequence {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Byte(b) => core::slice::from_ref(b),
            Self::Bytes3(s) => s,
            Self::Bytes4(s) => s,
        }
    }
}

/// Set-1 PS/2 keyboard state machine with modifier tracking (`Shift`, `Ctrl`, `CapsLock`, `0xE0`).
pub struct Ps2Keyboard {
    shift_left: bool,
    shift_right: bool,
    ctrl: bool,
    caps_lock: bool,
    extended: bool,
}

impl Default for Ps2Keyboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Ps2Keyboard {
    pub const fn new() -> Self {
        Self {
            shift_left: false,
            shift_right: false,
            ctrl: false,
            caps_lock: false,
            extended: false,
        }
    }

    /// Enable first PS/2 port and keyboard IRQ1 generation via `PortIo`.
    pub fn init<P: PortIo>(&mut self, io: &P) {
        self.drain(io);
        wait_input_clear(io);
        io.write_u8(CMD_PORT, 0xAE); // Enable first PS/2 port
        wait_input_clear(io);
        io.write_u8(CMD_PORT, 0x20); // Read controller config byte
        let cfg = wait_read(io).unwrap_or(0x01);
        wait_input_clear(io);
        io.write_u8(CMD_PORT, 0x60); // Write controller config byte
        wait_input_clear(io);
        // Enable IRQ1 (bit 0) + Set-1 translation (bit 6) and ensure port clock enabled (clear bit 4).
        io.write_u8(DATA_PORT, (cfg | 0x41) & !0x10);
        self.drain(io);
    }

    /// Read one pending keyboard byte if present in the controller output buffer (ignores mouse/AUX bytes).
    pub fn poll_scancode<P: PortIo>(&mut self, io: &P) -> Option<KeySequence> {
        let status = io.read_u8(STATUS_PORT);
        if (status & STATUS_OUT_FULL) == 0 {
            return None;
        }
        let code = io.read_u8(DATA_PORT);
        if (status & STATUS_AUX_DATA) != 0 {
            return None;
        }
        self.feed_scancode(code)
    }

    fn drain<P: PortIo>(&self, io: &P) {
        for _ in 0..32 {
            let status = io.read_u8(STATUS_PORT);
            if (status & STATUS_OUT_FULL) == 0 {
                break;
            }
            let _ = io.read_u8(DATA_PORT);
        }
    }

    /// Feed a raw Set-1 scancode byte and return a decoded key sequence if printable/control.
    pub fn feed_scancode(&mut self, code: u8) -> Option<KeySequence> {
        if code == 0xE0 {
            self.extended = true;
            return None;
        }
        if code == 0xE1 {
            return None;
        }

        let released = (code & 0x80) != 0;
        let sc = code & 0x7F;

        if self.extended {
            self.extended = false;
            return self.handle_extended(sc, released);
        }

        match sc {
            0x2A => {
                self.shift_left = !released;
                return None;
            }
            0x36 => {
                self.shift_right = !released;
                return None;
            }
            0x1D => {
                self.ctrl = !released;
                return None;
            }
            0x3A if !released => {
                self.caps_lock = !self.caps_lock;
                return None;
            }
            _ => {}
        }

        if released {
            return None;
        }

        let shift = self.shift_left || self.shift_right;
        let ch = match sc {
            0x01 => 0x1B, // Esc
            0x02..=0x0D => {
                let normal = b"1234567890-=";
                let shifted = b"!@#$%^&*()_+";
                let table = if shift { shifted } else { normal };
                table[(sc - 0x02) as usize]
            }
            0x0E => 0x08, // Backspace
            0x0F => b'\t',
            0x10..=0x1B => {
                let normal = b"qwertyuiop[]";
                let shifted = b"QWERTYUIOP{}";
                self.letter_or_symbol(normal[(sc - 0x10) as usize], shifted[(sc - 0x10) as usize])
            }
            0x1C => b'\n', // Enter
            0x1E..=0x28 => {
                let normal = b"asdfghjkl;'";
                let shifted = b"ASDFGHJKL:\"";
                self.letter_or_symbol(normal[(sc - 0x1E) as usize], shifted[(sc - 0x1E) as usize])
            }
            0x29 => {
                if shift {
                    b'~'
                } else {
                    b'`'
                }
            }
            0x2B => {
                if shift {
                    b'|'
                } else {
                    b'\\'
                }
            }
            0x2C..=0x35 => {
                let normal = b"zxcvbnm,./";
                let shifted = b"ZXCVBNM<>?";
                self.letter_or_symbol(normal[(sc - 0x2C) as usize], shifted[(sc - 0x2C) as usize])
            }
            0x39 => b' ',
            _ => return None,
        };

        if self.ctrl && ch.is_ascii_alphabetic() {
            return Some(KeySequence::Byte((ch.to_ascii_lowercase() - b'a') + 1));
        }
        Some(KeySequence::Byte(ch))
    }

    fn handle_extended(&mut self, sc: u8, released: bool) -> Option<KeySequence> {
        if sc == 0x1D {
            self.ctrl = !released;
            return None;
        }
        if released {
            return None;
        }
        match sc {
            0x48 => Some(KeySequence::Bytes3(*b"\x1b[A")),  // Up
            0x50 => Some(KeySequence::Bytes3(*b"\x1b[B")),  // Down
            0x4D => Some(KeySequence::Bytes3(*b"\x1b[C")),  // Right
            0x4B => Some(KeySequence::Bytes3(*b"\x1b[D")),  // Left
            0x47 => Some(KeySequence::Bytes3(*b"\x1b[H")),  // Home
            0x4F => Some(KeySequence::Bytes3(*b"\x1b[F")),  // End
            0x53 => Some(KeySequence::Bytes4(*b"\x1b[3~")), // Delete
            0x1C => Some(KeySequence::Byte(b'\n')),         // Numpad Enter
            0x35 => Some(KeySequence::Byte(b'/')),          // Numpad /
            _ => None,
        }
    }

    fn letter_or_symbol(&self, base: u8, shifted: u8) -> u8 {
        let shift = self.shift_left || self.shift_right;
        if base.is_ascii_alphabetic() {
            if shift ^ self.caps_lock {
                shifted
            } else {
                base
            }
        } else if shift {
            shifted
        } else {
            base
        }
    }
}

fn wait_input_clear<P: PortIo>(io: &P) {
    for _ in 0..10_000 {
        if (io.read_u8(STATUS_PORT) & STATUS_IN_FULL) == 0 {
            break;
        }
    }
}

fn wait_read<P: PortIo>(io: &P) -> Option<u8> {
    for _ in 0..10_000 {
        if (io.read_u8(STATUS_PORT) & STATUS_OUT_FULL) != 0 {
            return Some(io.read_u8(DATA_PORT));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_printable_shift_caps_ctrl_and_arrows() {
        let mut kb = Ps2Keyboard::new();
        assert_eq!(kb.feed_scancode(0x1E), Some(KeySequence::Byte(b'a')));
        assert_eq!(kb.feed_scancode(0x2A), None); // LShift down
        assert_eq!(kb.feed_scancode(0x1E), Some(KeySequence::Byte(b'A')));
        assert_eq!(kb.feed_scancode(0x2B), Some(KeySequence::Byte(b'|')));
        assert_eq!(kb.feed_scancode(0xAA), None); // LShift up
        assert_eq!(kb.feed_scancode(0x3A), None); // CapsLock toggle
        assert_eq!(kb.feed_scancode(0x1E), Some(KeySequence::Byte(b'A')));
        assert_eq!(kb.feed_scancode(0x1D), None); // Ctrl down
        assert_eq!(kb.feed_scancode(0x2E), Some(KeySequence::Byte(3))); // Ctrl+C
        assert_eq!(kb.feed_scancode(0x9D), None); // Ctrl up
        assert_eq!(kb.feed_scancode(0xE0), None);
        assert_eq!(
            kb.feed_scancode(0x48),
            Some(KeySequence::Bytes3(*b"\x1b[A"))
        );
    }
}
