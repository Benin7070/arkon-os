//! VirtIO legacy PCI block driver (`0x1AF4:0x1001`) implementing [`hal::block::BlockDevice`].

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
const REG_DEVICE_CONFIG: u16 = 0x14;

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FAILED: u8 = 128;

const VIRTIO_BLK_F_RO: u32 = 1 << 5;
const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;

const VRING_DESC_F_NEXT: u16 = 1;
const VRING_DESC_F_WRITE: u16 = 2;

const REQ_HDR_OFFSET: usize = 0;
const DATA_BUF_OFFSET: usize = 512;
const STATUS_BYTE_OFFSET: usize = 1024;
const POLL_SPINS: usize = 5_000_000;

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
    sectors: u64,
    read_only: bool,
    last_used_idx: u16,
}

impl<P: PortIo, M: PhysMemory> VirtioBlk<P, M> {
    /// Required contiguous 4 KiB DMA pages for queue size `qsize` (4 KiB legacy `used` alignment).
    pub const fn queue_pages_for(qsize: u16) -> usize {
        let q = qsize as usize;
        let desc_and_avail = q * 16 + 6 + q * 2;
        let used_off = (desc_and_avail + (PAGE_SIZE as usize - 1)) & !(PAGE_SIZE as usize - 1);
        let total = used_off + 6 + q * 8;
        total.div_ceil(PAGE_SIZE as usize)
    }

    /// Read queue 0's configured hardware ring depth from `io_base`.
    pub fn probe_queue_size(io: &P, io_base: u16) -> u16 {
        io.write_u16(io_base + REG_QUEUE_SELECT, 0);
        io.read_u16(io_base + REG_QUEUE_SIZE)
    }

