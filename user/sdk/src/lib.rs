//! Minimal `#![no_std]` Ring 3 runtime and syscall SDK for `arkon-os` user programs.

#![no_std]

use core::fmt::{self, Arguments, Write};

pub use hal::ipc::{EndpointRights, IPC_MAX_DATA, IpcMessage, NO_HANDLE};
pub use hal::isolation::{Cap, CapSet};
pub use hal::syscall::{
    FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FsDirEntryInfo, SpawnArgs,
    SyscallNumber,
};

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

/// Create a new capability IPC endpoint owned by the caller domain.
pub fn ipc_create(rights: EndpointRights) -> i64 {
    syscall3(SyscallNumber::IpcCreate, rights.bits() as u64, 0, 0)
}

/// Close an IPC capability handle owned by the caller domain.
pub fn ipc_close(handle: u32) -> i64 {
    syscall3(SyscallNumber::IpcClose, handle as u64, 0, 0)
}

/// Attenuate & grant a capability handle into a controlled target domain.
pub fn ipc_grant(src_handle: u32, target_domain: u16, mask: EndpointRights) -> i64 {
    syscall3(
        SyscallNumber::IpcGrant,
        src_handle as u64,
        target_domain as u64,
        mask.bits() as u64,
    )
}

/// Return the calling domain's numeric ID.
pub fn get_dom() -> i64 {
    syscall3(SyscallNumber::GetDom, 0, 0, 0)
}

/// Spawn a named ELF64 application from initrd with capability attenuation and optional bootstrap handle.
pub fn spawn(
    name: &str,
    caps: CapSet,
    quota_frames: u32,
    bootstrap: Option<(u32, EndpointRights)>,
) -> i64 {
    let (bh, br) = match bootstrap {
        Some((h, r)) => (h as i32, r.bits()),
        None => (NO_HANDLE, 0),
    };
    let args = SpawnArgs {
        name_ptr: name.as_ptr() as u64,
        name_len: name.len() as u64,
        caps: caps.bits(),
        quota_frames,
        bootstrap_handle: bh,
        bootstrap_rights: br,
        _pad: [0; 3],
    };
    syscall3(SyscallNumber::Spawn, &args as *const SpawnArgs as u64, 0, 0)
}

/// Wait for a spawned child domain to exit and be reclaimed.
pub fn wait_domain(domain_id: u16) -> i64 {
    syscall3(SyscallNumber::WaitDomain, domain_id as u64, 0, 0)
}

/// Open a VFS path (`/disk/<name>` or `/initrd/<name>`), returning a descriptor `>= 0`.
pub fn fs_open(path: &str, flags: u64) -> i64 {
    syscall3(
        SyscallNumber::FsOpen,
        path.as_ptr() as u64,
        path.len() as u64,
        flags,
    )
}

/// Read up to `buf.len()` bytes from an open VFS descriptor.
pub fn fs_read(fd: u32, buf: &mut [u8]) -> i64 {
    syscall3(
        SyscallNumber::FsRead,
        fd as u64,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
    )
}

/// Write `data` to an open VFS descriptor.
pub fn fs_write(fd: u32, data: &[u8]) -> i64 {
    syscall3(
        SyscallNumber::FsWrite,
        fd as u64,
        data.as_ptr() as u64,
        data.len() as u64,
    )
}

/// Close an open VFS descriptor.
pub fn fs_close(fd: u32) -> i64 {
    syscall3(SyscallNumber::FsClose, fd as u64, 0, 0)
}

/// Delete and zero-scrub a file on persistent `/disk` storage.
pub fn fs_unlink(path: &str) -> i64 {
    syscall3(
        SyscallNumber::FsUnlink,
        path.as_ptr() as u64,
        path.len() as u64,
        0,
    )
}

/// Query directory entry `index` (`from_initrd == false` lists `/disk`, `true` lists `/initrd`).
pub fn fs_list(index: usize, out: &mut FsDirEntryInfo, from_initrd: bool) -> i64 {
    syscall3(
        SyscallNumber::FsList,
        index as u64,
        out as *mut FsDirEntryInfo as u64,
        u64::from(from_initrd),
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
