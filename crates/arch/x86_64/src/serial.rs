//! NS16550A COM1 (`0x3F8`) early serial driver.

use core::fmt::{self, Write};
use hal::EarlyConsole;

use crate::cpu::{inb, outb};

/// COM1 serial port console.
pub struct Com1;

impl Com1 {
    const BASE: u16 = 0x3F8;

    /// Construct an uninitialized COM1 handle.
    pub const fn new() -> Self {
        Self
    }
}

impl Default for Com1 {
    fn default() -> Self {
        Self::new()
    }
}

impl EarlyConsole for Com1 {
    fn init(&mut self) {
        unsafe {
            outb(Self::BASE + 1, 0x00); // Disable interrupts
            outb(Self::BASE + 3, 0x80); // Enable DLAB
            outb(Self::BASE, 0x03); // 38400 baud divisor low
            outb(Self::BASE + 1, 0x00); // divisor high
            outb(Self::BASE + 3, 0x03); // 8N1
            outb(Self::BASE + 2, 0xC7); // Enable FIFO
            outb(Self::BASE + 4, 0x0B); // IRQs enabled, RTS/DSR set
            outb(Self::BASE + 1, 0x01); // Enable Received Data Available interrupt (IRQ4)
        }
    }

    fn write_byte(&mut self, byte: u8) {
        unsafe {
            while (inb(Self::BASE + 5) & 0x20) == 0 {}
            outb(Self::BASE, byte);
        }
    }

    fn try_read_byte(&mut self) -> Option<u8> {
        unsafe {
            if (inb(Self::BASE + 5) & 0x01) != 0 {
                Some(inb(Self::BASE))
            } else {
                None
            }
        }
    }
}

impl Write for Com1 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
        Ok(())
    }
}
