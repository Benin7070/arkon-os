//! Kernel system-call dispatcher with strict user-pointer and capability validation.

use core::mem::size_of;

use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::ipc::IpcMessage;
use hal::isolation::Cap;
use hal::mem::HhdmPhysMemory;
use hal::paging::{PageFlags, PageMapper};
use hal::syscall::{
    ERR_BAD_ADDRESS, ERR_INVALID_SYSCALL, ERR_IPC_FAILED, ERR_PERMISSION_DENIED, SyscallNumber,
};
use hal::{EarlyConsole, Platform};
use ipc::{HandleId, IpcError};

use crate::{CurrentPlatform, kprintln, runtime};

const USER_SPACE_LIMIT: u64 = 0x0000_8000_0000_0000;
const MAX_WRITE_LEN: usize = 4096;

/// Handle a Ring 3 `syscall` (`num = rax`, args `rdi, rsi, rdx`).
pub fn handle_syscall(num: u64, arg0: u64, arg1: u64, _arg2: u64) -> i64 {
    let Some(call) = SyscallNumber::from_u64(num) else {
        return ERR_INVALID_SYSCALL;
    };

    match call {
        SyscallNumber::Write => sys_write(arg0, arg1),
        SyscallNumber::Yield => {
            CurrentPlatform::yield_now();
            0
        }
        SyscallNumber::SleepMs => {
            runtime::sleep_ms(arg0.min(60_000));
            0
        }
        SyscallNumber::Exit => {
            let tid = runtime::current_thread_id().0;
            let dom = runtime::current_domain().0;
            kprintln!("[user] th#{tid} (dom#{dom}) exited with status={arg0}");
            runtime::exit_current_thread();
        }
        SyscallNumber::GetTid => runtime::current_thread_id().0 as i64,
        SyscallNumber::IpcSend => sys_ipc_send(arg0, arg1),
        SyscallNumber::IpcRecv => sys_ipc_recv(arg0, arg1),
    }
}

fn validate_user_range(ptr: u64, len: usize, require_write: bool) -> bool {
    if len == 0 {
        return true;
    }
    let Some(end) = ptr.checked_add(len as u64) else {
        return false;
    };
    if ptr == 0 || end > USER_SPACE_LIMIT {
        return false;
    }

    runtime::with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        let mapper = CurrentPlatform::active_page_mapper();
        let mut page = VirtAddr::new(ptr).align_down(PAGE_SIZE).as_u64();
        while page < end {
            let Some((_, flags)) = mapper.translate(VirtAddr::new(page), &phys_mem) else {
                return false;
            };
            if !flags.contains(PageFlags::USER) {
                return false;
            }
            if require_write && !flags.contains(PageFlags::WRITE) {
                return false;
            }
            page += PAGE_SIZE;
        }
        true
    })
    .unwrap_or(false)
}

fn sys_write(ptr: u64, len: u64) -> i64 {
    if runtime::require_cap(Cap::ConsoleIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if len == 0 {
        return 0;
    }
    let len_usize = (len as usize).min(MAX_WRITE_LEN);
    if !validate_user_range(ptr, len_usize, false) {
        return ERR_BAD_ADDRESS;
    }

    let mut kbuf = [0u8; MAX_WRITE_LEN];
    // SAFETY: `[ptr, ptr + len_usize)` is verified canonical user space and mapped `USER`.
    let user_slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, len_usize) };
    kbuf[..len_usize].copy_from_slice(user_slice);

    runtime::with_console(|c| {
        for &b in &kbuf[..len_usize] {
            if b == b'\n' {
                c.write_byte(b'\r');
            }
            c.write_byte(b);
        }
    });

    len_usize as i64
}

fn map_ipc_error(err: IpcError) -> i64 {
    match err {
        IpcError::PermissionDenied => ERR_PERMISSION_DENIED,
        _ => ERR_IPC_FAILED,
    }
}

fn sys_ipc_send(raw_handle: u64, msg_ptr: u64) -> i64 {
    if runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let Ok(handle_idx) = u16::try_from(raw_handle) else {
        return ERR_IPC_FAILED;
    };
    if !validate_user_range(msg_ptr, size_of::<IpcMessage>(), false) {
        return ERR_BAD_ADDRESS;
    }

    // SAFETY: `msg_ptr` is verified canonical user space mapped `USER` for `size_of::<IpcMessage>()`.
    let msg = unsafe { (msg_ptr as *const IpcMessage).read_unaligned() };
    match runtime::ipc_send(HandleId(handle_idx), msg) {
        Ok(()) => 0,
        Err(err) => map_ipc_error(err),
    }
}

fn sys_ipc_recv(raw_handle: u64, out_ptr: u64) -> i64 {
    if runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let Ok(handle_idx) = u16::try_from(raw_handle) else {
        return ERR_IPC_FAILED;
    };
    if !validate_user_range(out_ptr, size_of::<IpcMessage>(), true) {
        return ERR_BAD_ADDRESS;
    }

    match runtime::ipc_recv(HandleId(handle_idx)) {
        Ok(msg) => {
            // SAFETY: `out_ptr` is verified canonical user space mapped `USER | WRITE`.
            unsafe {
                (out_ptr as *mut IpcMessage).write_unaligned(msg);
            }
            msg.len as i64
        }
        Err(err) => map_ipc_error(err),
    }
}
