//! `x86_64` Interrupt Descriptor Table (IDT), exception dispatch, and IRQ/yield trapping.

use core::arch::{asm, naked_asm};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicUsize, Ordering};
use hal::task::{ScheduleTickHandler, TaskEntry};
use hal::trap::{FaultHandler, FaultInfo};

use crate::cpu::{halt_forever, read_cr2};
use crate::gdt::{
    DOUBLE_FAULT_IST_INDEX, KERNEL_CODE_SEL, KERNEL_DATA_SEL, USER_CODE_SEL, USER_DATA_SEL,
};
use crate::pic;
use crate::syscall::{SYSCALL_TRAP_VECTOR, dispatch_syscall};

const IDT_ENTRIES: usize = 256;
const GATE_INTERRUPT_64: u8 = 0x8E;
const YIELD_VECTOR: usize = 0x80;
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

#[unsafe(naked)]
pub(crate) extern "C" fn common_trap_stub() {
    naked_asm!(
        "push rax",
        "push rbx",
        "push rcx",
        "push rdx",
        "push rsi",
        "push rdi",
        "push rbp",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov rdi, rsp",
        "mov rbp, rsp",
        "and rsp, -16",
        "call {dispatch}",
        "mov rsp, rax",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rbp",
        "pop rdi",
        "pop rsi",
        "pop rdx",
        "pop rcx",
        "pop rbx",
        "pop rax",
        "add rsp, 16",
        "iretq",
        dispatch = sym trap_dispatch,
    );
}

macro_rules! trap_no_err {
    ($name:ident, $vec:expr) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            naked_asm!(
                "push 0",
                "push {vec}",
                "jmp {common}",
                vec = const $vec,
                common = sym common_trap_stub,
            );
        }
    };
}

macro_rules! trap_with_err {
    ($name:ident, $vec:expr) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            naked_asm!(
                "push {vec}",
                "jmp {common}",
                vec = const $vec,
                common = sym common_trap_stub,
            );
        }
    };
}

trap_no_err!(exc_0, 0);
trap_no_err!(exc_1, 1);
trap_no_err!(exc_2, 2);
trap_no_err!(exc_3, 3);
trap_no_err!(exc_4, 4);
trap_no_err!(exc_5, 5);
trap_no_err!(exc_6, 6);
trap_no_err!(exc_7, 7);
trap_with_err!(exc_8, 8);
trap_no_err!(exc_9, 9);
trap_with_err!(exc_10, 10);
trap_with_err!(exc_11, 11);
trap_with_err!(exc_12, 12);
trap_with_err!(exc_13, 13);
trap_with_err!(exc_14, 14);
trap_no_err!(exc_15, 15);
trap_no_err!(exc_16, 16);
trap_with_err!(exc_17, 17);
trap_no_err!(exc_18, 18);
trap_no_err!(exc_19, 19);
trap_no_err!(exc_20, 20);
trap_with_err!(exc_21, 21);
trap_no_err!(exc_22, 22);
trap_no_err!(exc_23, 23);
trap_no_err!(exc_24, 24);
trap_no_err!(exc_25, 25);
trap_no_err!(exc_26, 26);
trap_no_err!(exc_27, 27);
trap_no_err!(exc_28, 28);
trap_with_err!(exc_29, 29);
trap_with_err!(exc_30, 30);
trap_no_err!(exc_31, 31);

trap_no_err!(irq_0, 32);
trap_no_err!(irq_1, 33);
trap_no_err!(irq_2, 34);
trap_no_err!(irq_3, 35);
trap_no_err!(irq_4, 36);
trap_no_err!(irq_5, 37);
trap_no_err!(irq_6, 38);
trap_no_err!(irq_7, 39);
trap_no_err!(irq_8, 40);
trap_no_err!(irq_9, 41);
trap_no_err!(irq_10, 42);
trap_no_err!(irq_11, 43);
trap_no_err!(irq_12, 44);
trap_no_err!(irq_13, 45);
trap_no_err!(irq_14, 46);
trap_no_err!(irq_15, 47);

trap_no_err!(yield_trap, 0x80);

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

