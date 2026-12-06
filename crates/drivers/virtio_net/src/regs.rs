//! Legacy VirtIO PCI registers, feature bits, and descriptor layout helpers.

use hal::addr::PAGE_SIZE;

pub const REG_HOST_FEATURES: u16 = 0x00;
pub const REG_GUEST_FEATURES: u16 = 0x04;
pub const REG_QUEUE_ADDR: u16 = 0x08;
pub const REG_QUEUE_SIZE: u16 = 0x0C;
pub const REG_QUEUE_SELECT: u16 = 0x0E;
pub const REG_QUEUE_NOTIFY: u16 = 0x10;
pub const REG_DEVICE_STATUS: u16 = 0x12;
pub const REG_ISR_STATUS: u16 = 0x13;
pub const REG_DEVICE_CONFIG: u16 = 0x14;

pub const STATUS_ACKNOWLEDGE: u8 = 1;
pub const STATUS_DRIVER: u8 = 2;
pub const STATUS_DRIVER_OK: u8 = 4;
pub const STATUS_FAILED: u8 = 128;

pub const VIRTIO_NET_F_MAC: u32 = 1 << 5;
pub const VIRTIO_NET_F_STATUS: u32 = 1 << 16;

pub const VRING_DESC_F_WRITE: u16 = 2;
pub const RX_QUEUE_IDX: u16 = 0;
pub const TX_QUEUE_IDX: u16 = 1;

pub const TX_POLL_SPINS: usize = 2_000_000;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VirtqDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

pub(crate) const fn used_offset_for(qsize: u16) -> usize {
    let q = qsize as usize;
    let desc_and_avail = q * 16 + 6 + q * 2;
    (desc_and_avail + (PAGE_SIZE as usize - 1)) & !(PAGE_SIZE as usize - 1)
}
