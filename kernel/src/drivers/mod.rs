//! Kernel device enumeration, IOAPIC IRQ routing, PS/2 keyboard, VirtIO-Blk, and VirtIO-Net.

mod blk;
mod net;

use core::sync::atomic::{AtomicU64, Ordering};

use hal::Platform;
use hal::mem::HhdmOffset;
use pci::PciDeviceInfo;
use ps2::Ps2Keyboard;

use crate::{CurrentPlatform, kprintln, runtime};
use runtime::IrqLock;

#[cfg(target_arch = "x86_64")]
use arch_x86_64::pci::{X86PciConfigIo, X86PortIo};

pub use blk::{blk_read_sectors, blk_write_sectors, block_sector_count, irq_count, run_blktest};
pub use net::{net_info, net_irq_count, net_recv_frame, net_send_frame};

const MAX_PCI_DEVICES: usize = 32;

struct PciRegistry {
    devices: [Option<PciDeviceInfo>; MAX_PCI_DEVICES],
    count: usize,
}

impl PciRegistry {
    const fn empty() -> Self {
        Self {
            devices: [None; MAX_PCI_DEVICES],
            count: 0,
        }
    }
}

static PCI_REG: IrqLock<PciRegistry> = IrqLock::new(PciRegistry::empty());
static PS2_IRQS: AtomicU64 = AtomicU64::new(0);

#[cfg(target_arch = "x86_64")]
static PS2_KBD: IrqLock<Ps2Keyboard> = IrqLock::new(Ps2Keyboard::new());

fn ps2_irq_handler(_gsi: u8) {
    #[cfg(target_arch = "x86_64")]
    {
        let mut out = [0u8; 32];
        let mut len = 0usize;
        PS2_KBD.with(|kbd| {
            for _ in 0..16 {
                let Some(seq) = kbd.poll_scancode(&X86PortIo) else {
                    break;
                };
                let slice = seq.as_slice();
                if len + slice.len() <= out.len() {
                    out[len..len + slice.len()].copy_from_slice(slice);
                    len += slice.len();
                }
            }
        });
        PS2_IRQS.fetch_add(1, Ordering::Relaxed);
        if len > 0 {
            runtime::push_input_bytes(&out[..len]);
        }
    }
}

fn com1_irq_handler(_gsi: u8) {
    runtime::drain_serial_input();
}

/// Enumerate PCI devices and initialize supported block, network, and input hardware.
pub fn init(hhdm: Option<HhdmOffset>) {
    #[cfg(target_arch = "x86_64")]
    {
        let mut reg = PciRegistry::empty();
        reg.count = pci::enumerate(&X86PciConfigIo, &mut reg.devices);
        kprintln!("[pci]  discovered {} PCI device(s)", reg.count);

        if let Some(hhdm_off) = hhdm {
            let mut blk_done = false;
            let mut net_done = false;
            for dev in reg.devices[..reg.count].iter().flatten() {
                if (dev.bars[0] & 0x1) != 1 || dev.vendor_id != 0x1AF4 {
                    continue;
                }
                if !blk_done && (dev.device_id == 0x1001 || dev.device_id == 0x1042) {
                    blk::init_virtio_blk(*dev, hhdm_off);
                    blk_done = true;
                } else if !net_done && (dev.device_id == 0x1000 || dev.device_id == 0x1041) {
                    net::init_virtio_net(*dev, hhdm_off);
                    net_done = true;
                }
            }
        }

        PCI_REG.with(|slot| *slot = reg);
        PS2_KBD.with(|kbd| kbd.init(&X86PortIo));
        CurrentPlatform::register_irq_handler(1, ps2_irq_handler);
        CurrentPlatform::unmask_irq(1);
        CurrentPlatform::register_irq_handler(4, com1_irq_handler);
        CurrentPlatform::unmask_irq(4);
    }
}

pub fn ps2_irq_count() -> u64 {
    PS2_IRQS.load(Ordering::Relaxed)
}

/// Print all discovered PCI devices to the console.
pub fn list_pci() {
    PCI_REG.with(|reg| {
        if reg.count == 0 {
            kprintln!("[pci] no PCI devices found");
            return;
        }
        for dev in reg.devices[..reg.count].iter().flatten() {
            kprintln!(
                "  {:02x}:{:02x}.{}  {:04x}:{:04x}  {:<18} bar0={:#010x} irq={} pin={}",
                dev.addr.bus,
                dev.addr.dev,
                dev.addr.func,
                dev.vendor_id,
                dev.device_id,
                dev.class_name(),
                dev.bars[0],
                dev.irq_line,
                dev.irq_pin
            );
        }
    });
}
