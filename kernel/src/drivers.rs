//! Kernel device enumeration, IOAPIC IRQ routing, and IRQ-driven VirtIO-Blk I/O.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use hal::Platform;
use hal::block::{BlockDevice, BlockError, SECTOR_SIZE};
use hal::mem::{HhdmOffset, HhdmPhysMemory};
use hal::task::ThreadId;
use pci::PciDeviceInfo;
use ps2::Ps2Keyboard;
use virtio_blk::{MAX_DMA_SECTORS, VIRTIO_BLK_T_IN, VIRTIO_BLK_T_OUT, VirtioBlk};

use crate::{CurrentPlatform, kprintln, runtime};
use runtime::IrqLock;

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
static BLK_BUSY: AtomicBool = AtomicBool::new(false);
static BLK_WAITER: IrqLock<Option<ThreadId>> = IrqLock::new(None);
static BLK_IRQS: AtomicU64 = AtomicU64::new(0);
static PS2_IRQS: AtomicU64 = AtomicU64::new(0);

#[cfg(target_arch = "x86_64")]
static BLK_DEV: IrqLock<Option<VirtioBlk<X86PortIo, HhdmPhysMemory>>> = IrqLock::new(None);
#[cfg(target_arch = "x86_64")]
static PS2_KBD: IrqLock<Ps2Keyboard> = IrqLock::new(Ps2Keyboard::new());

fn virtio_blk_irq_handler(_gsi: u8) {
    #[cfg(target_arch = "x86_64")]
    {
        let fired = BLK_DEV.with(|slot| slot.as_ref().is_some_and(VirtioBlk::ack_interrupt));
        if fired {
            BLK_IRQS.fetch_add(1, Ordering::Relaxed);
            if let Some(tid) = BLK_WAITER.with(|w| w.take()) {
                runtime::wake_thread_and_nudge(tid);
            }
        }
    }
}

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
        PS2_KBD.with(|kbd| kbd.init(&X86PortIo));
        CurrentPlatform::register_irq_handler(1, ps2_irq_handler);
        CurrentPlatform::unmask_irq(1);
        CurrentPlatform::register_irq_handler(4, com1_irq_handler);
        CurrentPlatform::unmask_irq(4);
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
            let pin_gsi =
                arch_x86_64::X86_64::route_pci_irq(dev.addr.dev, dev.irq_pin, dev.irq_line);
            CurrentPlatform::register_irq_handler(pin_gsi, virtio_blk_irq_handler);
            if dev.irq_line < 16 {
                CurrentPlatform::register_irq_handler(dev.irq_line, virtio_blk_irq_handler);
            }
            kprintln!(
                "[blk]  virtio-blk ready io={:#x} gsi={pin_gsi} (line={}) qsize={qsize} capacity={} KiB ({sectors} sectors, ro={})",
                io_base,
                dev.irq_line,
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

pub fn irq_count() -> u64 {
    BLK_IRQS.load(Ordering::Relaxed)
}

pub fn ps2_irq_count() -> u64 {
    PS2_IRQS.load(Ordering::Relaxed)
}

pub fn block_sector_count() -> Option<u64> {
    #[cfg(target_arch = "x86_64")]
    {
        BLK_DEV.with(|slot| slot.as_ref().map(BlockDevice::sector_count))
    }
}

pub fn blk_read_sectors(start_lba: u64, dst: &mut [u8]) -> Result<(), BlockError> {
    blk_transfer(VIRTIO_BLK_T_IN, start_lba, None, Some(dst))
}

pub fn blk_write_sectors(start_lba: u64, src: &[u8]) -> Result<(), BlockError> {
    blk_transfer(VIRTIO_BLK_T_OUT, start_lba, Some(src), None)
}

fn blk_transfer(
    req_type: u32,
    start_lba: u64,
    src: Option<&[u8]>,
    mut dst: Option<&mut [u8]>,
) -> Result<(), BlockError> {
    #[cfg(target_arch = "x86_64")]
    {
        let total_bytes = src
            .map(|s| s.len())
            .or_else(|| dst.as_ref().map(|d| d.len()))
            .unwrap_or(0);
        if total_bytes == 0 || !total_bytes.is_multiple_of(SECTOR_SIZE) {
            return Err(BlockError::IoError);
        }

        while BLK_BUSY
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            if CurrentPlatform::interrupts_enabled() {
                CurrentPlatform::yield_now();
            } else {
                CurrentPlatform::cpu_relax();
            }
        }

        let res = execute_irq_batched(req_type, start_lba, src, &mut dst, total_bytes);
        BLK_BUSY.store(false, Ordering::Release);
        res
    }
}

