//! VirtIO legacy PCI network driver (`0x1AF4:0x1000`) over HAL [`PortIo`] and [`PhysMemory`].

#![cfg_attr(not(test), no_std)]

use core::ptr;
use core::sync::atomic::{Ordering, fence};

use hal::addr::{PAGE_SIZE, PhysAddr};
use hal::io::PortIo;
use hal::mem::{PhysFrame, PhysMemory};
use hal::net::{MAX_ETH_FRAME, MacAddress, NetError, NetworkDevice};

mod regs;

use regs::{
    REG_DEVICE_CONFIG, REG_DEVICE_STATUS, REG_GUEST_FEATURES, REG_HOST_FEATURES, REG_ISR_STATUS,
    REG_QUEUE_ADDR, REG_QUEUE_NOTIFY, REG_QUEUE_SELECT, REG_QUEUE_SIZE, RX_QUEUE_IDX,
    STATUS_ACKNOWLEDGE, STATUS_DRIVER, STATUS_DRIVER_OK, STATUS_FAILED, TX_POLL_SPINS,
    TX_QUEUE_IDX, VIRTIO_NET_F_MAC, VIRTIO_NET_F_STATUS, VRING_DESC_F_WRITE, VirtqDesc,
    used_offset_for,
};

/// Legacy `virtio_net_hdr` size (without `VIRTIO_NET_F_MRG_RXBUF`).
pub const VIRTIO_NET_HDR_SIZE: usize = 10;
/// Number of `2048 B` RX descriptor buffers backed by 2 contiguous 4 KiB pages (`8192 B`).
pub const RX_SLOT_COUNT: usize = 4;
pub const RX_SLOT_BYTES: usize = 2048;
pub const RX_BUF_PAGES: usize = (RX_SLOT_COUNT * RX_SLOT_BYTES).div_ceil(PAGE_SIZE as usize);

/// VirtIO PCI network adapter driver (`RX` queue 0 + `TX` queue 1).
pub struct VirtioNet<P: PortIo, M: PhysMemory> {
    io: P,
    phys_mem: M,
    io_base: u16,
    mac: MacAddress,
    has_status: bool,
    rx_queue_phys: PhysAddr,
    rx_used_offset: usize,
    rx_queue_size: u16,
    rx_last_used: u16,
    rx_avail_idx: u16,
    tx_queue_phys: PhysAddr,
    tx_used_offset: usize,
    tx_queue_size: u16,
    tx_last_used: u16,
    rx_buf_base: PhysFrame,
    tx_buf_frame: PhysFrame,
}

impl<P: PortIo, M: PhysMemory> VirtioNet<P, M> {
    /// Required contiguous 4 KiB DMA pages for queue size `qsize`.
    pub const fn queue_pages_for(qsize: u16) -> usize {
        let q = qsize as usize;
        let desc_and_avail = q * 16 + 6 + q * 2;
        let used_off = (desc_and_avail + (PAGE_SIZE as usize - 1)) & !(PAGE_SIZE as usize - 1);
        let total = used_off + 6 + q * 8;
        total.div_ceil(PAGE_SIZE as usize)
    }

    /// Query hardware queue size for queue index (`0 = RX`, `1 = TX`).
    pub fn probe_queue_size(io: &P, io_base: u16, queue_idx: u16) -> u16 {
        io.write_u16(io_base + REG_QUEUE_SELECT, queue_idx);
        io.read_u16(io_base + REG_QUEUE_SIZE)
    }

    /// Initialize legacy `virtio-net-pci`, pre-post `RX_SLOT_COUNT` receive buffers, and go live.
    #[allow(clippy::too_many_arguments)]
    pub fn init(
        io: P,
        phys_mem: M,
        io_base: u16,
        rx_queue_base: PhysFrame,
        tx_queue_base: PhysFrame,
        rx_buf_base: PhysFrame,
        tx_buf_frame: PhysFrame,
    ) -> Result<Self, NetError> {
        io.write_u8(io_base + REG_DEVICE_STATUS, 0);
        io.write_u8(io_base + REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE);
        io.write_u8(
            io_base + REG_DEVICE_STATUS,
            STATUS_ACKNOWLEDGE | STATUS_DRIVER,
        );

        let host_features = io.read_u32(io_base + REG_HOST_FEATURES);
        let accepted = host_features & (VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS);
        io.write_u32(io_base + REG_GUEST_FEATURES, accepted);

        let mut mac_bytes = [0u8; 6];
        if (accepted & VIRTIO_NET_F_MAC) != 0 {
            for (i, b) in mac_bytes.iter_mut().enumerate() {
                *b = io.read_u8(io_base + REG_DEVICE_CONFIG + i as u16);
            }
        }
        let has_status = (accepted & VIRTIO_NET_F_STATUS) != 0;

        let rx_queue_size = Self::probe_queue_size(&io, io_base, RX_QUEUE_IDX);
        if rx_queue_size < RX_SLOT_COUNT as u16 {
            io.write_u8(io_base + REG_DEVICE_STATUS, STATUS_FAILED);
            return Err(NetError::NotReady);
        }
        let rx_queue_phys = rx_queue_base.start_address();
        io.write_u32(
            io_base + REG_QUEUE_ADDR,
            (rx_queue_phys.as_u64() >> 12) as u32,
        );
        let rx_used_offset = used_offset_for(rx_queue_size);

        let tx_queue_size = Self::probe_queue_size(&io, io_base, TX_QUEUE_IDX);
        if tx_queue_size < 4 {
            io.write_u8(io_base + REG_DEVICE_STATUS, STATUS_FAILED);
            return Err(NetError::NotReady);
        }
        let tx_queue_phys = tx_queue_base.start_address();
        io.write_u32(
            io_base + REG_QUEUE_ADDR,
            (tx_queue_phys.as_u64() >> 12) as u32,
        );
        let tx_used_offset = used_offset_for(tx_queue_size);

        let mut dev = Self {
            io,
            phys_mem,
            io_base,
            mac: MacAddress(mac_bytes),
            has_status,
            rx_queue_phys,
            rx_used_offset,
            rx_queue_size,
            rx_last_used: 0,
            rx_avail_idx: 0,
            tx_queue_phys,
            tx_used_offset,
            tx_queue_size,
            tx_last_used: 0,
            rx_buf_base,
            tx_buf_frame,
        };

        dev.post_initial_rx_buffers()?;
        dev.io.write_u8(
            io_base + REG_DEVICE_STATUS,
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK,
        );
        dev.io.write_u16(io_base + REG_QUEUE_NOTIFY, RX_QUEUE_IDX);
        Ok(dev)
    }

