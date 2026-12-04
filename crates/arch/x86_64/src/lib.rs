#![cfg_attr(not(test), no_std)]

//! `x86_64` implementation of the [`hal`] platform contract.

pub mod cpu;
pub mod gdt;
pub mod idt;
pub mod paging;
pub mod pci;
pub mod pic;
pub mod pit;
pub mod serial;
pub mod syscall;

use hal::Platform;
use hal::mem::{FrameSource, PhysFrame, PhysMemory};
use hal::paging::MapError;
use hal::syscall::SyscallHandler;
use hal::task::{ScheduleTickHandler, TaskEntry};
use hal::trap::FaultHandler;
use paging::ActivePageMapper;
use serial::Com1;

/// `x86_64` PC platform backed by COM1 serial output.
pub struct X86_64;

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

    fn shutdown() -> ! {
        cpu::shutdown()
    }

    fn halt_forever() -> ! {
        cpu::halt_forever()
    }
}
