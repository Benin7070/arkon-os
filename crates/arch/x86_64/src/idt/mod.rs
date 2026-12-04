//! `x86_64` Interrupt Descriptor Table (IDT), SMP trap dispatch, and hardware IRQ routing.

mod stubs;

use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicUsize, Ordering};

use hal::task::{PostSwitchHandler, ScheduleTickHandler, TaskEntry};
use hal::trap::{FaultHandler, FaultInfo};

use crate::apic::{self, IPI_RESCHEDULE_VECTOR, IPI_TLB_VECTOR, SPURIOUS_VECTOR, TIMER_VECTOR};
use crate::cpu::{halt_forever, read_cr2};
use crate::gdt::{
    DOUBLE_FAULT_IST_INDEX, KERNEL_CODE_SEL, KERNEL_DATA_SEL, USER_CODE_SEL, USER_DATA_SEL,
};
use crate::paging::ActivePageMapper;
use crate::pic;
use crate::syscall::{SYSCALL_TRAP_VECTOR, dispatch_syscall};

pub(crate) use stubs::common_trap_stub;

const IDT_ENTRIES: usize = 256;
const GATE_INTERRUPT_64: u8 = 0x8E;
const YIELD_VECTOR: usize = 0x80;
pub const IRQ_IOAPIC_BASE: usize = 48;
pub const MAX_GSI_HANDLERS: usize = 24;
const RFLAGS_INTERRUPT_ENABLE: u64 = 0x202;

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

#[repr(C)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

impl IdtEntry {
    const fn missing() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            reserved: 0,
        }
    }

    fn new(handler: usize, ist: u8) -> Self {
        let addr = handler as u64;
        Self {
            offset_low: addr as u16,
            selector: KERNEL_CODE_SEL,
            ist,
            type_attr: GATE_INTERRUPT_64,
            offset_mid: (addr >> 16) as u16,
            offset_high: (addr >> 32) as u32,
            reserved: 0,
        }
    }
}

#[repr(C, align(16))]
struct IdtTable([IdtEntry; IDT_ENTRIES]);

#[repr(C, packed)]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

#[repr(C)]
struct TrapFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    vector: u64,
    error_code: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

static IDT: SyncCell<IdtTable> = SyncCell(UnsafeCell::new(IdtTable(
    [IdtEntry::missing(); IDT_ENTRIES],
)));
static FAULT_HANDLER: AtomicUsize = AtomicUsize::new(0);
static TICK_HANDLER: AtomicUsize = AtomicUsize::new(0);
static POST_SWITCH_HANDLER: AtomicUsize = AtomicUsize::new(0);
static GSI_HANDLERS: [AtomicUsize; MAX_GSI_HANDLERS] =
    [const { AtomicUsize::new(0) }; MAX_GSI_HANDLERS];

const fn has_error_code(vector: u8) -> bool {
    matches!(vector, 8 | 10 | 11 | 12 | 13 | 14 | 17 | 21 | 29 | 30)
}

const fn exception_name(vector: u8) -> &'static str {
    match vector {
        0 => "#DE Divide Error",
        1 => "#DB Debug",
        2 => "NMI Interrupt",
        3 => "#BP Breakpoint",
        4 => "#OF Overflow",
        5 => "#BR BOUND Range Exceeded",
        6 => "#UD Invalid Opcode",
        7 => "#NM Device Not Available",
        8 => "#DF Double Fault",
        9 => "Coprocessor Segment Overrun",
        10 => "#TS Invalid TSS",
        11 => "#NP Segment Not Present",
        12 => "#SS Stack-Segment Fault",
        13 => "#GP General Protection Fault",
        14 => "#PF Page Fault",
        16 => "#MF x87 Floating-Point Exception",
        17 => "#AC Alignment Check",
        18 => "#MC Machine Check",
        19 => "#XM SIMD Floating-Point Exception",
        20 => "#VE Virtualization Exception",
        21 => "#CP Control Protection Exception",
        28 => "#HV Hypervisor Injection Exception",
        29 => "#VC VMM Communication Exception",
        30 => "#SX Security Exception",
        _ => "Reserved CPU Exception",
    }
}

extern "C" fn post_switch_hook() {
    let raw = POST_SWITCH_HANDLER.load(Ordering::Acquire);
    if raw != 0 {
        let handler: PostSwitchHandler = unsafe { core::mem::transmute(raw) };
        handler();
    }
}