    fn post_initial_rx_buffers(&mut self) -> Result<(), NetError> {
        let q_ptr = self
            .phys_mem
            .phys_to_mut_ptr(self.rx_queue_phys, self.rx_used_offset + 8)
            .ok_or(NetError::NotReady)?;
        let q = self.rx_queue_size as usize;
        let rx_base_phys = self.rx_buf_base.start_address().as_u64();

        for slot in 0..RX_SLOT_COUNT {
            let desc = VirtqDesc {
                addr: rx_base_phys + (slot * RX_SLOT_BYTES) as u64,
                len: RX_SLOT_BYTES as u32,
                flags: VRING_DESC_F_WRITE,
                next: 0,
            };
            let avail_off = q * 16 + 4 + (slot % q) * 2;
            // SAFETY: descriptor table and avail ring lie within contiguous RX queue frames.
            unsafe {
                (q_ptr.add(slot * 16) as *mut VirtqDesc).write_volatile(desc);
                ptr::write_volatile(q_ptr.add(avail_off) as *mut u16, slot as u16);
            }
        }
        fence(Ordering::SeqCst);
        self.rx_avail_idx = RX_SLOT_COUNT as u16;
        // SAFETY: updates `avail.idx` inside mapped RX queue memory.
        unsafe {
            ptr::write_volatile(q_ptr.add(q * 16 + 2) as *mut u16, self.rx_avail_idx);
        }
        Ok(())
    }

    /// Acknowledge and return `true` if a VirtIO-Net queue interrupt is pending.
    pub fn ack_interrupt(&self) -> bool {
        (self.io.read_u8(self.io_base + REG_ISR_STATUS) & 0x01) != 0
    }

    /// Return `true` when at least one RX packet sits in the used ring.
    pub fn has_rx_packet(&self) -> bool {
        let Some(q_ptr) = self
            .phys_mem
            .phys_to_mut_ptr(self.rx_queue_phys, self.rx_used_offset + 4)
        else {
            return false;
        };
        fence(Ordering::SeqCst);
        let used_idx =
            unsafe { ptr::read_volatile(q_ptr.add(self.rx_used_offset + 2) as *const u16) };
        used_idx != self.rx_last_used
    }

    fn scrub_tx_buf(&self) {
        if let Some(ptr) = self
            .phys_mem
            .phys_to_mut_ptr(self.tx_buf_frame.start_address(), PAGE_SIZE as usize)
        {
            // SAFETY: `tx_buf_frame` is an exclusively owned 4 KiB DMA page.
            unsafe { ptr.write_bytes(0, PAGE_SIZE as usize) };
        }
    }
}

impl<P: PortIo, M: PhysMemory> NetworkDevice for VirtioNet<P, M> {
    fn mac_address(&self) -> MacAddress {
        self.mac
    }

    fn is_link_up(&self) -> bool {
        if !self.has_status {
            return true;
        }
        let st = self.io.read_u16(self.io_base + REG_DEVICE_CONFIG + 6);
        (st & 1) != 0
    }

