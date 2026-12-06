//! Minimal `#![no_std]` Ring 3 runtime and syscall SDK for `arkon-os` user programs.

#![no_std]

use core::fmt::{self, Arguments, Write};
use core::sync::atomic::{AtomicUsize, Ordering};

pub mod fs_client;
pub mod heap;
pub mod net_client;
pub mod pipe;

pub use fs_client::FsClient;
pub use hal::fs_ipc::{
    FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FS_SEEK_CUR, FS_SEEK_END,
    FS_SEEK_SET, FsDirEntryInfo, FsStatInfo,
};
pub use hal::ipc::{EndpointRights, IPC_MAX_DATA, IpcMessage, NO_HANDLE};
pub use hal::isolation::{Cap, CapSet};
pub use hal::net::{MAX_ETH_FRAME, NetDeviceInfo};
pub use hal::net_ipc::NetStackInfo;
pub use hal::syscall::{
    IPC_RECV_NONBLOCK, PROT_EXEC, PROT_READ, PROT_WRITE, SPAWN_MAX_ARGS, SPAWN_MAX_HANDLES,
    SpawnArgs, SyscallNumber,
};
pub use net_client::{NetClient, parse_ipv4};

static ARGS_PTR: AtomicUsize = AtomicUsize::new(0);
static ARGS_LEN: AtomicUsize = AtomicUsize::new(0);

/// Initialize process command-line argument slice passed via `rdi` at `_start`.
#[doc(hidden)]
pub fn init_process_args(header_ptr: usize) {
    if header_ptr == 0 {
        return;
    }
    // SAFETY: Kernel wrote `[len: u64][bytes...]` into top of mapped user stack.
    let len = unsafe { (header_ptr as *const u64).read_unaligned() as usize }.min(SPAWN_MAX_ARGS);
    ARGS_PTR.store(header_ptr + 8, Ordering::Release);
    ARGS_LEN.store(len, Ordering::Release);
}

/// Return the command-line argument string passed when spawning this process (empty if none).
pub fn args_str() -> &'static str {
    let ptr = ARGS_PTR.load(Ordering::Acquire);
    let len = ARGS_LEN.load(Ordering::Acquire);
    if ptr == 0 || len == 0 {
        return "";
    }
    // SAFETY: Kernel mapped stack argument bytes are immutable for process lifetime.
    let slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
    core::str::from_utf8(slice).unwrap_or("")
}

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

/// Non-blocking receive on capability IPC handle `handle` (`ERR_WOULD_BLOCK` if empty).
pub fn ipc_recv_nonblock(handle: u32, out: &mut IpcMessage) -> i64 {
    syscall3(
        SyscallNumber::IpcRecv,
        handle as u64,
        out as *mut IpcMessage as u64,
        IPC_RECV_NONBLOCK,
    )
}

/// Query attached NIC MAC and link status into `info` (`Cap::NetIo`).
pub fn net_info(info: &mut NetDeviceInfo) -> i64 {
    syscall3(
        SyscallNumber::NetInfo,
        info as *mut NetDeviceInfo as u64,
        0,
        0,
    )
}

/// Transmit one raw Ethernet frame (`Cap::NetIo`).
pub fn net_send(frame: &[u8]) -> i64 {
    syscall3(
        SyscallNumber::NetSend,
        frame.as_ptr() as u64,
        frame.len() as u64,
        0,
    )
}

