//! IRQ-driven VirtIO-Net PCI adapter state for raw Ring 3 `net_srv` TX/RX.

use core::sync::atomic::{AtomicU64, Ordering};

use hal::Platform;
use hal::mem::{HhdmOffset, HhdmPhysMemory};
use hal::net::{NetDeviceInfo, NetError, NetworkDevice};
use hal::task::ThreadId;
use pci::PciDeviceInfo;
use virtio_net::{RX_BUF_PAGES, VirtioNet};

use crate::{CurrentPlatform, kprintln, runtime};
use runtime::IrqLock;

#[cfg(target_arch = "x86_64")]
use arch_x86_64::pci::{X86PciConfigIo, X86PortIo};

static NET_WAITER: IrqLock<Option<ThreadId>> = IrqLock::new(None);
static NET_IRQS: AtomicU64 = AtomicU64::new(0);

#[cfg(target_arch = "x86_64")]
static NET_DEV: IrqLock<Option<VirtioNet<X86PortIo, HhdmPhysMemory>>> = IrqLock::new(None);

fn virtio_net_irq_handler(_gsi: u8) {
    #[cfg(target_arch = "x86_64")]
    {
        let fired = NET_DEV.with(|slot| slot.as_ref().is_some_and(VirtioNet::ack_interrupt));
        if fired {
            NET_IRQS.fetch_add(1, Ordering::Relaxed);
            if let Some(tid) = NET_WAITER.with(|w| w.take()) {
                runtime::wake_thread_and_nudge(tid);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) fn init_virtio_net(dev: PciDeviceInfo, hhdm: HhdmOffset) {
    pci::enable_bus_master_and_io(&X86PciConfigIo, dev.addr);
    let io_base = (dev.bars[0] & !0x3) as u16;
    let rx_qsize = VirtioNet::<X86PortIo, HhdmPhysMemory>::probe_queue_size(&X86PortIo, io_base, 0);
    let tx_qsize = VirtioNet::<X86PortIo, HhdmPhysMemory>::probe_queue_size(&X86PortIo, io_base, 1);
    if rx_qsize < 4 || tx_qsize < 4 {
        kprintln!("[net]  virtio-net unsupported qsize rx={rx_qsize} tx={tx_qsize}");
        return;
    }

    let rx_q_pages = VirtioNet::<X86PortIo, HhdmPhysMemory>::queue_pages_for(rx_qsize);
    let tx_q_pages = VirtioNet::<X86PortIo, HhdmPhysMemory>::queue_pages_for(tx_qsize);
    let dma = runtime::with_memory(|mem| {
        let rx_q = mem.frames.alloc_contiguous_frames(rx_q_pages).ok()?;
        let tx_q = mem.frames.alloc_contiguous_frames(tx_q_pages).ok()?;
        let rx_bufs = mem.frames.alloc_contiguous_frames(RX_BUF_PAGES).ok()?;
        let tx_buf = mem.frames.alloc_frame().ok()?;
        Some((rx_q, tx_q, rx_bufs, tx_buf))
    })
    .flatten();

    let Some((rx_q, tx_q, rx_bufs, tx_buf)) = dma else {
        kprintln!("[err]  failed to allocate VirtIO-Net DMA frames");
        return;
    };

    match VirtioNet::init(
        X86PortIo,
        HhdmPhysMemory(hhdm),
        io_base,
        rx_q,
        tx_q,
        rx_bufs,
        tx_buf,
    ) {
        Ok(nic) => {
            let mac = nic.mac_address();
            let link = nic.is_link_up();
            let pin_gsi =
                arch_x86_64::X86_64::route_pci_irq(dev.addr.dev, dev.irq_pin, dev.irq_line);
            CurrentPlatform::register_irq_handler(pin_gsi, virtio_net_irq_handler);
            if dev.irq_line < 16 {
                CurrentPlatform::register_irq_handler(dev.irq_line, virtio_net_irq_handler);
            }
            kprintln!(
                "[net]  virtio-net ready io={:#x} gsi={pin_gsi} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} link={link}",
                io_base,
                mac.0[0],
                mac.0[1],
                mac.0[2],
                mac.0[3],
                mac.0[4],
                mac.0[5],
            );
            NET_DEV.with(|slot| *slot = Some(nic));
        }
        Err(err) => {
            kprintln!("[err]  virtio-net init failed: {err:?}");
        }
    }
}

pub fn net_irq_count() -> u64 {
    NET_IRQS.load(Ordering::Relaxed)
}

pub fn net_info() -> Option<NetDeviceInfo> {
    #[cfg(target_arch = "x86_64")]
    {
        NET_DEV.with(|slot| {
            slot.as_ref().map(|nic| NetDeviceInfo {
                mac: nic.mac_address().0,
                link_up: u8::from(nic.is_link_up()),
                _pad: 0,
            })
        })
    }
}

pub fn net_send_frame(frame: &[u8]) -> Result<(), NetError> {
    #[cfg(target_arch = "x86_64")]
    {
        NET_DEV.with(|slot| {
            let Some(nic) = slot.as_mut() else {
                return Err(NetError::NotReady);
            };
            nic.transmit_frame(frame)
        })
    }
}

pub fn net_recv_frame(out: &mut [u8], blocking: bool) -> Result<usize, NetError> {
    #[cfg(target_arch = "x86_64")]
    loop {
        let tid = runtime::current_thread_id();
        let res = NET_DEV.with(|slot| {
            let Some(nic) = slot.as_mut() else {
                return Err(NetError::NotReady);
            };
            let r = nic.receive_frame(out);
            if matches!(r, Err(NetError::WouldBlock)) && blocking {
                NET_WAITER.with(|w| {
                    *w = Some(tid);
                    runtime::block_current_io_locked();
                });
            }
            r
        });

        match res {
            Err(NetError::WouldBlock) if blocking => {
                CurrentPlatform::yield_now();
                NET_WAITER.with(|w| {
                    if *w == Some(tid) {
                        *w = None;
                    }
                });
            }
            other => return other,
        }
    }
}
