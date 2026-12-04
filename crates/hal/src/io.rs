//! Architecture-neutral device I/O and PCI configuration space traits.

/// Generic 8/16/32-bit programmed I/O port interface implemented per architecture.
pub trait PortIo {
    fn read_u8(&self, port: u16) -> u8;
    fn read_u16(&self, port: u16) -> u16;
    fn read_u32(&self, port: u16) -> u32;
    fn write_u8(&self, port: u16, val: u8);
    fn write_u16(&self, port: u16, val: u16);
    fn write_u32(&self, port: u16, val: u32);
}

/// Architecture-neutral PCI Type-1 / ECAM configuration space access.
pub trait PciConfigIo {
    /// Read an aligned 32-bit configuration dword (`offset` aligned to 4 bytes).
    fn read_u32(&self, bus: u8, dev: u8, func: u8, offset: u8) -> u32;

    /// Write an aligned 32-bit configuration dword (`offset` aligned to 4 bytes).
    fn write_u32(&self, bus: u8, dev: u8, func: u8, offset: u8, val: u32);
}
