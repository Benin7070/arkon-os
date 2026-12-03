//! Minimal `#![no_std]` Ring 3 runtime and syscall SDK for `arkon-os` user programs.

#![no_std]

use core::fmt::{self, Arguments, Write};

pub use hal::ipc::{EndpointRights, IPC_MAX_DATA, IpcMessage};
pub use hal::syscall::SyscallNumber;

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn syscall3(num: SyscallNumber, arg0: u64, arg1: u64, arg2: u64) -> i64 {
    let ret: i64;
    // SAFETY: Executes `syscall` per arkon-os ABI (`rax=num, rdi=arg0, rsi=arg1, rdx=arg2`).
    // `rcx` and `r11` are clobbered by hardware `syscall`.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") (num as u64) => ret,
            in("rdi") arg0,
            in("rsi") arg1,
            in("rdx") arg2,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn syscall3(_num: SyscallNumber, _arg0: u64, _arg1: u64, _arg2: u64) -> i64 {
    hal::syscall::ERR_INVALID_SYSCALL
}

/// Write raw UTF-8 bytes to the kernel-managed console.
pub fn write(bytes: &[u8]) -> i64 {
    syscall3(
        SyscallNumber::Write,
        bytes.as_ptr() as u64,
        bytes.len() as u64,
        0,
    )
}

/// Voluntarily yield the remaining scheduling quantum.
pub fn yield_now() -> i64 {
    syscall3(SyscallNumber::Yield, 0, 0, 0)
}

/// Sleep for `ms` milliseconds.
pub fn sleep_ms(ms: u64) -> i64 {
    syscall3(SyscallNumber::SleepMs, ms, 0, 0)
}

/// Terminate the calling Ring 3 thread with exit `code`.
pub fn exit(code: i32) -> ! {
    let _ = syscall3(SyscallNumber::Exit, code as u64, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

/// Return the calling thread's kernel-assigned `ThreadId`.
pub fn get_tid() -> i64 {
    syscall3(SyscallNumber::GetTid, 0, 0, 0)
}

/// Send `msg` on capability IPC handle `handle`.
pub fn ipc_send(handle: u32, msg: &IpcMessage) -> i64 {
    syscall3(
        SyscallNumber::IpcSend,
        handle as u64,
        msg as *const IpcMessage as u64,
        0,
    )
}

/// Receive a message on capability IPC handle `handle`.
pub fn ipc_recv(handle: u32, out: &mut IpcMessage) -> i64 {
    syscall3(
        SyscallNumber::IpcRecv,
        handle as u64,
        out as *mut IpcMessage as u64,
        0,
    )
}

struct LineWriter {
    buf: [u8; 256],
    len: usize,
}

impl LineWriter {
    const fn new() -> Self {
        Self {
            buf: [0; 256],
            len: 0,
        }
    }

    fn flush(&mut self) {
        if self.len > 0 {
            let _ = write(&self.buf[..self.len]);
            self.len = 0;
        }
    }
}

impl Write for LineWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len == self.buf.len() {
                self.flush();
            }
            self.buf[self.len] = b;
            self.len += 1;
        }
        Ok(())
    }
}

pub fn print_args(args: Arguments<'_>) {
    let mut w = LineWriter::new();
    let _ = w.write_fmt(args);
    w.flush();
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::print_args(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! println {
    () => {
        $crate::print_args(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::print_args(format_args!("{}\n", format_args!($($arg)*)))
    };
}

/// Register a `fn() -> i32` function as the `_start` entry point of a Ring 3 app.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[cfg(target_arch = "x86_64")]
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".text.start")]
        #[unsafe(naked)]
        pub extern "C" fn _start() -> ! {
            core::arch::naked_asm!(
                "xor ebp, ebp",
                "and rsp, -16",
                "call {trampoline}",
                trampoline = sym __arkon_entry_trampoline,
            );
        }

        #[cfg(not(target_arch = "x86_64"))]
        #[unsafe(no_mangle)]
        pub extern "C" fn _start() -> ! {
            __arkon_entry_trampoline()
        }

        extern "C" fn __arkon_entry_trampoline() -> ! {
            let main_fn: fn() -> i32 = $main;
            $crate::exit(main_fn())
        }
    };
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    let _ = write(b"[user] panic; aborting\n");
    exit(101)
}
