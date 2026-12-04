//! VirtIO legacy PCI block driver (`0x1AF4:0x1001`) with batched 4 KiB DMA and IRQ hooks.

#![cfg_attr(not(test), no_std)]

use core::ptr;
use core::sync::atomic::{Ordering, fence};

use hal::addr::{PAGE_SIZE, PhysAddr};
use hal::block::{BlockDevice, BlockError, SECTOR_SIZE};
use hal::io::PortIo;
use hal::mem::{PhysFrame, PhysMemory};

const REG_HOST_FEATURES: u16 = 0x00;
const REG_GUEST_FEATURES: u16 = 0x04;
const REG_QUEUE_ADDR: u16 = 0x08;
const REG_QUEUE_SIZE: u16 = 0x0C;
const REG_QUEUE_SELECT: u16 = 0x0E;
const REG_QUEUE_NOTIFY: u16 = 0x10;
const REG_DEVICE_STATUS: u16 = 0x12;
const REG_ISR_STATUS: u16 = 0x13;
const REG_DEVICE_CONFIG: u16 = 0x14;

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FAILED: u8 = 128;

const VIRTIO_BLK_F_RO: u32 = 1 << 5;
pub const VIRTIO_BLK_T_IN: u32 = 0;
pub const VIRTIO_BLK_T_OUT: u32 = 1;

const VRING_DESC_F_NEXT: u16 = 1;
const VRING_DESC_F_WRITE: u16 = 2;

const REQ_HDR_OFFSET: usize = 0;
const STATUS_BYTE_OFFSET: usize = 64;
const POLL_SPINS: usize = 5_000_000;

/// Maximum sectors transferred in one VirtIO DMA descriptor chain (`8 * 512 B = 4 KiB`).
pub const MAX_DMA_SECTORS: usize = PAGE_SIZE as usize / SECTOR_SIZE;

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtioBlkReqHdr {
    req_type: u32,
    reserved: u32,
    sector: u64,
}

/// VirtIO PCI block storage driver over HAL [`PortIo`] and [`PhysMemory`].
pub struct VirtioBlk<P: PortIo, M: PhysMemory> {
    io: P,
    phys_mem: M,
    io_base: u16,
    queue_phys: PhysAddr,
    used_offset: usize,
    queue_size: u16,
    req_frame: PhysFrame,
    data_frame: PhysFrame,
    sectors: u64,
    read_only: bool,
    last_used_idx: u16,
}

impl<P: PortIo, M: PhysMemory> VirtioBlk<P, M> {
    /// Required contiguous 4 KiB DMA pages for queue size `qsize`.
    pub const fn queue_pages_for(qsize: u16) -> usize {
        let q = qsize as usize;
        let desc_and_avail = q * 16 + 6 + q * 2;
        let used_off = (desc_and_avail + (PAGE_SIZE as usize - 1)) & !(PAGE_SIZE as usize - 1);
        let total = used_off + 6 + q * 8;
        total.div_ceil(PAGE_SIZE as usize)
    }

    pub fn probe_queue_size(io: &P, io_base: u16) -> u16 {
        io.write_u16(io_base + REG_QUEUE_SELECT, 0);
        io.read_u16(io_base + REG_QUEUE_SIZE)
    }

    pub fn init(
        io: P,
        phys_mem: M,
        io_base: u16,
        queue_base: PhysFrame,
        req_frame: PhysFrame,
        data_frame: PhysFrame,
    ) -> Result<Self, BlockError> {
        io.write_u8(io_base + REG_DEVICE_STATUS, 0);
        io.write_u8(io_base + REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE);
        io.write_u8(
            io_base + REG_DEVICE_STATUS,
            STATUS_ACKNOWLEDGE | STATUS_DRIVER,
        );

        let host_features = io.read_u32(io_base + REG_HOST_FEATURES);
        let read_only = (host_features & VIRTIO_BLK_F_RO) != 0;
        io.write_u32(
            io_base + REG_GUEST_FEATURES,
            host_features & VIRTIO_BLK_F_RO,
        );

        io.write_u16(io_base + REG_QUEUE_SELECT, 0);
        let queue_size = io.read_u16(io_base + REG_QUEUE_SIZE);
        if queue_size < 4 {
            io.write_u8(io_base + REG_DEVICE_STATUS, STATUS_FAILED);
            return Err(BlockError::NotReady);
        }

        let q = queue_size as usize;
        let desc_and_avail = q * 16 + 6 + q * 2;
        let used_offset = (desc_and_avail + (PAGE_SIZE as usize - 1)) & !(PAGE_SIZE as usize - 1);
        let queue_phys = queue_base.start_address();
        let queue_pfn = (queue_phys.as_u64() >> 12) as u32;
        io.write_u32(io_base + REG_QUEUE_ADDR, queue_pfn);

        let cap_low = io.read_u32(io_base + REG_DEVICE_CONFIG) as u64;
        let cap_high = io.read_u32(io_base + REG_DEVICE_CONFIG + 4) as u64;
        let sectors = cap_low | (cap_high << 32);

        io.write_u8(
            io_base + REG_DEVICE_STATUS,
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK,
        );

        Ok(Self {
            io,
            phys_mem,
            io_base,
            queue_phys,
            used_offset,
            queue_size,
            req_frame,
            data_frame,
            sectors,
            read_only,
            last_used_idx: 0,
        })
    }