/// Receive one raw Ethernet frame (`Cap::NetIo`), optionally blocking on NIC RX IRQ.
pub fn net_recv(buf: &mut [u8], blocking: bool) -> i64 {
    syscall3(
        SyscallNumber::NetRecv,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        u64::from(blocking),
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
    spawn_ex(name, None, "", caps, quota_frames, [bootstrap, None])
}

/// Spawn an ELF64 app from initrd or a caller-provided buffer, passing `args` and up to 2 handles.
pub fn spawn_ex(
    name: &str,
    elf_bytes: Option<&[u8]>,
    args: &str,
    caps: CapSet,
    quota_frames: u32,
    handles: [Option<(u32, EndpointRights)>; SPAWN_MAX_HANDLES],
) -> i64 {
    let (elf_ptr, elf_len) = match elf_bytes {
        Some(buf) => (buf.as_ptr() as u64, buf.len() as u64),
        None => (0, 0),
    };
    let mut bh = [NO_HANDLE; SPAWN_MAX_HANDLES];
    let mut br = [0u8; SPAWN_MAX_HANDLES];
    for (i, item) in handles.into_iter().enumerate() {
        if let Some((h, r)) = item {
            bh[i] = h as i32;
            br[i] = r.bits();
        }
    }
    let arg_bytes = args.as_bytes();
    let args = SpawnArgs {
        name_ptr: name.as_ptr() as u64,
        name_len: name.len() as u64,
        elf_ptr,
        elf_len,
        args_ptr: if arg_bytes.is_empty() {
            0
        } else {
            arg_bytes.as_ptr() as u64
        },
        args_len: arg_bytes.len() as u64,
        caps: caps.bits(),
        quota_frames,
        bootstrap_handles: bh,
        bootstrap_rights: br,
        _pad: [0; 6],
    };
    syscall3(SyscallNumber::Spawn, &args as *const SpawnArgs as u64, 0, 0)
}

/// Wait for a spawned child domain to exit and return its exit status code.
pub fn wait_domain(domain_id: u16) -> i32 {
    syscall3(SyscallNumber::WaitDomain, domain_id as u64, 0, 0) as i32
}

/// Return primary block device capacity in 512-byte sectors (`Cap::BlockIo`).
pub fn block_info() -> i64 {
    syscall3(SyscallNumber::BlockInfo, 0, 0, 0)
}

/// Read one 512-byte sector at `lba` into `buf` (`Cap::BlockIo`).
pub fn block_read(lba: u64, buf: &mut [u8; 512]) -> i64 {
    syscall3(SyscallNumber::BlockRead, lba, buf.as_mut_ptr() as u64, 1)
}

/// Write one 512-byte sector at `lba` from `buf` (`Cap::BlockIo`).
pub fn block_write(lba: u64, buf: &[u8; 512]) -> i64 {
    syscall3(SyscallNumber::BlockWrite, lba, buf.as_ptr() as u64, 1)
}

/// Read `buf.len() / 512` contiguous sectors starting at `lba` (up to 8 sectors = 4 KiB).
pub fn block_read_sectors(lba: u64, buf: &mut [u8]) -> i64 {
    if buf.is_empty() || !buf.len().is_multiple_of(512) {
        return hal::syscall::ERR_INVALID_ARG;
    }
    let sectors = (buf.len() / 512) as u64;
    syscall3(
        SyscallNumber::BlockRead,
        lba,
        buf.as_mut_ptr() as u64,
        sectors,
    )
}

/// Write `buf.len() / 512` contiguous sectors starting at `lba` (up to 8 sectors = 4 KiB).
pub fn block_write_sectors(lba: u64, buf: &[u8]) -> i64 {
    if buf.is_empty() || !buf.len().is_multiple_of(512) {
        return hal::syscall::ERR_INVALID_ARG;
    }
    let sectors = (buf.len() / 512) as u64;
    syscall3(SyscallNumber::BlockWrite, lba, buf.as_ptr() as u64, sectors)
}

/// Create a zeroed shared-memory capability object (`size` rounded up to 4 KiB pages, max 64 KiB).
pub fn shm_create(size: usize, rights: EndpointRights) -> i64 {
    syscall3(
        SyscallNumber::ShmCreate,
        size as u64,
        rights.bits() as u64,
        0,
    )
}

/// Map a shared-memory capability handle into caller virtual memory (`W^X` non-executable).
pub fn shm_map(handle: u32, addr_hint: u64, prot: u64) -> i64 {
    syscall3(SyscallNumber::ShmMap, handle as u64, addr_hint, prot)
}

/// Unmap a shared-memory region starting at `addr`.
pub fn shm_unmap(addr: u64) -> i64 {
    syscall3(SyscallNumber::ShmUnmap, addr, 0, 0)
}

/// Read up to `buf.len()` bytes from the console input stream (`Cap::ConsoleIo`).
pub fn read_console(buf: &mut [u8], blocking: bool) -> i64 {
    syscall3(
        SyscallNumber::ReadConsole,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        u64::from(blocking),
    )
}

/// Map `size` anonymous zeroed bytes into caller virtual memory (`W^X` enforced).
pub fn mmap(addr_hint: u64, size: usize, prot: u64) -> i64 {
    syscall3(SyscallNumber::Mmap, addr_hint, size as u64, prot)
}

/// Unmap and zero-scrub anonymous virtual memory starting at `addr`.
pub fn munmap(addr: u64, size: usize) -> i64 {
    syscall3(SyscallNumber::Munmap, addr, size as u64, 0)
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
            __arkon_entry_trampoline(0)
        }

        extern "C" fn __arkon_entry_trampoline(arg_ptr: usize) -> ! {
            $crate::init_process_args(arg_ptr);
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
