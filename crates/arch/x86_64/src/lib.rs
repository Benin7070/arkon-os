#![cfg_attr(not(test), no_std)]

//! `x86_64` implementation of the [`hal`] platform contract with APIC/IOAPIC & SMP support.

pub mod acpi;
pub mod apic;
pub mod cpu;
pub mod gdt;
pub mod idt;
pub mod ioapic;
pub mod paging;
pub mod pci;
pub mod pic;
pub mod pit;
pub mod serial;
pub mod syscall;

use hal::Platform;
use hal::mem::{FrameSource, HhdmOffset, PhysFrame, PhysMemory};
use hal::paging::MapError;
use hal::syscall::SyscallHandler;
use hal::task::{PostSwitchHandler, ScheduleTickHandler, TaskEntry};
use hal::trap::FaultHandler;
use paging::ActivePageMapper;
use serial::Com1;

/// `x86_64` PC platform backed by COM1 serial, Local APIC/IOAPIC, and SMP cores.
pub struct X86_64;

impl X86_64 {
    /// Initialize BSP Local APIC timer and ACPI/IOAPIC controller once memory runtime is up.
    pub fn init_apic_bsp<PM: PhysMemory>(
        mapper: &mut ActivePageMapper,
        alloc: &mut impl FrameSource,
        phys_mem: &PM,
        hhdm: HhdmOffset,
        rsdp_addr: usize,
        bsp_lapic_id: u32,
        hz: u32,
    ) {
        let madt = acpi::parse_madt(mapper, alloc, phys_mem, hhdm, rsdp_addr);
        apic::set_isa_gsis(madt.isa_gsi);
        ioapic::init(mapper, alloc, phys_mem, madt.ioapic_phys);
        apic::init_bsp(mapper, alloc, phys_mem, bsp_lapic_id, hz);
    }

    /// Initialize an Application Processor (`cpu_id > 0`) with per-CPU GDT/TSS/IDT/Syscall/LAPIC.
    pub fn init_ap_core(cpu_id: usize, lapic_id: u32) {
        cpu::ensure_nxe_enabled();
        gdt::init_cpu(cpu_id);
        idt::load_idt();
        syscall::init_cpu(cpu_id);
        apic::init_ap(cpu_id, lapic_id);
    }

    /// Update total online CPU count visible to `Platform::cpu_count` and IPI broadcast.
    pub fn set_online_cpus(count: usize) {
        apic::set_online_cpus(count);
    }

    /// Route an external PCI device INTx (`dev`, `pin`, `irq_line`) via IOAPIC to BSP.
    pub fn route_pci_irq(pci_dev: u8, irq_pin: u8, irq_line: u8) -> u8 {
        let bsp_lapic = apic::lapic_id_of(0);
        // On QEMU q35 (ICH9), PCI INTx swizzles onto IOAPIC GSIs 16..=19; also route legacy line if <16.
        let pin_gsi = if irq_pin > 0 {
            16 + ((pci_dev.wrapping_add(irq_pin - 1)) & 3)
        } else {
            16
        };
        ioapic::route_gsi(
            pin_gsi,
            (idt::IRQ_IOAPIC_BASE + pin_gsi as usize) as u8,
            bsp_lapic,
            true,
        );
        if irq_line < 16 {
            ioapic::route_gsi(
                irq_line,
                (idt::IRQ_IOAPIC_BASE + irq_line as usize) as u8,
                bsp_lapic,
                true,
            );
        }
        pin_gsi
    }
}

impl Platform for X86_64 {
    type Console = Com1;
    type Mapper = ActivePageMapper;

    fn arch_name() -> &'static str {
        "x86_64"
    }

    fn console() -> Self::Console {
        Com1::new()
    }

    fn active_page_mapper() -> Self::Mapper {
        ActivePageMapper::from_current()
    }

    fn init_cpu(fault_handler: FaultHandler) {
        cpu::ensure_nxe_enabled();
        gdt::init();
        idt::init(fault_handler);
    }

    fn init_syscalls(handler: SyscallHandler) {
        syscall::init(handler);
    }

    fn create_user_address_space<M: PhysMemory>(
        alloc: &mut impl FrameSource,
        phys_mem: &M,
    ) -> Result<PhysFrame, MapError> {
        let template = ActivePageMapper::current_root();
        ActivePageMapper::create_user_root_from(template, alloc, phys_mem)
    }

    fn destroy_user_address_space<M: PhysMemory>(
        root: PhysFrame,
        phys_mem: &M,
        free_frame: &mut dyn FnMut(PhysFrame),
    ) {
        ActivePageMapper::destroy_user_root(root, phys_mem, free_frame);
    }

    fn current_address_space() -> PhysFrame {
        ActivePageMapper::current_root()
    }

    unsafe fn switch_address_space(root: PhysFrame) {
        unsafe { ActivePageMapper::switch_root(root) };
    }

    fn set_kernel_stack_top(stack_top: u64) {
        syscall::set_kernel_stack_top(stack_top);
    }

    unsafe fn prepare_user_stack(
        kernel_stack_top: usize,
        user_entry: usize,
        user_stack_top: usize,
        arg: usize,
    ) -> usize {
        unsafe { idt::prepare_user_stack(kernel_stack_top, user_entry, user_stack_top, arg) }
    }

    fn init_timer(hz: u32, tick_handler: ScheduleTickHandler) {
        idt::register_tick_handler(tick_handler);
        pic::init();
        pit::init(hz);
    }

    unsafe fn prepare_task_stack(stack_top: usize, entry: TaskEntry, arg: usize) -> usize {
        unsafe { idt::prepare_task_stack(stack_top, entry, arg) }
    }

    fn yield_now() {
        cpu::yield_now();
    }

    fn enable_interrupts() {
        cpu::enable_interrupts();
    }

    fn disable_interrupts() {
        cpu::disable_interrupts();
    }

    fn interrupts_enabled() -> bool {
        cpu::interrupts_enabled()
    }

    fn trigger_breakpoint() {
        cpu::breakpoint();
    }

    fn trigger_invalid_opcode() -> ! {
        cpu::invalid_opcode()
    }

    fn wait_for_interrupt() {
        cpu::wait_for_interrupt();
    }

    fn cpu_id() -> usize {
        apic::current_cpu_id()
    }

    fn cpu_count() -> usize {
        apic::cpu_count()
    }

    fn register_post_switch_handler(handler: PostSwitchHandler) {
        idt::register_post_switch_handler(handler);
    }

    fn register_irq_handler(irq: u8, handler: fn(u8)) {
        let gsi = if irq < 16 { apic::isa_gsi(irq) } else { irq };
        idt::register_irq_handler(gsi, handler);
    }

    fn unmask_irq(irq: u8) {
        let bsp = apic::lapic_id_of(0);
        if irq < 16 {
            let gsi = apic::isa_gsi(irq);
            ioapic::route_gsi(gsi, (idt::IRQ_IOAPIC_BASE + gsi as usize) as u8, bsp, false);
        } else {
            ioapic::route_gsi(irq, (idt::IRQ_IOAPIC_BASE + irq as usize) as u8, bsp, true);
        }
    }

    fn send_reschedule_ipi(target_cpu: usize) {
        apic::send_reschedule_ipi(target_cpu);
    }

    fn broadcast_tlb_shootdown() {
        apic::broadcast_tlb_shootdown();
    }

    fn shutdown() -> ! {
        cpu::shutdown()
    }

    fn halt_forever() -> ! {
        cpu::halt_forever()
    }
}
