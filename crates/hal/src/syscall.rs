//! Architecture-neutral system call numbers and ABI error codes.

/// Syscall numbers passed in the architecture syscall-number register (`rax` on x86_64).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum SyscallNumber {
    /// Write UTF-8 bytes from a user-space buffer to the console (`rdi=ptr, rsi=len`).
    Write = 1,
    /// Voluntarily yield the CPU to another runnable thread.
    Yield = 2,
    /// Sleep for `rdi` milliseconds.
    SleepMs = 3,
    /// Terminate the calling user thread with exit status `rdi`.
    Exit = 4,
    /// Return the calling thread's numeric `ThreadId`.
    GetTid = 5,
    /// Send an [`crate::ipc::IpcMessage`] via an endpoint handle (`rdi=handle, rsi=msg_ptr`).
    IpcSend = 6,
    /// Receive an [`crate::ipc::IpcMessage`] via an endpoint handle (`rdi=handle, rsi=out_ptr, rdx=flags`).
    IpcRecv = 7,
    /// Create an IPC endpoint owned by caller with `rdi=EndpointRights` (`returns handle`).
    IpcCreate = 8,
    /// Close an IPC handle (`rdi=handle`) held by the calling domain.
    IpcClose = 9,
    /// Grant an attenuated handle (`rdi=src_handle, rsi=target_domain, rdx=rights_mask`).
    IpcGrant = 10,
    /// Spawn a named ELF64 application from initrd (`rdi=args_ptr` -> [`SpawnArgs`]).
    Spawn = 11,
    /// Return the calling thread's numeric `DomainId`.
    GetDom = 12,
    /// Wait until a spawned child domain exits (`rdi=domain_id`).
    WaitDomain = 13,
    /// Query attached primary block device sector count (`returns u64` or err, `Cap::BlockIo`).
    BlockInfo = 14,
    /// Read `rdx` contiguous 512-byte sectors starting at `rdi=lba` into `rsi=buf_ptr` (`Cap::BlockIo`).
    BlockRead = 15,
    /// Write `rdx` contiguous 512-byte sectors from `rsi=buf_ptr` to `rdi=lba` (`Cap::BlockIo`).
    BlockWrite = 16,
    /// Read up to `rsi` bytes from the serial console (`rdi=buf_ptr, rdx=blocking`).
    ReadConsole = 17,
    /// Map `rsi` anonymous zeroed bytes into caller's user space (`rdi=hint, rdx=PROT_*`).
    Mmap = 18,
    /// Unmap and zero-scrub `rsi` bytes starting at `rdi` from caller's user space.
    Munmap = 19,
    /// Create a zeroed shared-memory capability object (`rdi=size_bytes, rsi=EndpointRights::bits`).
    ShmCreate = 20,
    /// Map a shared-memory capability handle (`rdi=handle, rsi=addr_hint, rdx=PROT_*`).
    ShmMap = 21,
    /// Unmap a shared-memory region starting at `rdi=addr`.
    ShmUnmap = 22,
    /// Query attached network interface MAC/link info into `rdi=info_ptr` (`Cap::NetIo`).
    NetInfo = 23,
    /// Transmit raw Ethernet frame `[rdi=buf_ptr, rsi=len]` (`Cap::NetIo`).
    NetSend = 24,
    /// Receive raw Ethernet frame into `[rdi=buf_ptr, rsi=cap]`, `rdx=blocking` (`Cap::NetIo`).
    NetRecv = 25,
}

impl SyscallNumber {
    /// Decode a raw syscall number.
    pub const fn from_u64(raw: u64) -> Option<Self> {
        match raw {
            1 => Some(Self::Write),
            2 => Some(Self::Yield),
            3 => Some(Self::SleepMs),
            4 => Some(Self::Exit),
            5 => Some(Self::GetTid),
            6 => Some(Self::IpcSend),
            7 => Some(Self::IpcRecv),
            8 => Some(Self::IpcCreate),
            9 => Some(Self::IpcClose),
            10 => Some(Self::IpcGrant),
            11 => Some(Self::Spawn),
            12 => Some(Self::GetDom),
            13 => Some(Self::WaitDomain),
            14 => Some(Self::BlockInfo),
            15 => Some(Self::BlockRead),
            16 => Some(Self::BlockWrite),
            17 => Some(Self::ReadConsole),
            18 => Some(Self::Mmap),
            19 => Some(Self::Munmap),
            20 => Some(Self::ShmCreate),
            21 => Some(Self::ShmMap),
            22 => Some(Self::ShmUnmap),
            23 => Some(Self::NetInfo),
            24 => Some(Self::NetSend),
            25 => Some(Self::NetRecv),
            _ => None,
        }
    }
}

