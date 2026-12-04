//! Legacy 8259 Programmable Interrupt Controller (PIC) remapped to vectors `32..=47`.

use crate::cpu::{inb, outb};

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;

const ICW1_INIT: u8 = 0x11;
const ICW4_8086: u8 = 0x01;
const PIC_EOI: u8 = 0x20;

/// Base IDT vector for Master PIC (IRQs 0..=7).
pub const PIC1_OFFSET: u8 = 32;
/// Base IDT vector for Slave PIC (IRQs 8..=15).
pub const PIC2_OFFSET: u8 = 40;

#[inline]
unsafe fn io_wait() {
    unsafe {
        outb(0x80, 0);
    }
}

/// Remap both 8259 PICs to vectors `32..=47` and unmask only IRQ0 (PIT timer).
pub fn init() {
    unsafe {
        outb(PIC1_CMD, ICW1_INIT);
        io_wait();
        outb(PIC2_CMD, ICW1_INIT);
        io_wait();

        outb(PIC1_DATA, PIC1_OFFSET);
        io_wait();
        outb(PIC2_DATA, PIC2_OFFSET);
        io_wait();

        outb(PIC1_DATA, 4); // Slave PIC at IRQ2
        io_wait();
        outb(PIC2_DATA, 2); // Cascade identity
        io_wait();

        outb(PIC1_DATA, ICW4_8086);
        io_wait();
        outb(PIC2_DATA, ICW4_8086);
        io_wait();

        // Mask all IRQs except IRQ0 (PIT channel 0).
        outb(PIC1_DATA, 0xFE);
        outb(PIC2_DATA, 0xFF);
        let _ = inb(PIC1_DATA);
    }
}

/// Send End-Of-Interrupt for hardware `irq` (`0..=15`).
#[inline]
pub fn send_eoi(irq: u8) {
    unsafe {
        if irq >= 8 {
            outb(PIC2_CMD, PIC_EOI);
        }
        outb(PIC1_CMD, PIC_EOI);
    }
}

/// Mask all legacy 8259 PIC IRQs when handing off interrupt delivery to LAPIC + IOAPIC.
pub fn disable() {
    unsafe {
        outb(PIC1_DATA, 0xFF);
        outb(PIC2_DATA, 0xFF);
    }
}