    /// Read and clear the VirtIO PCI ISR status register, returning `true` if a queue IRQ fired.
    pub fn ack_interrupt(&self) -> bool {
        (self.io.read_u8(self.io_base + REG_ISR_STATUS) & 0x01) != 0
    }

    /// Return `true` when hardware has advanced the used ring past `last_used_idx`.
    pub fn is_request_done(&self) -> bool {
        let q = self.queue_size as usize;
        let Some(q_ptr) = self
            .phys_mem
            .phys_to_mut_ptr(self.queue_phys, self.used_offset + 6 + q * 8)
        else {
            return false;
        };
        let used_idx_ptr = unsafe { q_ptr.add(self.used_offset + 2).cast::<u16>() };
        unsafe { used_idx_ptr.read_volatile() != self.last_used_idx }
    }

    /// Program descriptors for up to 8 contiguous sectors (`<= 4 KiB`) and notify the device.
    pub fn submit_batch(
        &mut self,
        req_type: u32,
        start_lba: u64,
        data: Option<&[u8]>,
        byte_len: usize,
    ) -> Result<(), BlockError> {
        if byte_len == 0 || !byte_len.is_multiple_of(SECTOR_SIZE) || byte_len > PAGE_SIZE as usize {
            return Err(BlockError::IoError);
        }
        let sector_cnt = (byte_len / SECTOR_SIZE) as u64;
        if start_lba
            .checked_add(sector_cnt)
            .is_none_or(|e| e > self.sectors)
        {
            return Err(BlockError::OutOfRange);
        }

        let req_phys = self.req_frame.start_address();
        let req_ptr = self
            .phys_mem
            .phys_to_mut_ptr(req_phys, PAGE_SIZE as usize)
            .ok_or(BlockError::IoError)?;
        let data_phys = self.data_frame.start_address();
        let data_ptr = self
            .phys_mem
            .phys_to_mut_ptr(data_phys, PAGE_SIZE as usize)
            .ok_or(BlockError::IoError)?;
        let q = self.queue_size as usize;
        let q_ptr = self
            .phys_mem
            .phys_to_mut_ptr(self.queue_phys, self.used_offset + 6 + q * 8)
            .ok_or(BlockError::IoError)?;

        // SAFETY: `req_ptr`, `data_ptr`, and `q_ptr` span valid hardware DMA pages.
        unsafe {
            let hdr = req_ptr.add(REQ_HDR_OFFSET).cast::<VirtioBlkReqHdr>();
            hdr.write_volatile(VirtioBlkReqHdr {
                req_type,
                reserved: 0,
                sector: start_lba,
            });
            if let Some(src) = data {
                ptr::copy_nonoverlapping(src.as_ptr(), data_ptr, byte_len);
            } else {
                ptr::write_bytes(data_ptr, 0, byte_len);
            }
            req_ptr.add(STATUS_BYTE_OFFSET).write_volatile(0xFF);

            let descs = q_ptr.cast::<VirtqDesc>();
            descs.add(0).write_volatile(VirtqDesc {
                addr: req_phys.as_u64() + REQ_HDR_OFFSET as u64,
                len: core::mem::size_of::<VirtioBlkReqHdr>() as u32,
                flags: VRING_DESC_F_NEXT,
                next: 1,
            });
            let data_flags = if req_type == VIRTIO_BLK_T_IN {
                VRING_DESC_F_NEXT | VRING_DESC_F_WRITE
            } else {
                VRING_DESC_F_NEXT
            };
            descs.add(1).write_volatile(VirtqDesc {
                addr: data_phys.as_u64(),
                len: byte_len as u32,
                flags: data_flags,
                next: 2,
            });
            descs.add(2).write_volatile(VirtqDesc {
                addr: req_phys.as_u64() + STATUS_BYTE_OFFSET as u64,
                len: 1,
                flags: VRING_DESC_F_WRITE,
                next: 0,
            });

            let avail_base = q_ptr.add(q * 16);
            let avail_idx_ptr = avail_base.add(2).cast::<u16>();
            let avail_ring_ptr = avail_base.add(4).cast::<u16>();
            let avail_idx = avail_idx_ptr.read_volatile();
            avail_ring_ptr
                .add((avail_idx as usize) % q)
                .write_volatile(0);

            fence(Ordering::SeqCst);
            avail_idx_ptr.write_volatile(avail_idx.wrapping_add(1));
            fence(Ordering::SeqCst);
            self.io.write_u16(self.io_base + REG_QUEUE_NOTIFY, 0);
        }
        Ok(())
    }

