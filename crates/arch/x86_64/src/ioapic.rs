//! Minimal `x86_64` I/O APIC MMIO driver for routing external PCI/ISA IRQs across SMP.

use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use hal::addr::{PhysAddr, VirtAddr};
use hal::mem::{FrameSource, PhysFrame, PhysMemory};
use hal::paging::{PageFlags, PageMapper};

pub const IOAPIC_MMIO_VIRT: u64 = 0xFFFF_FF80_0100_1000;
const REG_ID_VER: u32 = 0x01;
const REG_REDIR_BASE: u32 = 0x10;
const FLAG_MASK: u32 = 1 << 16;
const FLAG_LEVEL_LOW: u32 = (1 << 15) | (1 << 13);

static IOAPIC_READY: AtomicBool = AtomicBool::new(false);

#[inline]
unsafe fn read_ioapic(reg: u32) -> u32 {
    unsafe {
        ptr::write_volatile(IOAPIC_MMIO_VIRT as *mut u32, reg);
        ptr::read_volatile((IOAPIC_MMIO_VIRT + 0x10) as *const u32)
    }
}

#[inline]
unsafe fn write_ioapic(reg: u32, val: u32) {
    unsafe {
        ptr::write_volatile(IOAPIC_MMIO_VIRT as *mut u32, reg);
        ptr::write_volatile((IOAPIC_MMIO_VIRT + 0x10) as *mut u32, val);
    }
}

/// Map the I/O APIC MMIO page uncached and mask all redirection entries cleanly.
pub fn init<M: PageMapper, PM: PhysMemory>(
    mapper: &mut M,
    alloc: &mut impl FrameSource,
    phys_mem: &PM,
    ioapic_phys: u64,
) {
    let frame = PhysFrame::containing_address(PhysAddr::new(ioapic_phys));
    let flags = PageFlags::kernel_rw()
        .union(PageFlags::NO_CACHE)
        .union(PageFlags::WRITE_THROUGH)
        .union(PageFlags::GLOBAL);
    if mapper
        .map_4k(
            VirtAddr::new(IOAPIC_MMIO_VIRT),
            frame,
            flags,
            alloc,
            phys_mem,
        )
        .is_err()
    {
        return;
    }

    let max_redir = unsafe { ((read_ioapic(REG_ID_VER) >> 16) & 0xFF) + 1 };
    for gsi in 0..max_redir.min(24) {
        unsafe {
            write_ioapic(REG_REDIR_BASE + gsi * 2, FLAG_MASK | (48 + gsi));
            write_ioapic(REG_REDIR_BASE + gsi * 2 + 1, 0);
        }
    }
    IOAPIC_READY.store(true, Ordering::Release);
}

/// Route and unmask Global System Interrupt `gsi` to IDT `vector` on `dest_lapic_id`.
pub fn route_gsi(gsi: u8, vector: u8, dest_lapic_id: u32, level_low: bool) {
    if !IOAPIC_READY.load(Ordering::Acquire) || gsi >= 24 {
        return;
    }
    let trigger = if level_low { FLAG_LEVEL_LOW } else { 0 };
    let low = u32::from(vector) | trigger;
    let high = dest_lapic_id << 24;
    let reg = REG_REDIR_BASE + u32::from(gsi) * 2;
    unsafe {
        write_ioapic(reg + 1, high);
        write_ioapic(reg, low);
    }
}