#[cfg(target_arch = "x86_64")]
fn execute_irq_batched(
    req_type: u32,
    start_lba: u64,
    src: Option<&[u8]>,
    dst: &mut Option<&mut [u8]>,
    total_bytes: usize,
) -> Result<(), BlockError> {
    let max_chunk = MAX_DMA_SECTORS * SECTOR_SIZE;
    let mut off = 0usize;
    while off < total_bytes {
        let chunk = (total_bytes - off).min(max_chunk);
        let lba = start_lba + (off / SECTOR_SIZE) as u64;
        let data_slice = src.map(|s| &s[off..off + chunk]);

        BLK_DEV.with(|slot| {
            let Some(blk) = slot.as_mut() else {
                return Err(BlockError::NotReady);
            };
            blk.submit_batch(req_type, lba, data_slice, chunk)
        })?;

        // Wait on hardware IRQ wakeup (`WaitReason::Io`) while interrupts are armed.
        let mut spins = 0usize;
        loop {
            if CurrentPlatform::interrupts_enabled() {
                let tid = runtime::current_thread_id();
                // Lock order matches `virtio_blk_irq_handler`: `BLK_DEV` -> `BLK_WAITER` -> `SCHED`.
                let need_yield = BLK_DEV.with(|slot| {
                    let done = slot.as_ref().is_none_or(VirtioBlk::is_request_done);
                    if done {
                        false
                    } else {
                        BLK_WAITER.with(|w| {
                            *w = Some(tid);
                            runtime::block_current_io_locked();
                        });
                        true
                    }
                });
                if !need_yield {
                    break;
                }
                CurrentPlatform::yield_now();
                spins += 1;
                if spins > 500 {
                    BLK_DEV.with(|slot| {
                        BLK_WAITER.with(|w| *w = None);
                        if let Some(blk) = slot.as_mut() {
                            blk.scrub_dma(chunk);
                        }
                    });
                    return Err(BlockError::Timeout);
                }
            } else {
                if BLK_DEV.with(|slot| slot.as_ref().is_none_or(VirtioBlk::is_request_done)) {
                    break;
                }
                spins += 1;
                if spins > 5_000_000 {
                    BLK_DEV.with(|slot| {
                        if let Some(blk) = slot.as_mut() {
                            blk.scrub_dma(chunk);
                        }
                    });
                    return Err(BlockError::Timeout);
                }
                CurrentPlatform::cpu_relax();
            }
        }

        BLK_DEV.with(|slot| {
            BLK_WAITER.with(|w| *w = None);
            let Some(blk) = slot.as_mut() else {
                return Err(BlockError::NotReady);
            };
            let out_slice = dst.as_deref_mut().map(|d| &mut d[off..off + chunk]);
            blk.finish_batch(out_slice, chunk)
        })?;
        off += chunk;
    }
    Ok(())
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

/// Exercise IRQ-driven `virtio_blk` non-destructively on the tail sector.
pub fn run_blktest() {
    let Some(sectors) = block_sector_count() else {
        kprintln!("[err]  blktest: no VirtIO block device initialized");
        return;
    };
    if sectors < 2 {
        kprintln!("[err]  blktest: disk has fewer than 2 sectors");
        return;
    }
    let test_lba = sectors - 1;
    let mut sec0 = [0u8; SECTOR_SIZE];
    let mut saved_tail = [0u8; SECTOR_SIZE];
    let mut rx = [0u8; SECTOR_SIZE];
    let mut tx = [0u8; SECTOR_SIZE];
    let pattern = b"ARKON-VIRTIO-BLK-TEST";
    tx[..pattern.len()].copy_from_slice(pattern);

    if blk_read_sectors(0, &mut sec0).is_err()
        || blk_read_sectors(test_lba, &mut saved_tail).is_err()
        || blk_write_sectors(test_lba, &tx).is_err()
        || blk_read_sectors(test_lba, &mut rx).is_err()
    {
        kprintln!("[err]  blktest: IRQ block I/O failed");
        return;
    }
    let _ = blk_write_sectors(test_lba, &saved_tail);
    let match_ok = rx == tx;
    kprintln!(
        "[blk]  blktest ok: sectors={sectors} lba0[0]={:#04x} rw_verify={match_ok} irqs={}",
        sec0[0],
        irq_count()
    );
}