    /// Consume a completed batch, copy `out` bytes if reading, and zero-scrub `data_frame`.
    pub fn finish_batch(
        &mut self,
        out: Option<&mut [u8]>,
        byte_len: usize,
    ) -> Result<(), BlockError> {
        let req_ptr = self
            .phys_mem
            .phys_to_mut_ptr(self.req_frame.start_address(), PAGE_SIZE as usize)
            .ok_or(BlockError::IoError)?;
        let data_ptr = self
            .phys_mem
            .phys_to_mut_ptr(self.data_frame.start_address(), PAGE_SIZE as usize)
            .ok_or(BlockError::IoError)?;

        // SAFETY: hardware completion observed via used ring; DMA pages remain valid.
        unsafe {
            fence(Ordering::SeqCst);
            self.last_used_idx = self.last_used_idx.wrapping_add(1);
            let status = req_ptr.add(STATUS_BYTE_OFFSET).read_volatile();
            let res = if status == 0 {
                if let Some(dst) = out {
                    ptr::copy_nonoverlapping(data_ptr, dst.as_mut_ptr(), byte_len);
                }
                Ok(())
            } else {
                Err(BlockError::IoError)
            };
            ptr::write_bytes(data_ptr, 0, byte_len);
            res
        }
    }

    /// Scrub `data_frame` on timeout/abort paths.
    pub fn scrub_dma(&mut self, byte_len: usize) {
        if let Some(data_ptr) = self
            .phys_mem
            .phys_to_mut_ptr(self.data_frame.start_address(), PAGE_SIZE as usize)
        {
            unsafe { ptr::write_bytes(data_ptr, 0, byte_len.min(PAGE_SIZE as usize)) };
        }
    }

    fn execute_batch(
        &mut self,
        req_type: u32,
        start_lba: u64,
        data: Option<&[u8]>,
        out: Option<&mut [u8]>,
    ) -> Result<(), BlockError> {
        let byte_len = data
            .map(|d| d.len())
            .or_else(|| out.as_ref().map(|o| o.len()))
            .unwrap_or(0);
        self.submit_batch(req_type, start_lba, data, byte_len)?;
        let mut spins = 0usize;
        while !self.is_request_done() {
            spins += 1;
            if spins >= POLL_SPINS {
                self.scrub_dma(byte_len);
                return Err(BlockError::Timeout);
            }
            core::hint::spin_loop();
        }
        self.finish_batch(out, byte_len)
    }
}

impl<P: PortIo, M: PhysMemory> BlockDevice for VirtioBlk<P, M> {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        self.execute_batch(VIRTIO_BLK_T_IN, lba, None, Some(buf))
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        if self.read_only {
            return Err(BlockError::ReadOnly);
        }
        self.execute_batch(VIRTIO_BLK_T_OUT, lba, Some(buf), None)
    }

    fn read_sectors(&mut self, start_lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        if !buf.len().is_multiple_of(SECTOR_SIZE) {
            return Err(BlockError::IoError);
        }
        let max_bytes = MAX_DMA_SECTORS * SECTOR_SIZE;
        let mut off = 0usize;
        while off < buf.len() {
            let chunk = (buf.len() - off).min(max_bytes);
            let lba = start_lba + (off / SECTOR_SIZE) as u64;
            self.execute_batch(VIRTIO_BLK_T_IN, lba, None, Some(&mut buf[off..off + chunk]))?;
            off += chunk;
        }
        Ok(())
    }

    fn write_sectors(&mut self, start_lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        if self.read_only {
            return Err(BlockError::ReadOnly);
        }
        if !buf.len().is_multiple_of(SECTOR_SIZE) {
            return Err(BlockError::IoError);
        }
        let max_bytes = MAX_DMA_SECTORS * SECTOR_SIZE;
        let mut off = 0usize;
        while off < buf.len() {
            let chunk = (buf.len() - off).min(max_bytes);
            let lba = start_lba + (off / SECTOR_SIZE) as u64;
            self.execute_batch(VIRTIO_BLK_T_OUT, lba, Some(&buf[off..off + chunk]), None)?;
            off += chunk;
        }
        Ok(())
    }
}
