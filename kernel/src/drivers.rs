//! Kernel device enumeration and hardware driver wiring (`pci`, `virtio_blk`).

use hal::block::{BlockDevice, SECTOR_SIZE};
use hal::mem::{HhdmOffset, HhdmPhysMemory};
use pci::PciDeviceInfo;
use virtio_blk::VirtioBlk;

use crate::kprintln;
use crate::runtime::{self, IrqLock};

#[cfg(target_arch = "x86_64")]
use arch_x86_64::pci::{X86PciConfigIo, X86PortIo};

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

#[cfg(target_arch = "x86_64")]
static BLK_DEV: IrqLock<Option<VirtioBlk<X86PortIo, HhdmPhysMemory>>> = IrqLock::new(None);

/// Enumerate PCI devices and initialize supported hardware drivers.
pub fn init(hhdm: Option<HhdmOffset>) {
    #[cfg(target_arch = "x86_64")]
    {
        let mut reg = PciRegistry::empty();
        reg.count = pci::enumerate(&X86PciConfigIo, &mut reg.devices);
        kprintln!("[pci]  discovered {} PCI device(s)", reg.count);

        if let Some(hhdm_off) = hhdm {
            for dev in reg.devices[..reg.count].iter().flatten() {
                let is_virtio_blk =
                    dev.vendor_id == 0x1AF4 && (dev.device_id == 0x1001 || dev.device_id == 0x1042);
                if is_virtio_blk && (dev.bars[0] & 0x1) == 1 {
                    init_virtio_blk(*dev, hhdm_off);
                    break;
                }
            }
        }

        PCI_REG.with(|slot| *slot = reg);
    }
}

#[cfg(target_arch = "x86_64")]
fn init_virtio_blk(dev: PciDeviceInfo, hhdm: HhdmOffset) {
    pci::enable_bus_master_and_io(&X86PciConfigIo, dev.addr);
    let io_base = (dev.bars[0] & !0x3) as u16;
    let qsize = VirtioBlk::<X86PortIo, HhdmPhysMemory>::probe_queue_size(&X86PortIo, io_base);
    if qsize < 4 {
        kprintln!("[blk]  virtio-blk unsupported queue_size={qsize}");
        return;
    }
    let pages = VirtioBlk::<X86PortIo, HhdmPhysMemory>::queue_pages_for(qsize);
    let dma = runtime::with_memory(|mem| {
        let q_base = mem.frames.alloc_contiguous_frames(pages).ok()?;
        let Ok(req_frame) = mem.frames.alloc_frame() else {
            return None;
        };
        let Ok(data_frame) = mem.frames.alloc_frame() else {
            let _ = mem.frames.dealloc_frame(req_frame);
            return None;
        };
        Some((q_base, req_frame, data_frame))
    })
    .flatten();

    let Some((q_base, req_frame, data_frame)) = dma else {
        kprintln!("[err]  failed to allocate VirtIO DMA frames");
        return;
    };

    match VirtioBlk::init(
        X86PortIo,
        HhdmPhysMemory(hhdm),
        io_base,
        q_base,
        req_frame,
        data_frame,
    ) {
        Ok(blk) => {
            let sectors = blk.sector_count();
            kprintln!(
                "[blk]  virtio-blk ready io={:#x} qsize={qsize} capacity={} KiB ({sectors} sectors, ro={})",
                io_base,
                (sectors * SECTOR_SIZE as u64) / 1024,
                blk.is_read_only()
            );
            BLK_DEV.with(|slot| *slot = Some(blk));
        }
        Err(err) => {
            kprintln!("[err]  virtio-blk init failed: {err:?}");
        }
    }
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
                "  {:02x}:{:02x}.{}  {:04x}:{:04x}  {:<18} bar0={:#010x}",
                dev.addr.bus,
                dev.addr.dev,
                dev.addr.func,
                dev.vendor_id,
                dev.device_id,
                dev.class_name(),
                dev.bars[0]
            );
        }
    });
}

/// Run a synchronous closure against the active block device, if available.
pub fn with_block_device<R>(f: impl FnOnce(&mut dyn BlockDevice) -> R) -> Option<R> {
    #[cfg(target_arch = "x86_64")]
    {
        BLK_DEV.with(|slot| slot.as_mut().map(|blk| f(blk)))
    }
}

/// Exercise `virtio_blk` non-destructively by saving, testing, and restoring the tail sector.
pub fn run_blktest() {
    #[cfg(target_arch = "x86_64")]
    {
        let res = BLK_DEV.with(|slot| {
            let Some(blk) = slot.as_mut() else {
                return Err("no VirtIO block device initialized");
            };
            let sectors = blk.sector_count();
            if sectors < 2 {
                return Err("disk has fewer than 2 sectors");
            }

            let mut sec0 = [0u8; SECTOR_SIZE];
            blk.read_sector(0, &mut sec0)
                .map_err(|_| "read LBA 0 failed")?;

            let test_lba = sectors - 1;
            let mut saved_tail = [0u8; SECTOR_SIZE];
            blk.read_sector(test_lba, &mut saved_tail)
                .map_err(|_| "read tail sector failed")?;

            let mut tx = [0u8; SECTOR_SIZE];
            let pattern = b"ARKON-VIRTIO-BLK-TEST";
            tx[..pattern.len()].copy_from_slice(pattern);
            blk.write_sector(test_lba, &tx)
                .map_err(|_| "write tail sector failed")?;

            let mut rx = [0u8; SECTOR_SIZE];
            blk.read_sector(test_lba, &mut rx)
                .map_err(|_| "verify tail sector failed")?;
            let match_ok = rx == tx;

            // Restore original sector contents cleanly.
            let _ = blk.write_sector(test_lba, &saved_tail);

            Ok((sectors, sec0[0], match_ok))
        });

        match res {
            Ok((sectors, lba0_byte0, match_ok)) => {
                kprintln!(
                    "[blk]  blktest ok: sectors={sectors} lba0[0]={lba0_byte0:#04x} rw_verify={match_ok}"
                );
            }
            Err(msg) => kprintln!("[err]  blktest: {msg}"),
        }
    }
}
