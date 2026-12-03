//! `x86_64` Interrupt Descriptor Table (IDT) and CPU exception dispatch.

use core::arch::{asm, naked_asm};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicUsize, Ordering};
use hal::trap::{FaultHandler, FaultInfo};

use crate::cpu::{halt_forever, read_cr2};
use crate::gdt::{DOUBLE_FAULT_IST_INDEX, KERNEL_CODE_SEL};

const IDT_ENTRIES: usize = 256;
const GATE_INTERRUPT_64: u8 = 0x8E;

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

#[unsafe(naked)]
extern "C" fn common_exception_stub() {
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
        "mov rsp, rbp",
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
        dispatch = sym exception_dispatch,
    );
}

macro_rules! exception_no_err {
    ($name:ident, $vec:expr) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            naked_asm!(
                "push 0",
                "push {vec}",
                "jmp {common}",
                vec = const $vec,
                common = sym common_exception_stub,
            );
        }
    };
}

macro_rules! exception_with_err {
    ($name:ident, $vec:expr) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            naked_asm!(
                "push {vec}",
                "jmp {common}",
                vec = const $vec,
                common = sym common_exception_stub,
            );
        }
    };
}

exception_no_err!(exc_0, 0);
exception_no_err!(exc_1, 1);
exception_no_err!(exc_2, 2);
exception_no_err!(exc_3, 3);
exception_no_err!(exc_4, 4);
exception_no_err!(exc_5, 5);
exception_no_err!(exc_6, 6);
exception_no_err!(exc_7, 7);
exception_with_err!(exc_8, 8);
exception_no_err!(exc_9, 9);
exception_with_err!(exc_10, 10);
exception_with_err!(exc_11, 11);
exception_with_err!(exc_12, 12);
exception_with_err!(exc_13, 13);
exception_with_err!(exc_14, 14);
exception_no_err!(exc_15, 15);
exception_no_err!(exc_16, 16);
exception_with_err!(exc_17, 17);
exception_no_err!(exc_18, 18);
exception_no_err!(exc_19, 19);
exception_no_err!(exc_20, 20);
exception_with_err!(exc_21, 21);
exception_no_err!(exc_22, 22);
exception_no_err!(exc_23, 23);
exception_no_err!(exc_24, 24);
exception_no_err!(exc_25, 25);
exception_no_err!(exc_26, 26);
exception_no_err!(exc_27, 27);
exception_no_err!(exc_28, 28);
exception_with_err!(exc_29, 29);
exception_with_err!(exc_30, 30);
exception_no_err!(exc_31, 31);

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

extern "C" fn exception_dispatch(frame: &TrapFrame) {
    let vector = frame.vector as u8;
    let recoverable = vector == 3;
    let info = FaultInfo {
        vector,
        name: exception_name(vector),
        recoverable,
        instruction_ptr: frame.rip,
        stack_ptr: frame.rsp,
        error_code: has_error_code(vector).then_some(frame.error_code),
        fault_addr: (vector == 14).then_some(read_cr2()),
        flags: frame.rflags,
    };

    let raw_handler = FAULT_HANDLER.load(Ordering::Acquire);
    if raw_handler != 0 {
        let handler: FaultHandler = unsafe { core::mem::transmute(raw_handler) };
        handler(&info);
    }

    if !recoverable {
        halt_forever();
    }
}

/// Install the 32 CPU exception gates, register `fault_handler`, and load `IDTR`.
pub fn init(fault_handler: FaultHandler) {
    FAULT_HANDLER.store(fault_handler as usize, Ordering::Release);

    let stubs: [extern "C" fn(); 32] = [
        exc_0, exc_1, exc_2, exc_3, exc_4, exc_5, exc_6, exc_7, exc_8, exc_9, exc_10, exc_11,
        exc_12, exc_13, exc_14, exc_15, exc_16, exc_17, exc_18, exc_19, exc_20, exc_21, exc_22,
        exc_23, exc_24, exc_25, exc_26, exc_27, exc_28, exc_29, exc_30, exc_31,
    ];

    unsafe {
        let idt = &mut *IDT.0.get();
        for (vec, stub) in stubs.into_iter().enumerate() {
            let ist = if vec == 8 { DOUBLE_FAULT_IST_INDEX } else { 0 };
            idt.0[vec] = IdtEntry::new(stub as *const () as usize, ist);
        }

        let idtr = DescriptorTablePointer {
            limit: (size_of::<IdtTable>() - 1) as u16,
            base: IDT.0.get() as u64,
        };
        asm!("lidt [{idtr}]", idtr = in(reg) &idtr, options(readonly, nostack, preserves_flags));
    }
}
