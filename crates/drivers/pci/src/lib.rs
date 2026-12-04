//! Architecture-independent PCI configuration space enumerator.

#![cfg_attr(not(test), no_std)]

use hal::io::PciConfigIo;

/// Bus/device/function coordinates on the PCI hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciAddress {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
}

/// Decoded standard Type-0/1 PCI device descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciDeviceInfo {
    pub addr: PciAddress,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub revision: u8,
    pub header_type: u8,
    pub bars: [u32; 6],
    pub irq_line: u8,
    pub irq_pin: u8,
}

impl PciDeviceInfo {
    /// Human-readable class label for telemetry and diagnostics.
    pub const fn class_name(&self) -> &'static str {
        if self.vendor_id == 0x1AF4 && (self.device_id == 0x1001 || self.device_id == 0x1042) {
            return "VirtIO Block";
        }
        match (self.class_code, self.subclass) {
            (0x01, 0x06) => "SATA/AHCI",
            (0x01, 0x08) => "NVMe Storage",
            (0x01, _) => "Mass Storage",
            (0x02, _) => "Network",
            (0x03, _) => "Display/VGA",
            (0x06, 0x00) => "Host Bridge",
            (0x06, 0x01) => "ISA/LPC Bridge",
            (0x06, 0x04) => "PCI-to-PCI Bridge",
            (0x06, _) => "Bridge",
            (0x0C, 0x03) => "USB Controller",
            _ => "PCI Device",
        }
    }
}

/// Probe `pci` across all buses/devices/functions into `out`, returning discovered count.
pub fn enumerate<P: PciConfigIo>(pci: &P, out: &mut [Option<PciDeviceInfo>]) -> usize {
    let mut count = 0usize;
    for bus in 0..=u8::MAX {
        for dev in 0..32u8 {
            let Some(fn0) = probe_function(pci, bus, dev, 0) else {
                continue;
            };
            let multi_fn = (fn0.header_type & 0x80) != 0;
            if count < out.len() {
                out[count] = Some(fn0);
                count += 1;
            }
            if multi_fn {
                for func in 1..8u8 {
                    if let Some(info) = probe_function(pci, bus, dev, func)
                        && count < out.len()
                    {
                        out[count] = Some(info);
                        count += 1;
                    }
                }
            }
        }
    }
    count
}

/// Enable I/O space (`bit 0`), memory space (`bit 1`), bus mastering (`bit 2`), and INTx (`!bit 10`) on `addr`.
pub fn enable_bus_master_and_io<P: PciConfigIo>(pci: &P, addr: PciAddress) {
    let cmd_status = pci.read_u32(addr.bus, addr.dev, addr.func, 0x04);
    let updated = (cmd_status | 0x07) & !(1 << 10);
    if updated != cmd_status {
        pci.write_u32(addr.bus, addr.dev, addr.func, 0x04, updated);
    }
}

fn probe_function<P: PciConfigIo>(pci: &P, bus: u8, dev: u8, func: u8) -> Option<PciDeviceInfo> {
    let id = pci.read_u32(bus, dev, func, 0x00);
    let vendor_id = (id & 0xFFFF) as u16;
    if vendor_id == 0xFFFF {
        return None;
    }
    let device_id = ((id >> 16) & 0xFFFF) as u16;
    let class_word = pci.read_u32(bus, dev, func, 0x08);
    let hdr_word = pci.read_u32(bus, dev, func, 0x0C);
    let header_type = ((hdr_word >> 16) & 0xFF) as u8;
    let intr_word = pci.read_u32(bus, dev, func, 0x3C);

    let mut bars = [0u32; 6];
    if (header_type & 0x7F) == 0 {
        for (i, slot) in bars.iter_mut().enumerate() {
            *slot = pci.read_u32(bus, dev, func, 0x10 + (i as u8) * 4);
        }
    }

    Some(PciDeviceInfo {
        addr: PciAddress { bus, dev, func },
        vendor_id,
        device_id,
        class_code: ((class_word >> 24) & 0xFF) as u8,
        subclass: ((class_word >> 16) & 0xFF) as u8,
        prog_if: ((class_word >> 8) & 0xFF) as u8,
        revision: (class_word & 0xFF) as u8,
        header_type,
        bars,
        irq_line: (intr_word & 0xFF) as u8,
        irq_pin: ((intr_word >> 8) & 0xFF) as u8,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    struct MockPci(RefCell<BTreeMap<(u8, u8, u8, u8), u32>>);

    impl MockPci {
        fn set(&self, b: u8, d: u8, f: u8, off: u8, val: u32) {
            self.0.borrow_mut().insert((b, d, f, off), val);
        }
    }

    impl PciConfigIo for MockPci {
        fn read_u32(&self, bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
            *self
                .0
                .borrow()
                .get(&(bus, dev, func, offset))
                .unwrap_or(&0xFFFF_FFFF)
        }

        fn write_u32(&self, bus: u8, dev: u8, func: u8, offset: u8, val: u32) {
            self.0.borrow_mut().insert((bus, dev, func, offset), val);
        }
    }

    #[test]
    fn enumerates_and_enables_virtio_pci_device() {
        let pci = MockPci(RefCell::new(BTreeMap::new()));
        pci.set(0, 3, 0, 0x00, 0x1001_1AF4);
        pci.set(0, 3, 0, 0x08, 0x0100_0000);
        pci.set(0, 3, 0, 0x0C, 0x0000_0000);
        pci.set(0, 3, 0, 0x10, 0x0000_C001);
        pci.set(0, 3, 0, 0x04, 0x0010_0000);

        let mut list = [None; 8];
        let n = enumerate(&pci, &mut list);
        assert_eq!(n, 1);
        let dev = list[0].unwrap();
        assert_eq!(dev.vendor_id, 0x1AF4);
        assert_eq!(dev.device_id, 0x1001);
        assert_eq!(dev.bars[0], 0x0000_C001);
        assert_eq!(dev.class_name(), "VirtIO Block");

        enable_bus_master_and_io(&pci, dev.addr);
        assert_eq!(pci.read_u32(0, 3, 0, 0x04) & 0x07, 0x07);
    }
}
