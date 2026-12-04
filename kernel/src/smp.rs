//! Symmetric multiprocessing (SMP) AP bring-up and BSP interrupt controller init.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use hal::Platform;
use hal::addr::PhysAddr;
use hal::mem::{HhdmOffset, HhdmPhysMemory, PhysFrame};
use hal::task::MAX_CPUS;

use crate::{CurrentPlatform, kprintln, runtime};

static KERNEL_CR3_PHYS: AtomicU64 = AtomicU64::new(0);
static AP_ONLINE: AtomicUsize = AtomicUsize::new(1);
static SMP_RELEASE: AtomicBool = AtomicBool::new(false);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" fn ap_entry(cpu: &limine::mp::Cpu) -> ! {
    let packed = cpu.extra.load(Ordering::Acquire);
    let cpu_id = (packed & 0xFF) as usize;
    let cr3_phys = KERNEL_CR3_PHYS.load(Ordering::Acquire);
    if cr3_phys != 0 {
        let root = PhysFrame::containing_address(PhysAddr::new(cr3_phys));
        // SAFETY: `KERNEL_CR3_PHYS` holds BSP's initialized shared kernel page table root.
        unsafe { CurrentPlatform::switch_address_space(root) };
    }
    arch_x86_64::X86_64::init_ap_core(cpu_id, cpu.lapic_id);
    runtime::init_ap_idle(cpu_id);
    AP_ONLINE.fetch_add(1, Ordering::Release);

    while !SMP_RELEASE.load(Ordering::Acquire) {
        CurrentPlatform::cpu_relax();
    }
    CurrentPlatform::enable_interrupts();
    loop {
        CurrentPlatform::wait_for_interrupt();
    }
}

/// Initialize BSP LAPIC/IOAPIC before driver probing.
pub fn init_bsp_interrupts(hhdm_off: HhdmOffset, rsdp_addr: usize, bsp_lapic: u32, timer_hz: u32) {
    #[cfg(target_arch = "x86_64")]
    runtime::with_memory(|mem| {
        let phys = HhdmPhysMemory(mem.hhdm);
        arch_x86_64::X86_64::init_apic_bsp(
            &mut mem.mapper,
            &mut mem.frames,
            &phys,
            hhdm_off,
            rsdp_addr,
            bsp_lapic,
            timer_hz,
        );
    });
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (hhdm_off, rsdp_addr, bsp_lapic, timer_hz);
}

/// Bring up secondary application processors via Limine's MP protocol.
pub fn boot_application_processors(
    mp_resp: Option<&limine::response::MpResponse>,
    bsp_lapic: u32,
    timer_hz: u32,
) {
    #[cfg(target_arch = "x86_64")]
    if let Some(mp) = mp_resp {
        let cpus = mp.cpus();
        let kroot = CurrentPlatform::current_address_space()
            .start_address()
            .as_u64();
        KERNEL_CR3_PHYS.store(kroot, Ordering::Release);
        let mut total = 1usize;
        let mut next_cpu_idx = 1usize;
        for cpu in cpus {
            if cpu.lapic_id == bsp_lapic || next_cpu_idx >= MAX_CPUS {
                continue;
            }
            cpu.extra.store(next_cpu_idx as u64, Ordering::Release);
            cpu.goto_address.write(ap_entry);
            next_cpu_idx += 1;
            total += 1;
        }
        let mut spins = 0usize;
        while AP_ONLINE.load(Ordering::Acquire) < total && spins < 5_000_000 {
            spins += 1;
            CurrentPlatform::cpu_relax();
        }
        let online = AP_ONLINE.load(Ordering::Acquire);
        arch_x86_64::X86_64::set_online_cpus(online);
        SMP_RELEASE.store(true, Ordering::Release);
        kprintln!(
            "[smp]  {online}/{total} CPU core(s) online (LAPIC timer {timer_hz} Hz, IOAPIC active)",
        );
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (mp_resp, bsp_lapic, timer_hz);
}