extern "C" fn trap_dispatch(frame_rsp: usize) -> usize {
    // SAFETY: `frame_rsp` points to the `TrapFrame` pushed by `common_trap_stub`.
    let frame = unsafe { &mut *(frame_rsp as *mut TrapFrame) };
    let vec = frame.vector as usize;

    if vec == 32 {
        pic::send_eoi(0);
        return invoke_tick_handler(frame_rsp, true);
    }
    if (33..=47).contains(&vec) {
        pic::send_eoi((vec - 32) as u8);
        return frame_rsp;
    }
    if vec == YIELD_VECTOR {
        return invoke_tick_handler(frame_rsp, false);
    }
    if vec as u64 == SYSCALL_TRAP_VECTOR {
        let ret = dispatch_syscall(frame.rax, frame.rdi, frame.rsi, frame.rdx);
        frame.rax = ret as u64;
        return frame_rsp;
    }

    let vector = vec as u8;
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

/// Register the preemptive/yield context-switch callback.
pub fn register_tick_handler(handler: ScheduleTickHandler) {
    TICK_HANDLER.store(handler as usize, Ordering::Release);
}

unsafe fn write_initial_frame(frame_sp: usize, rip: u64, rsp: u64, cs: u16, ss: u16, arg: usize) {
    unsafe {
        let frame_ptr = frame_sp as *mut TrapFrame;
        frame_ptr.write(TrapFrame {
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

/// Build an initial `TrapFrame` on `stack_top` so `iretq` enters `entry(arg)` with `IF=1`.
///
/// # Safety
/// `stack_top` must be 16-byte aligned and backed by writable memory below it.
pub unsafe fn prepare_task_stack(stack_top: usize, entry: TaskEntry, arg: usize) -> usize {
    let aligned_top = stack_top & !0xF;
    // Push dummy return address so `rsp % 16 == 8` on entry per SysV ABI.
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

/// Build an initial Ring 3 `TrapFrame` on `kernel_stack_top` targeting `user_entry` / `user_stack_top`.
///
/// # Safety
/// `kernel_stack_top` must be 16-byte aligned and backed by writable kernel stack memory.
pub unsafe fn prepare_user_stack(
    kernel_stack_top: usize,
    user_entry: usize,
    user_stack_top: usize,
    arg: usize,
) -> usize {
    let aligned_kstack = kernel_stack_top & !0xF;
    let frame_sp = aligned_kstack - size_of::<TrapFrame>();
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

/// Install exception, PIC IRQ (`32..=47`), and yield (`0x80`) gates and load `IDTR`.
pub fn init(fault_handler: FaultHandler) {
    FAULT_HANDLER.store(fault_handler as usize, Ordering::Release);

    let exc_stubs: [extern "C" fn(); 32] = [
        exc_0, exc_1, exc_2, exc_3, exc_4, exc_5, exc_6, exc_7, exc_8, exc_9, exc_10, exc_11,
        exc_12, exc_13, exc_14, exc_15, exc_16, exc_17, exc_18, exc_19, exc_20, exc_21, exc_22,
        exc_23, exc_24, exc_25, exc_26, exc_27, exc_28, exc_29, exc_30, exc_31,
    ];
    let irq_stubs: [extern "C" fn(); 16] = [
        irq_0, irq_1, irq_2, irq_3, irq_4, irq_5, irq_6, irq_7, irq_8, irq_9, irq_10, irq_11,
        irq_12, irq_13, irq_14, irq_15,
    ];

    unsafe {
        let idt = &mut *IDT.0.get();
        for (vec, stub) in exc_stubs.into_iter().enumerate() {
            let ist = if vec == 8 { DOUBLE_FAULT_IST_INDEX } else { 0 };
            idt.0[vec] = IdtEntry::new(stub as *const () as usize, ist);
        }
        for (irq, stub) in irq_stubs.into_iter().enumerate() {
            idt.0[32 + irq] = IdtEntry::new(stub as *const () as usize, 0);
        }
        idt.0[YIELD_VECTOR] = IdtEntry::new(yield_trap as *const () as usize, 0);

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
