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
            _ => None,
        }
    }
}

/// Negative error codes returned from syscalls (`< 0` indicates error).
pub const ERR_INVALID_SYSCALL: i64 = -1;
/// Caller domain lacks the required capability.
pub const ERR_PERMISSION_DENIED: i64 = -2;
/// User pointer is invalid, unmapped, or points outside user space.
pub const ERR_BAD_ADDRESS: i64 = -3;
/// IPC handle is invalid, or endpoint queue state prevented the operation.
pub const ERR_IPC_FAILED: i64 = -4;

/// Callback invoked when a user thread executes a `syscall` instruction.
///
/// Arguments: `(num, arg0, arg1, arg2)`. Returns `i64` result in `rax`.
pub type SyscallHandler = fn(u64, u64, u64, u64) -> i64;