/// Pass `rdx = IPC_RECV_NONBLOCK` to [`SyscallNumber::IpcRecv`] for non-blocking poll.
pub const IPC_RECV_NONBLOCK: u64 = 1;

/// Protection flags passed to [`SyscallNumber::Mmap`] (`W^X` enforced: `WRITE | EXEC` rejected).
pub const PROT_READ: u64 = 1 << 0;
pub const PROT_WRITE: u64 = 1 << 1;
pub const PROT_EXEC: u64 = 1 << 2;

/// Maximum command-line argument string length passed via [`SpawnArgs`].
pub const SPAWN_MAX_ARGS: usize = 256;
/// Maximum user-supplied ELF64 buffer size copied via [`SpawnArgs`] (`512 KiB`).
pub const SPAWN_MAX_ELF_BYTES: usize = 512 * 1024;
/// Maximum number of attenuated IPC handles atomically transferred on spawn.
pub const SPAWN_MAX_HANDLES: usize = 2;

/// Parameters passed to [`SyscallNumber::Spawn`].
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct SpawnArgs {
    /// Pointer to UTF-8 application name (`1..=64` bytes).
    pub name_ptr: u64,
    /// Length of application name in bytes (`1..=64`).
    pub name_len: u64,
    /// Optional user pointer to an ELF64 image buffer (`0` = resolve `name` in boot `initrd`).
    pub elf_ptr: u64,
    /// Length of caller-supplied ELF64 image (`0` = use boot `initrd`).
    pub elf_len: u64,
    /// Optional UTF-8 command-line argument payload (`0` = none).
    pub args_ptr: u64,
    /// Length of argument payload (`<= SPAWN_MAX_ARGS`).
    pub args_len: u64,
    /// Requested `CapSet` bits (attenuated by caller's capabilities).
    pub caps: u32,
    /// Memory quota in 4 KiB frames (`0` defaults to 64).
    pub quota_frames: u32,
    /// Optional caller handles to atomically attenuate and pass as child `HandleId(0..2)` (`NO_HANDLE` if unused).
    pub bootstrap_handles: [i32; SPAWN_MAX_HANDLES],
    /// `EndpointRights` masks applied when granting each entry in `bootstrap_handles`.
    pub bootstrap_rights: [u8; SPAWN_MAX_HANDLES],
    /// Alignment padding (set to 0).
    pub _pad: [u8; 6],
}

/// Negative error codes returned from syscalls (`< 0` indicates error).
pub const ERR_INVALID_SYSCALL: i64 = -1;
/// Caller domain lacks the required capability.
pub const ERR_PERMISSION_DENIED: i64 = -2;
/// User pointer is invalid, unmapped, or points outside user space.
pub const ERR_BAD_ADDRESS: i64 = -3;
/// IPC handle is invalid, or endpoint queue state prevented the operation.
pub const ERR_IPC_FAILED: i64 = -4;
/// Spawn or domain operation failed (not found, quota/table limit, or invalid domain).
pub const ERR_INVALID_ARG: i64 = -5;
/// Block device, network device, or memory-mapping operation failed.
pub const ERR_IO_FAILED: i64 = -6;
/// Non-blocking IPC/network operation has no data ready yet.
pub const ERR_WOULD_BLOCK: i64 = -7;

/// Callback invoked when a user thread executes a `syscall` instruction.
///
/// Arguments: `(num, arg0, arg1, arg2)`. Returns `i64` result in `rax`.
pub type SyscallHandler = fn(u64, u64, u64, u64) -> i64;
