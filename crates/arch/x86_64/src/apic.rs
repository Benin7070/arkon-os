//! `x86_64` xAPIC (Local APIC) timer, EOI, and cross-CPU IPI controller.

use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

use hal::addr::{PhysAddr, VirtAddr};
use hal::mem::{FrameSource, PhysFrame, PhysMemory};
use hal::paging::{PageFlags, PageMapper};
use hal::task::MAX_CPUS;

use crate::cpu::{inb, outb, read_msr, write_msr};
use crate::pic;

const IA32_APIC_BASE: u32 = 0x1B;
const APIC_GLOBAL_ENABLE: u64 = 1 << 11;

pub const LAPIC_MMIO_VIRT: u64 = 0xFFFF_FF80_0100_0000;
pub const TIMER_VECTOR: u8 = 32;
pub const IPI_RESCHEDULE_VECTOR: u8 = 0xF0;
pub const IPI_TLB_VECTOR: u8 = 0xF1;
pub const SPURIOUS_VECTOR: u8 = 0xFF;

const REG_ID: usize = 0x020;
const REG_TPR: usize = 0x080;
const REG_EOI: usize = 0x0B0;
const REG_SVR: usize = 0x0F0;
const REG_ICR_LOW: usize = 0x300;
const REG_ICR_HIGH: usize = 0x310;
const REG_LVT_TIMER: usize = 0x320;
const REG_TIMER_INIT: usize = 0x380;
const REG_TIMER_CURR: usize = 0x390;
const REG_TIMER_DIV: usize = 0x3E0;

static APIC_READY: AtomicBool = AtomicBool::new(false);
static ONLINE_CPUS: AtomicUsize = AtomicUsize::new(1);
static TIMER_INIT_COUNT: AtomicU32 = AtomicU32::new(1_000_000);
static TLB_ACKS: AtomicUsize = AtomicUsize::new(0);

static CPU_LAPIC_IDS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
static LAPIC_TO_CPU: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static ISA_GSI: [AtomicU8; 16] = [
    AtomicU8::new(0),
    AtomicU8::new(1),
    AtomicU8::new(2),
    AtomicU8::new(3),
    AtomicU8::new(4),
    AtomicU8::new(5),
    AtomicU8::new(6),
    AtomicU8::new(7),
    AtomicU8::new(8),
    AtomicU8::new(9),
    AtomicU8::new(10),
    AtomicU8::new(11),
    AtomicU8::new(12),
    AtomicU8::new(13),
    AtomicU8::new(14),
    AtomicU8::new(15),
];

#[inline]
unsafe fn read_reg(offset: usize) -> u32 {
    unsafe { ptr::read_volatile((LAPIC_MMIO_VIRT as usize + offset) as *const u32) }
}

#[inline]
unsafe fn write_reg(offset: usize, val: u32) {
    unsafe { ptr::write_volatile((LAPIC_MMIO_VIRT as usize + offset) as *mut u32, val) }
}

/// Fast lock-free logical CPU index (`0..MAX_CPUS`). Returns `0` before APIC init.
#[inline]
pub fn current_cpu_id() -> usize {
    if !APIC_READY.load(Ordering::Acquire) {
        return 0;
    }
    let lapic_id = unsafe { (read_reg(REG_ID) >> 24) as usize } & 0xFF;
    (LAPIC_TO_CPU[lapic_id].load(Ordering::Relaxed) as usize).min(MAX_CPUS - 1)
}

/// Number of currently active CPUs (`1..=MAX_CPUS`).
#[inline]
pub fn cpu_count() -> usize {
    ONLINE_CPUS.load(Ordering::Acquire)
}

/// Return the physical Local APIC ID mapped to logical `cpu_id`.
#[inline]
pub fn lapic_id_of(cpu_id: usize) -> u32 {
    CPU_LAPIC_IDS
        .get(cpu_id)
        .map_or(0, |a| a.load(Ordering::Relaxed))
}

/// Record a discovered CPU slot (`cpu_id` <-> `lapic_id`).
pub fn register_cpu(cpu_id: usize, lapic_id: u32) {
    if cpu_id < MAX_CPUS && (lapic_id as usize) < 256 {
        CPU_LAPIC_IDS[cpu_id].store(lapic_id, Ordering::Release);
        LAPIC_TO_CPU[lapic_id as usize].store(cpu_id as u8, Ordering::Release);
    }
}

/// Mark total online CPU count once APs come online.
pub fn set_online_cpus(count: usize) {
    ONLINE_CPUS.store(count.clamp(1, MAX_CPUS), Ordering::Release);
}

/// Record ISA-to-GSI mappings extracted from ACPI MADT.
pub fn set_isa_gsis(map: [u8; 16]) {
    for (idx, gsi) in map.into_iter().enumerate() {
        ISA_GSI[idx].store(gsi, Ordering::Release);
    }
}

/// Return the IOAPIC GSI corresponding to legacy ISA IRQ `irq`.
pub fn isa_gsi(irq: u8) -> u8 {
    ISA_GSI
        .get(irq as usize)
        .map_or(irq, |g| g.load(Ordering::Acquire))
}

