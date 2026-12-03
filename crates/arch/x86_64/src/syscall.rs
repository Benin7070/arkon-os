//! `x86_64` `syscall` MSR configuration and fast Ring 3 -> Ring 0 entry trampoline.

use core::arch::naked_asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};
use hal::syscall::SyscallHandler;

use crate::cpu::{read_msr, write_msr};
use crate::gdt::{self, USER_CODE_SEL, USER_DATA_SEL};
use crate::idt::common_trap_stub;

const IA32_EFER: u32 = 0xC000_0080;
const IA32_STAR: u32 = 0xC000_0081;
const IA32_LSTAR: u32 = 0xC000_0082;
const IA32_FMASK: u32 = 0xC000_0084;
const IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;

const EFER_SCE: u64 = 1 << 0;
const RFLAGS_IF: u64 = 1 << 9;

/// Trap vector ID tagged onto `TrapFrame` when entering via `syscall`.
pub const SYSCALL_TRAP_VECTOR: u64 = 0x81;

#[repr(C)]
struct CpuLocal {
    kernel_rsp0: u64,
    user_rsp_scratch: u64,
}

struct SyncCpuLocal(UnsafeCell<CpuLocal>);
unsafe impl Sync for SyncCpuLocal {}

static CPU_LOCAL: SyncCpuLocal = SyncCpuLocal(UnsafeCell::new(CpuLocal {
    kernel_rsp0: 0,
    user_rsp_scratch: 0,
}));

static SYSCALL_HANDLER: AtomicUsize = AtomicUsize::new(0);

/// Update the active thread's Ring 0 kernel stack top for both interrupts (`TSS.RSP0`)
/// and `syscall` transitions (`CPU_LOCAL.kernel_rsp0`).
pub fn set_kernel_stack_top(stack_top: u64) {
    gdt::set_rsp0(stack_top);
    unsafe {
        (*CPU_LOCAL.0.get()).kernel_rsp0 = stack_top;
    }
}

/// Configure `IA32_EFER.SCE`, `STAR`, `LSTAR`, `FMASK`, and `KERNEL_GS_BASE`.
pub fn init(handler: SyscallHandler) {
    SYSCALL_HANDLER.store(handler as usize, Ordering::Release);

    unsafe {
        let efer = read_msr(IA32_EFER);
        if (efer & EFER_SCE) == 0 {
            write_msr(IA32_EFER, efer | EFER_SCE);
        }

        // STAR[47:32] = Kernel CS (0x08), STAR[63:48] = User base (0x10 -> SS=0x18|3, CS64=0x20|3).
        let star = (0x0010u64 << 48) | (0x0008u64 << 32);
        write_msr(IA32_STAR, star);
        write_msr(IA32_LSTAR, syscall_entry as *const () as usize as u64);
        // Clear IF on syscall entry so `swapgs` + stack swap are non-interruptible.
        write_msr(IA32_FMASK, RFLAGS_IF);
        write_msr(IA32_KERNEL_GS_BASE, CPU_LOCAL.0.get() as u64);
    }
}

/// Dispatch a `syscall` trap using the standard `TrapFrame` arguments `(rax, rdi, rsi, rdx)`.
pub fn dispatch_syscall(num: u64, arg0: u64, arg1: u64, arg2: u64) -> i64 {
    let raw = SYSCALL_HANDLER.load(Ordering::Acquire);
    if raw == 0 {
        return hal::syscall::ERR_INVALID_SYSCALL;
    }
    let handler: SyscallHandler = unsafe { core::mem::transmute(raw) };
    handler(num, arg0, arg1, arg2)
}

#[unsafe(naked)]
extern "C" fn syscall_entry() {
    naked_asm!(
        "swapgs",
        "mov gs:[8], rsp",
        "mov rsp, gs:[0]",
        "push {user_ss}",
        "push qword ptr gs:[8]",
        "swapgs",
        "push r11",
        "push {user_cs}",
        "push rcx",
        "push 0",
        "push {vec}",
        "jmp {common}",
        user_ss = const USER_DATA_SEL as u64,
        user_cs = const USER_CODE_SEL as u64,
        vec = const SYSCALL_TRAP_VECTOR,
        common = sym common_trap_stub,
    );
}
