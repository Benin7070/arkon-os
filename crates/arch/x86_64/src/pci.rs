//! `x86_64` port I/O and PCI Configuration Mechanism #1 (`0xCF8` / `0xCFC`).

use hal::io::{PciConfigIo, PortIo};

use crate::cpu::{inb, inl, inw, outb, outl, outw};

const PCI_CONFIG_ADDR: u16 = 0x0CF8;
const PCI_CONFIG_DATA: u16 = 0x0CFC;

/// Zero-sized `x86_64` programmed port I/O adapter.
#[derive(Debug, Clone, Copy, Default)]
pub struct X86PortIo;

impl PortIo for X86PortIo {
    fn read_u8(&self, port: u16) -> u8 {
        // SAFETY: kernel holds CPL=0 I/O privileges for validated driver ports.
        unsafe { inb(port) }
    }

    fn read_u16(&self, port: u16) -> u16 {
        // SAFETY: kernel holds CPL=0 I/O privileges for validated driver ports.
        unsafe { inw(port) }
    }

    fn read_u32(&self, port: u16) -> u32 {
        // SAFETY: kernel holds CPL=0 I/O privileges for validated driver ports.
        unsafe { inl(port) }
    }

    fn write_u8(&self, port: u16, val: u8) {
        // SAFETY: kernel holds CPL=0 I/O privileges for validated driver ports.
        unsafe { outb(port, val) };
    }

    fn write_u16(&self, port: u16, val: u16) {
        // SAFETY: kernel holds CPL=0 I/O privileges for validated driver ports.
        unsafe { outw(port, val) };
    }

    fn write_u32(&self, port: u16, val: u32) {
        // SAFETY: kernel holds CPL=0 I/O privileges for validated driver ports.
        unsafe { outl(port, val) };
    }
}

/// Zero-sized `x86_64` legacy PCI Type-1 configuration space accessor.
#[derive(Debug, Clone, Copy, Default)]
pub struct X86PciConfigIo;

const fn pci_address_word(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    0x8000_0000
        | ((bus as u32) << 16)
        | (((dev as u32) & 0x1f) << 11)
        | (((func as u32) & 0x07) << 8)
        | ((offset as u32) & 0xfc)
}

impl PciConfigIo for X86PciConfigIo {
    fn read_u32(&self, bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
        let addr = pci_address_word(bus, dev, func, offset);
        // SAFETY: `0x0CF8`/`0x0CFC` are standard PC PCI Type-1 config ports.
        unsafe {
            outl(PCI_CONFIG_ADDR, addr);
            inl(PCI_CONFIG_DATA)
        }
    }

    fn write_u32(&self, bus: u8, dev: u8, func: u8, offset: u8, val: u32) {
        let addr = pci_address_word(bus, dev, func, offset);
        // SAFETY: `0x0CF8`/`0x0CFC` are standard PC PCI Type-1 config ports.
        unsafe {
            outl(PCI_CONFIG_ADDR, addr);
            outl(PCI_CONFIG_DATA, val);
        }
    }
}