extern "C" fn trap_dispatch(frame_rsp: usize) -> usize {
    let frame = unsafe { &mut *(frame_rsp as *mut TrapFrame) };
    let vec = frame.vector as usize;

    if vec == usize::from(TIMER_VECTOR) {
        apic::eoi();
        pic::send_eoi(0);
        return invoke_tick_handler(frame_rsp, true);
    }
    if (33..=47).contains(&vec) {
        let irq = (vec - 32) as u8;
        invoke_gsi_handler(irq);
        pic::send_eoi(irq);
        apic::eoi();
        return frame_rsp;
    }
    if (IRQ_IOAPIC_BASE..IRQ_IOAPIC_BASE + MAX_GSI_HANDLERS).contains(&vec) {
        let gsi = (vec - IRQ_IOAPIC_BASE) as u8;
        invoke_gsi_handler(gsi);
        apic::eoi();
        return frame_rsp;
    }
    if vec == YIELD_VECTOR {
        return invoke_tick_handler(frame_rsp, false);
    }
    if vec == usize::from(IPI_RESCHEDULE_VECTOR) {
        apic::eoi();
        return invoke_tick_handler(frame_rsp, false);
    }
    if vec == usize::from(IPI_TLB_VECTOR) {
        let root = ActivePageMapper::current_root();
        unsafe { ActivePageMapper::switch_root(root) };
        apic::ack_tlb_shootdown();
        apic::eoi();
        return frame_rsp;
    }
    if vec == usize::from(SPURIOUS_VECTOR) {
        return frame_rsp;
    }
    if vec as u64 == SYSCALL_TRAP_VECTOR {
        let ret = dispatch_syscall(frame.rax, frame.rdi, frame.rsi, frame.rdx);
        frame.rax = ret as u64;
        return frame_rsp;
    }

    dispatch_exception(frame, frame_rsp)
}

fn dispatch_exception(frame: &TrapFrame, frame_rsp: usize) -> usize {
    let vector = frame.vector as u8;
    let recoverable = vector == 3;
    let from_user = (frame.cs & 0x3) == 3;
    let info = FaultInfo {
        vector,
        name: exception_name(vector),
        recoverable,
        from_user,
        instruction_ptr: frame.rip,
        stack_ptr: frame.rsp,
        error_code: has_error_code(vector).then_some(frame.error_code),
        fault_addr: (vector == 14).then_some(read_cr2()),
        flags: frame.rflags,
    };

    let raw_handler = FAULT_HANDLER.load(Ordering::Acquire);
    let override_sp = if raw_handler != 0 {
        let handler: FaultHandler = unsafe { core::mem::transmute(raw_handler) };
        handler(&info, frame_rsp)
    } else {
        None
    };
    if let Some(next_sp) = override_sp {
        return next_sp;
    }
    if !recoverable {
        halt_forever();
    }
    frame_rsp
}

fn invoke_tick_handler(frame_rsp: usize, from_timer: bool) -> usize {
    let raw = TICK_HANDLER.load(Ordering::Acquire);
    if raw == 0 {
        return frame_rsp;
    }
    let handler: ScheduleTickHandler = unsafe { core::mem::transmute(raw) };
    handler(frame_rsp, from_timer)
}

fn invoke_gsi_handler(gsi: u8) {
    if let Some(slot) = GSI_HANDLERS.get(gsi as usize) {
        let raw = slot.load(Ordering::Acquire);
        if raw != 0 {
            let handler: fn(u8) = unsafe { core::mem::transmute(raw) };
            handler(gsi);
        }
    }
}

pub fn register_tick_handler(handler: ScheduleTickHandler) {
    TICK_HANDLER.store(handler as usize, Ordering::Release);
}

pub fn register_post_switch_handler(handler: PostSwitchHandler) {
    POST_SWITCH_HANDLER.store(handler as usize, Ordering::Release);
}

pub fn register_irq_handler(gsi: u8, handler: fn(u8)) {
    if let Some(slot) = GSI_HANDLERS.get(gsi as usize) {
        slot.store(handler as usize, Ordering::Release);
    }
}

unsafe fn write_initial_frame(frame_sp: usize, rip: u64, rsp: u64, cs: u16, ss: u16, arg: usize) {
    unsafe {
        (frame_sp as *mut TrapFrame).write(TrapFrame {
            r15: 0,
            r14: 0,
            r13: 0,
            r12: 0,
            r11: 0,
            r10: 0,
            r9: 0,
            r8: 0,
            rbp: 0,
            rdi: arg as u64,
            rsi: 0,
            rdx: 0,
            rcx: 0,
            rbx: 0,
            rax: 0,
            vector: 32,
            error_code: 0,
            rip,
            cs: cs as u64,
            rflags: RFLAGS_INTERRUPT_ENABLE,
            rsp,
            ss: ss as u64,
        });
    }
}