    fn transmit_frame(&mut self, frame: &[u8]) -> Result<(), NetError> {
        if frame.len() < 14 || frame.len() > MAX_ETH_FRAME {
            return Err(NetError::FrameTooLarge);
        }
        if !self.is_link_up() {
            return Err(NetError::LinkDown);
        }

        let tx_total = VIRTIO_NET_HDR_SIZE + frame.len();
        let tx_ptr = self
            .phys_mem
            .phys_to_mut_ptr(self.tx_buf_frame.start_address(), tx_total)
            .ok_or(NetError::NotReady)?;
        // SAFETY: zero `VIRTIO_NET_HDR_SIZE` bytes followed by `frame` inside mapped 4 KiB page.
        unsafe {
            ptr::write_bytes(tx_ptr, 0, VIRTIO_NET_HDR_SIZE);
            ptr::copy_nonoverlapping(frame.as_ptr(), tx_ptr.add(VIRTIO_NET_HDR_SIZE), frame.len());
        }

        let q = self.tx_queue_size as usize;
        let q_ptr = self
            .phys_mem
            .phys_to_mut_ptr(self.tx_queue_phys, self.tx_used_offset + 8 + q * 8)
            .ok_or(NetError::NotReady)?;

        let desc = VirtqDesc {
            addr: self.tx_buf_frame.start_address().as_u64(),
            len: tx_total as u32,
            flags: 0,
            next: 0,
        };
        // SAFETY: TX descriptor 0 and avail/used rings sit within contiguous TX queue memory.
        let expected_used = unsafe {
            (q_ptr as *mut VirtqDesc).write_volatile(desc);
            let old_avail = ptr::read_volatile(q_ptr.add(q * 16 + 2) as *const u16);
            let ring_slot = (old_avail as usize) % q;
            ptr::write_volatile(q_ptr.add(q * 16 + 4 + ring_slot * 2) as *mut u16, 0);
            fence(Ordering::SeqCst);
            ptr::write_volatile(q_ptr.add(q * 16 + 2) as *mut u16, old_avail.wrapping_add(1));
            fence(Ordering::SeqCst);
            self.tx_last_used.wrapping_add(1)
        };

        self.io
            .write_u16(self.io_base + REG_QUEUE_NOTIFY, TX_QUEUE_IDX);
        for _ in 0..TX_POLL_SPINS {
            fence(Ordering::SeqCst);
            let used =
                unsafe { ptr::read_volatile(q_ptr.add(self.tx_used_offset + 2) as *const u16) };
            if used == expected_used {
                self.tx_last_used = expected_used;
                self.scrub_tx_buf();
                return Ok(());
            }
            core::hint::spin_loop();
        }
        self.scrub_tx_buf();
        Err(NetError::IoError)
    }

    fn receive_frame(&mut self, out: &mut [u8]) -> Result<usize, NetError> {
        let q = self.rx_queue_size as usize;
        let q_ptr = self
            .phys_mem
            .phys_to_mut_ptr(self.rx_queue_phys, self.rx_used_offset + 8 + q * 8)
            .ok_or(NetError::NotReady)?;

        fence(Ordering::SeqCst);
        let used_idx =
            unsafe { ptr::read_volatile(q_ptr.add(self.rx_used_offset + 2) as *const u16) };
        if used_idx == self.rx_last_used {
            return Err(NetError::WouldBlock);
        }

        let elem_off = self.rx_used_offset + 4 + ((self.rx_last_used as usize) % q) * 8;
        let (desc_id, total_len) = unsafe {
            let id = ptr::read_volatile(q_ptr.add(elem_off) as *const u32) as usize;
            let len = ptr::read_volatile(q_ptr.add(elem_off + 4) as *const u32) as usize;
            (id, len)
        };
        self.rx_last_used = self.rx_last_used.wrapping_add(1);

        let slot = desc_id % RX_SLOT_COUNT;
        let slot_phys = PhysAddr::new(
            self.rx_buf_base.start_address().as_u64() + (slot * RX_SLOT_BYTES) as u64,
        );
        let copy_result = if total_len <= VIRTIO_NET_HDR_SIZE {
            Err(NetError::IoError)
        } else {
            let payload_len = total_len - VIRTIO_NET_HDR_SIZE;
            if payload_len > out.len() {
                Err(NetError::BufferTooSmall)
            } else if let Some(slot_ptr) = self.phys_mem.phys_to_mut_ptr(slot_phys, RX_SLOT_BYTES) {
                // SAFETY: `VIRTIO_NET_HDR_SIZE + payload_len <= RX_SLOT_BYTES`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        slot_ptr.add(VIRTIO_NET_HDR_SIZE),
                        out.as_mut_ptr(),
                        payload_len,
                    );
                    ptr::write_bytes(slot_ptr, 0, RX_SLOT_BYTES);
                }
                Ok(payload_len)
            } else {
                Err(NetError::NotReady)
            }
        };

        // Re-post descriptor slot back into RX avail ring cleanly.
        let avail_slot = (self.rx_avail_idx as usize) % q;
        unsafe {
            ptr::write_volatile(
                q_ptr.add(q * 16 + 4 + avail_slot * 2) as *mut u16,
                slot as u16,
            );
            fence(Ordering::SeqCst);
            self.rx_avail_idx = self.rx_avail_idx.wrapping_add(1);
            ptr::write_volatile(q_ptr.add(q * 16 + 2) as *mut u16, self.rx_avail_idx);
        }
        fence(Ordering::SeqCst);
        self.io
            .write_u16(self.io_base + REG_QUEUE_NOTIFY, RX_QUEUE_IDX);

        copy_result
    }
}
