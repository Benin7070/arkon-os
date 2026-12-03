//! 8254 Programmable Interval Timer (PIT) Channel 0 periodic tick generator.

use crate::cpu::outb;

const PIT_HZ: u32 = 1_193_182;
const PIT_CH0_DATA: u16 = 0x40;
const PIT_CMD: u16 = 0x43;

/// Configure PIT Channel 0 in Mode 3 (square wave) at approximately `hz` ticks/sec.
pub fn init(hz: u32) {
    let clamped_hz = hz.max(19); // 1193182 / 65535 ~= 18.2 Hz minimum
    let divisor = (PIT_HZ / clamped_hz).clamp(1, u16::MAX as u32) as u16;

    unsafe {
        // Channel 0, access lobyte/hibyte, Mode 3 (square wave), binary.
        outb(PIT_CMD, 0x36);
        outb(PIT_CH0_DATA, (divisor & 0xFF) as u8);
        outb(PIT_CH0_DATA, (divisor >> 8) as u8);
    }
}