/// # Safety
/// `stack_top` must be 16-byte aligned and backed by writable memory below it.
pub unsafe fn prepare_task_stack(stack_top: usize, entry: TaskEntry, arg: usize) -> usize {
    let aligned_top = stack_top & !0xF;
    let task_rsp = aligned_top - size_of::<u64>();
    let frame_sp = task_rsp - size_of::<TrapFrame>();
    unsafe {
        (task_rsp as *mut u64).write(0);
        write_initial_frame(
            frame_sp,
            entry as *const () as usize as u64,
            task_rsp as u64,
            KERNEL_CODE_SEL,
            KERNEL_DATA_SEL,
            arg,
        );
    }
    frame_sp
}

/// # Safety
/// `kernel_stack_top` must be 16-byte aligned and backed by writable kernel stack memory.
pub unsafe fn prepare_user_stack(
    kernel_stack_top: usize,
    user_entry: usize,
    user_stack_top: usize,
    arg: usize,
) -> usize {
    let frame_sp = (kernel_stack_top & !0xF) - size_of::<TrapFrame>();
    unsafe {
        write_initial_frame(
            frame_sp,
            user_entry as u64,
            user_stack_top as u64,
            USER_CODE_SEL,
            USER_DATA_SEL,
            arg,
        );
    }
    frame_sp
}

/// Populate the shared IDT with exceptions, PIC/IOAPIC IRQs, IPIs, and load `IDTR`.
pub fn init(fault_handler: FaultHandler) {
    FAULT_HANDLER.store(fault_handler as usize, Ordering::Release);
    unsafe {
        let idt = &mut *IDT.0.get();
        for (vec, stub) in stubs::exc_table().into_iter().enumerate() {
            let ist = if vec == 8 { DOUBLE_FAULT_IST_INDEX } else { 0 };
            idt.0[vec] = IdtEntry::new(stub as *const () as usize, ist);
        }
        for (irq, stub) in stubs::pic_table().into_iter().enumerate() {
            idt.0[32 + irq] = IdtEntry::new(stub as *const () as usize, 0);
        }
        for (gsi, stub) in stubs::gsi_table().into_iter().enumerate() {
            idt.0[IRQ_IOAPIC_BASE + gsi] = IdtEntry::new(stub as *const () as usize, 0);
        }
        idt.0[YIELD_VECTOR] = IdtEntry::new(stubs::yield_trap as *const () as usize, 0);
        idt.0[usize::from(IPI_RESCHEDULE_VECTOR)] =
            IdtEntry::new(stubs::ipi_resched as *const () as usize, 0);
        idt.0[usize::from(IPI_TLB_VECTOR)] = IdtEntry::new(stubs::ipi_tlb as *const () as usize, 0);
        idt.0[usize::from(SPURIOUS_VECTOR)] =
            IdtEntry::new(stubs::apic_spurious as *const () as usize, 0);
    }
    load_idt();
}

/// Load the shared `IDTR` onto the calling secondary CPU (`AP`).
pub fn load_idt() {
    unsafe {
        let idtr = DescriptorTablePointer {
            limit: (size_of::<IdtTable>() - 1) as u16,
            base: IDT.0.get() as u64,
        };
        asm!("lidt [{idtr}]", idtr = in(reg) &idtr, options(readonly, nostack, preserves_flags));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn dummy_entry(_arg: usize) -> ! {
        panic!("dummy entry")
    }

    #[test]
    fn prepares_sysv_aligned_task_trap_frame() {
        let mut stack = [0u64; 256];
        let top = unsafe { stack.as_mut_ptr().add(256) as usize } & !0xF;
        let frame_sp = unsafe { prepare_task_stack(top, dummy_entry, 0x42) };
        let frame = unsafe { &*(frame_sp as *const TrapFrame) };
        assert_eq!(frame.rdi, 0x42);
        assert_eq!(frame.rip, dummy_entry as *const () as usize as u64);
        assert_eq!(frame.cs, KERNEL_CODE_SEL as u64);
        assert_eq!(frame.ss, KERNEL_DATA_SEL as u64);
        assert_eq!(frame.rflags, RFLAGS_INTERRUPT_ENABLE);
        assert_eq!(frame.rsp % 16, 8);
    }
}
