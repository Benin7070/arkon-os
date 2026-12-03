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
    /// Receive an [`crate::ipc::IpcMessage`] via an endpoint handle (`rdi=handle, rsi=out_ptr`).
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
    /// Block until a spawned child domain exits (`rdi=domain_id`).
    WaitDomain = 13,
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
            _ => None,
        }
    }
}

/// Parameters passed to [`SyscallNumber::Spawn`].
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct SpawnArgs {
    /// Pointer to UTF-8 binary name in initrd.
    pub name_ptr: u64,
    /// Length of binary name in bytes (`1..=64`).
    pub name_len: u64,
    /// Requested `CapSet` bits (attenuated by caller's capabilities).
    pub caps: u32,
    /// Memory quota in 4 KiB frames (`0` defaults to 64).
    pub quota_frames: u32,
    /// Optional handle in caller to atomically attenuate and pass as child `HandleId(0)` (`-1` if none).
    pub bootstrap_handle: i32,
    /// `EndpointRights` mask applied when granting `bootstrap_handle`.
    pub bootstrap_rights: u8,
    /// Alignment padding (set to 0).
    pub _pad: [u8; 3],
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

/// Callback invoked when a user thread executes a `syscall` instruction.
///
/// Arguments: `(num, arg0, arg1, arg2)`. Returns `i64` result in `rax`.
pub type SyscallHandler = fn(u64, u64, u64, u64) -> i64;