/// Map LAPIC MMIO uncached, register BSP, calibrate periodic timer via PIT Ch2, and start it.
pub fn init_bsp<M: PageMapper, PM: PhysMemory>(
    mapper: &mut M,
    alloc: &mut impl FrameSource,
    phys_mem: &PM,
    bsp_lapic_id: u32,
    hz: u32,
) {
    let apic_msr = unsafe { read_msr(IA32_APIC_BASE) };
    let apic_phys = apic_msr & 0xFFFF_F000;
    unsafe { write_msr(IA32_APIC_BASE, apic_msr | APIC_GLOBAL_ENABLE) };

    let frame = PhysFrame::containing_address(PhysAddr::new(apic_phys));
    let flags = PageFlags::kernel_rw()
        .union(PageFlags::NO_CACHE)
        .union(PageFlags::WRITE_THROUGH)
        .union(PageFlags::GLOBAL);
    let _ = mapper.map_4k(
        VirtAddr::new(LAPIC_MMIO_VIRT),
        frame,
        flags,
        alloc,
        phys_mem,
    );

    register_cpu(0, bsp_lapic_id);
    enable_local_apic();

    let ticks = calibrate_timer_via_pit_ch2(hz);
    TIMER_INIT_COUNT.store(ticks, Ordering::Release);
    APIC_READY.store(true, Ordering::Release);

    pic::disable();
    start_local_timer(ticks);
}

/// Enable Local APIC and start the calibrated periodic timer on a secondary CPU (`cpu_id > 0`).
pub fn init_ap(cpu_id: usize, lapic_id: u32) {
    register_cpu(cpu_id, lapic_id);
    unsafe {
        let apic_msr = read_msr(IA32_APIC_BASE);
        write_msr(IA32_APIC_BASE, apic_msr | APIC_GLOBAL_ENABLE);
    }
    enable_local_apic();
    let ticks = TIMER_INIT_COUNT.load(Ordering::Acquire);
    start_local_timer(ticks);
}

fn enable_local_apic() {
    unsafe {
        write_reg(REG_TPR, 0);
        write_reg(REG_SVR, (1 << 8) | u32::from(SPURIOUS_VECTOR));
    }
}

fn start_local_timer(init_count: u32) {
    unsafe {
        write_reg(REG_TIMER_DIV, 0x03); // divide by 16
        write_reg(REG_LVT_TIMER, u32::from(TIMER_VECTOR) | (1 << 17)); // periodic
        write_reg(REG_TIMER_INIT, init_count);
    }
}

fn calibrate_timer_via_pit_ch2(hz: u32) -> u32 {
    unsafe {
        // Gate Ch2 on port 0x61 (disable speaker output bit 1, enable Ch2 gate bit 0).
        let gate = (inb(0x61) & !0x02) | 0x01;
        outb(0x61, gate & !0x01);
        outb(0x61, gate);

        // Program PIT Ch2 one-shot for ~10 ms (11932 ticks at 1.193182 MHz).
        outb(0x43, 0xB0);
        let reload: u16 = 11_932;
        outb(0x42, (reload & 0xFF) as u8);
        outb(0x42, (reload >> 8) as u8);

        write_reg(REG_TIMER_DIV, 0x03); // divide by 16
        write_reg(REG_LVT_TIMER, 1 << 16); // masked one-shot
        write_reg(REG_TIMER_INIT, u32::MAX);

        let mut spins = 0usize;
        while (inb(0x61) & 0x20) == 0 && spins < 10_000_000 {
            spins += 1;
            core::hint::spin_loop();
        }
        let curr = read_reg(REG_TIMER_CURR);
        write_reg(REG_LVT_TIMER, 1 << 16);

        let elapsed = u32::MAX.saturating_sub(curr);
        if spins >= 10_000_000 || elapsed < 1000 {
            return 1_000_000;
        }
        let target_hz = (hz.max(19)) as u64;
        ((elapsed as u64 * 100) / target_hz).max(1000) as u32
    }
}

/// Signal End-Of-Interrupt to the calling core's Local APIC.
#[inline]
pub fn eoi() {
    if APIC_READY.load(Ordering::Relaxed) {
        unsafe { write_reg(REG_EOI, 0) };
    }
}

/// Send a fixed physical IPI with `vector` to `target_lapic_id`.
pub fn send_ipi(target_lapic_id: u32, vector: u8) {
    if !APIC_READY.load(Ordering::Acquire) {
        return;
    }
    unsafe {
        let mut spins = 0usize;
        while (read_reg(REG_ICR_LOW) & (1 << 12)) != 0 && spins < 100_000 {
            spins += 1;
            core::hint::spin_loop();
        }
        write_reg(REG_ICR_HIGH, target_lapic_id << 24);
        write_reg(REG_ICR_LOW, u32::from(vector) | (1 << 14));
    }
}

/// Nudge `target_cpu` via `IPI_RESCHEDULE_VECTOR`.
pub fn send_reschedule_ipi(target_cpu: usize) {
    let online = cpu_count();
    if target_cpu < online && target_cpu != current_cpu_id() {
        send_ipi(lapic_id_of(target_cpu), IPI_RESCHEDULE_VECTOR);
    }
}

/// Broadcast a TLB shootdown IPI to all other online CPUs and wait briefly for acknowledgment.
pub fn broadcast_tlb_shootdown() {
    let online = cpu_count();
    if online <= 1 || !APIC_READY.load(Ordering::Acquire) {
        return;
    }
    let me = current_cpu_id();
    TLB_ACKS.store(0, Ordering::Release);
    let mut expected = 0usize;
    for c in 0..online {
        if c != me {
            expected += 1;
            send_ipi(lapic_id_of(c), IPI_TLB_VECTOR);
        }
    }
    let mut spins = 0usize;
    while TLB_ACKS.load(Ordering::Acquire) < expected && spins < 200_000 {
        spins += 1;
        core::hint::spin_loop();
    }
}

#[inline]
pub(crate) fn ack_tlb_shootdown() {
    TLB_ACKS.fetch_add(1, Ordering::Release);
}