    /// Initialize VirtIO block device at legacy I/O BAR `io_base`.
    ///
    /// `queue_base` must point to `queue_pages_for(qsize)` contiguous zeroed 4 KiB DMA frames,
    /// and `req_frame` must be a single zeroed 4 KiB DMA frame.
    pub fn init(
        io: P,
        phys_mem: M,
        io_base: u16,
        queue_base: PhysFrame,
        req_frame: PhysFrame,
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
            sectors,
            read_only,
            last_used_idx: 0,
        })
    }

    fn execute_request(
        &mut self,
        req_type: u32,
        lba: u64,
        data: Option<&[u8; SECTOR_SIZE]>,
        out: Option<&mut [u8; SECTOR_SIZE]>,
    ) -> Result<(), BlockError> {
        if lba >= self.sectors {
            return Err(BlockError::OutOfRange);
        }

        let req_phys = self.req_frame.start_address();
        let req_ptr = self
            .phys_mem
            .phys_to_mut_ptr(req_phys, PAGE_SIZE as usize)
            .ok_or(BlockError::IoError)?;

        let q = self.queue_size as usize;
        let total_q_bytes = self.used_offset + 6 + q * 8;
        let q_ptr = self
            .phys_mem
            .phys_to_mut_ptr(self.queue_phys, total_q_bytes)
            .ok_or(BlockError::IoError)?;

        // SAFETY: `req_ptr` spans 4 KiB DMA page and `q_ptr` spans full legacy virtqueue.
        unsafe {
            let hdr = req_ptr.add(REQ_HDR_OFFSET).cast::<VirtioBlkReqHdr>();
            hdr.write_volatile(VirtioBlkReqHdr {
                req_type,
                reserved: 0,
                sector: lba,
            });

            let data_ptr = req_ptr.add(DATA_BUF_OFFSET);
            if let Some(src) = data {
                ptr::copy_nonoverlapping(src.as_ptr(), data_ptr, SECTOR_SIZE);
            } else {
                ptr::write_bytes(data_ptr, 0, SECTOR_SIZE);
            }

            let status_ptr = req_ptr.add(STATUS_BYTE_OFFSET);
            status_ptr.write_volatile(0xFF);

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
                addr: req_phys.as_u64() + DATA_BUF_OFFSET as u64,
                len: SECTOR_SIZE as u32,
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

            let used_idx_ptr = q_ptr.add(self.used_offset + 2).cast::<u16>();
            let mut spins = 0usize;
            while used_idx_ptr.read_volatile() == self.last_used_idx {
                spins += 1;
                if spins >= POLL_SPINS {
                    ptr::write_bytes(data_ptr, 0, SECTOR_SIZE);
                    return Err(BlockError::Timeout);
                }
                core::hint::spin_loop();
            }
            fence(Ordering::SeqCst);
            self.last_used_idx = self.last_used_idx.wrapping_add(1);

            let status = status_ptr.read_volatile();
            let res = if status == 0 {
                if let Some(dst) = out {
                    ptr::copy_nonoverlapping(data_ptr, dst.as_mut_ptr(), SECTOR_SIZE);
                }
                Ok(())
            } else {
                Err(BlockError::IoError)
            };
            // Always zero-scrub bounce buffer after use.
            ptr::write_bytes(data_ptr, 0, SECTOR_SIZE);
            res
        }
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
        self.execute_request(VIRTIO_BLK_T_IN, lba, None, Some(buf))
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        if self.read_only {
            return Err(BlockError::ReadOnly);
        }
        self.execute_request(VIRTIO_BLK_T_OUT, lba, Some(buf), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::UnsafeCell;
    use std::rc::Rc;

    struct MockRam(UnsafeCell<Vec<u8>>);

    #[derive(Clone)]
    struct MockMem(Rc<MockRam>);

    unsafe impl PhysMemory for MockMem {
        fn phys_to_mut_ptr(&self, phys: PhysAddr, len: usize) -> Option<*mut u8> {
            let start = phys.as_u64() as usize;
            let end = start.checked_add(len)?;
            let buf = unsafe { &mut *self.0.0.get() };
            if end > buf.len() {
                return None;
            }
            Some(unsafe { buf.as_mut_ptr().add(start) })
        }
    }

    struct FakeVirtioPort {
        mem: MockMem,
        disk: UnsafeCell<Vec<u8>>,
        queue_pfn: UnsafeCell<u32>,
    }

    impl PortIo for FakeVirtioPort {
        fn read_u8(&self, _port: u16) -> u8 {
            0
        }
        fn read_u16(&self, port: u16) -> u16 {
            if port == 0xC000 + REG_QUEUE_SIZE {
                16
            } else {
                0
            }
        }
        fn read_u32(&self, port: u16) -> u32 {
            match port {
                p if p == 0xC000 + REG_DEVICE_CONFIG => 8,
                _ => 0,
            }
        }
        fn write_u8(&self, _port: u16, _val: u8) {}
        fn write_u16(&self, port: u16, _val: u16) {
            if port == 0xC000 + REG_QUEUE_NOTIFY {
                let q_phys = (*unsafe { &*self.queue_pfn.get() } as u64) << 12;
                let q = self
                    .mem
                    .phys_to_mut_ptr(PhysAddr::new(q_phys), 8192)
                    .unwrap();
                unsafe {
                    let descs = q.cast::<VirtqDesc>();
                    let hdr = self
                        .mem
                        .phys_to_mut_ptr(PhysAddr::new((*descs).addr), 16)
                        .unwrap()
                        .cast::<VirtioBlkReqHdr>()
                        .read();
                    let data_desc = *descs.add(1);
                    let data_ptr = self
                        .mem
                        .phys_to_mut_ptr(PhysAddr::new(data_desc.addr), 512)
                        .unwrap();
                    let status_ptr = self
                        .mem
                        .phys_to_mut_ptr(PhysAddr::new((*descs.add(2)).addr), 1)
                        .unwrap();
                    let off = hdr.sector as usize * 512;
                    let disk = &mut *self.disk.get();
                    if hdr.req_type == VIRTIO_BLK_T_OUT {
                        ptr::copy_nonoverlapping(data_ptr, disk[off..].as_mut_ptr(), 512);
                    } else {
                        ptr::copy_nonoverlapping(disk[off..].as_ptr(), data_ptr, 512);
                    }
                    *status_ptr = 0;
                    let used_idx = q.add(4096 + 2).cast::<u16>();
                    *used_idx = (*used_idx).wrapping_add(1);
                }
            }
        }
        fn write_u32(&self, port: u16, val: u32) {
            if port == 0xC000 + REG_QUEUE_ADDR {
                unsafe { *self.queue_pfn.get() = val };
            }
        }
    }

    #[test]
    fn reads_writes_and_scrubs_bounce_buffer() {
        let mem = MockMem(Rc::new(MockRam(UnsafeCell::new(vec![0u8; 8 * 4096]))));
        let io = FakeVirtioPort {
            mem: mem.clone(),
            disk: UnsafeCell::new(vec![0u8; 8 * 512]),
            queue_pfn: UnsafeCell::new(0),
        };
        let q_frame = PhysFrame::from_start_address(PhysAddr::new(0x1000)).unwrap();
        let req_frame = PhysFrame::from_start_address(PhysAddr::new(0x4000)).unwrap();
        let mut blk = VirtioBlk::init(io, mem.clone(), 0xC000, q_frame, req_frame).unwrap();
        assert_eq!(blk.sector_count(), 8);

        let mut tx = [0u8; 512];
        tx[..9].copy_from_slice(b"ARKON-DEV");
        blk.write_sector(1, &tx).unwrap();

        let mut rx = [0u8; 512];
        blk.read_sector(1, &mut rx).unwrap();
        assert_eq!(&rx[..9], b"ARKON-DEV");

        // Bounce buffer inside `req_frame` must be scrubbed after I/O.
        let bounce = mem
            .phys_to_mut_ptr(PhysAddr::new(0x4000 + 512), 512)
            .unwrap();
        let leftover = unsafe { core::slice::from_raw_parts(bounce, 512) };
        assert!(leftover.iter().all(|&b| b == 0));
    }
}
