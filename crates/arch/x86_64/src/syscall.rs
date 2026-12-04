//! Per-CPU `syscall` MSR configuration (`IA32_KERNEL_GS_BASE`) and Ring 3 -> Ring 0 entry.

use core::arch::naked_asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use hal::syscall::SyscallHandler;
use hal::task::MAX_CPUS;

use crate::apic;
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

pub const SYSCALL_TRAP_VECTOR: u64 = 0x81;

#[repr(C)]
#[derive(Clone, Copy)]
struct CpuLocal {
    kernel_rsp0: u64,
    user_rsp_scratch: u64,
}

impl CpuLocal {
    const fn empty() -> Self {
        Self {
            kernel_rsp0: 0,
            user_rsp_scratch: 0,
        }
    }
}

struct SyncCpuLocals(UnsafeCell<[CpuLocal; MAX_CPUS]>);
unsafe impl Sync for SyncCpuLocals {}

static CPU_LOCALS: SyncCpuLocals = SyncCpuLocals(UnsafeCell::new([CpuLocal::empty(); MAX_CPUS]));
static SYSCALL_HANDLER: AtomicUsize = AtomicUsize::new(0);

/// Update the calling CPU's Ring 0 stack top for both interrupts and `syscall`.
pub fn set_kernel_stack_top(stack_top: u64) {
    let cpu = apic::current_cpu_id();
    gdt::set_rsp0_on(cpu, stack_top);
    if cpu < MAX_CPUS {
        // SAFETY: each CPU writes exclusively to `CPU_LOCALS[cpu]`.
        unsafe {
            (*CPU_LOCALS.0.get())[cpu].kernel_rsp0 = stack_top;
        }
    }
}

/// Configure `syscall` MSRs on BSP (`cpu_id = 0`).
pub fn init(handler: SyscallHandler) {
    SYSCALL_HANDLER.store(handler as usize, Ordering::Release);
    init_cpu(0);
}

/// Configure `syscall` MSRs and per-CPU `IA32_KERNEL_GS_BASE` on `cpu_id`.
pub fn init_cpu(cpu_id: usize) {
    assert!(cpu_id < MAX_CPUS, "cpu_id out of range");
    unsafe {
        let efer = read_msr(IA32_EFER);
        if (efer & EFER_SCE) == 0 {
            write_msr(IA32_EFER, efer | EFER_SCE);
        }

        let star = (0x0010u64 << 48) | (0x0008u64 << 32);
        write_msr(IA32_STAR, star);
        write_msr(IA32_LSTAR, syscall_entry as *const () as usize as u64);
        write_msr(IA32_FMASK, RFLAGS_IF);

        let local_ptr = (*CPU_LOCALS.0.get()).as_ptr().add(cpu_id) as u64;
        write_msr(IA32_KERNEL_GS_BASE, local_ptr);
    }
}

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
