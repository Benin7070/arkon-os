//! Kernel system-call dispatcher with strict user-pointer and capability validation.

use core::mem::size_of;

use hal::Platform;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::ipc::{EndpointRights, IpcMessage, NO_HANDLE};
use hal::isolation::{Cap, CapSet, DomainId};
use hal::mem::HhdmPhysMemory;
use hal::paging::{PageFlags, PageMapper};
use hal::syscall::{
    ERR_BAD_ADDRESS, ERR_INVALID_ARG, ERR_INVALID_SYSCALL, ERR_IPC_FAILED, ERR_PERMISSION_DENIED,
    ERR_WOULD_BLOCK, IPC_RECV_NONBLOCK, SpawnArgs, SyscallNumber,
};
use ipc::{HandleId, IpcError};

use crate::{CurrentPlatform, initrd, kprintln, runtime, sys_io};

const USER_SPACE_LIMIT: u64 = 0x0000_8000_0000_0000;
const MAX_WRITE_LEN: usize = 4096;

/// Handle a Ring 3 `syscall` (`num = rax`, args `rdi, rsi, rdx`).
pub fn handle_syscall(num: u64, arg0: u64, arg1: u64, arg2: u64) -> i64 {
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
            let code = arg0 as i32;
            kprintln!("[user] th#{tid} (dom#{dom}) exited with status={code}");
            runtime::exit_current_thread_with_code(code);
        }
        SyscallNumber::GetTid => runtime::current_thread_id().0 as i64,
        SyscallNumber::IpcSend => sys_ipc_send(arg0, arg1),
        SyscallNumber::IpcRecv => sys_ipc_recv(arg0, arg1, arg2),
        SyscallNumber::IpcCreate => sys_ipc_create(arg0),
        SyscallNumber::IpcClose => sys_ipc_close(arg0),
        SyscallNumber::IpcGrant => sys_ipc_grant(arg0, arg1, arg2),
        SyscallNumber::Spawn => sys_spawn(arg0),
        SyscallNumber::GetDom => runtime::current_domain().0 as i64,
        SyscallNumber::WaitDomain => sys_wait_domain(arg0),
        SyscallNumber::BlockInfo => sys_io::sys_block_info(),
        SyscallNumber::BlockRead => sys_io::sys_block_read(arg0, arg1, arg2),
        SyscallNumber::BlockWrite => sys_io::sys_block_write(arg0, arg1, arg2),
        SyscallNumber::ReadConsole => sys_io::sys_read_console(arg0, arg1, arg2),
        SyscallNumber::Mmap => sys_io::sys_mmap(arg0, arg1, arg2),
        SyscallNumber::Munmap => sys_io::sys_munmap(arg0, arg1),
        SyscallNumber::ShmCreate => sys_io::sys_shm_create(arg0, arg1),
        SyscallNumber::ShmMap => sys_io::sys_shm_map(arg0, arg1, arg2),
        SyscallNumber::ShmUnmap => sys_io::sys_shm_unmap(arg0),
        SyscallNumber::NetInfo => sys_io::sys_net_info(arg0),
        SyscallNumber::NetSend => sys_io::sys_net_send(arg0, arg1),
        SyscallNumber::NetRecv => sys_io::sys_net_recv(arg0, arg1, arg2),
    }
}

pub(crate) fn validate_user_range(ptr: u64, len: usize, require_write: bool) -> bool {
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

    runtime::console_write_bytes(&kbuf[..len_usize]);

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

fn sys_ipc_recv(raw_handle: u64, out_ptr: u64, flags: u64) -> i64 {
    if runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let Ok(handle_idx) = u16::try_from(raw_handle) else {
        return ERR_IPC_FAILED;
    };
    if !validate_user_range(out_ptr, size_of::<IpcMessage>(), true) {
        return ERR_BAD_ADDRESS;
    }

    let blocking = (flags & IPC_RECV_NONBLOCK) == 0;
    match runtime::ipc_recv_opt(HandleId(handle_idx), blocking) {
        Ok(Some(msg)) => {
            // SAFETY: `out_ptr` is verified canonical user space mapped `USER | WRITE`.
            unsafe {
                (out_ptr as *mut IpcMessage).write_unaligned(msg);
            }
            msg.len as i64
        }
        Ok(None) => ERR_WOULD_BLOCK,
        Err(err) => map_ipc_error(err),
    }
}

fn sys_ipc_create(rights_raw: u64) -> i64 {
    if runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let rights = EndpointRights::from_bits_truncate(rights_raw as u8);
    match runtime::ipc_create_endpoint(runtime::current_domain(), rights) {
        Ok(h) => h.0 as i64,
        Err(err) => map_ipc_error(err),
    }
}

fn sys_ipc_close(raw_handle: u64) -> i64 {
    if runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let Ok(handle_idx) = u16::try_from(raw_handle) else {
        return ERR_IPC_FAILED;
    };
    match runtime::ipc_close_handle(runtime::current_domain(), HandleId(handle_idx)) {
        Ok(()) => 0,
        Err(err) => map_ipc_error(err),
    }
}

fn sys_ipc_grant(raw_handle: u64, raw_target: u64, rights_raw: u64) -> i64 {
    if runtime::require_cap(Cap::TaskControl).is_err() || runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let (Ok(h_idx), Ok(dom_idx)) = (u16::try_from(raw_handle), u16::try_from(raw_target)) else {
        return ERR_INVALID_ARG;
    };
    let mask = EndpointRights::from_bits_truncate(rights_raw as u8);
    match runtime::ipc_grant_handle(
        runtime::current_domain(),
        HandleId(h_idx),
        DomainId(dom_idx),
        mask,
    ) {
        Ok(new_h) => new_h.0 as i64,
        Err(err) => map_ipc_error(err),
    }
}

fn sys_spawn(args_ptr: u64) -> i64 {
    if runtime::require_cap(Cap::TaskControl).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if !validate_user_range(args_ptr, size_of::<SpawnArgs>(), false) {
        return ERR_BAD_ADDRESS;
    }
    // SAFETY: `args_ptr` is verified canonical user space mapped `USER`.
    let args = unsafe { (args_ptr as *const SpawnArgs).read_unaligned() };
    if args.name_len == 0 || args.name_len > 64 {
        return ERR_INVALID_ARG;
    }
    let name_len = args.name_len as usize;
    if !validate_user_range(args.name_ptr, name_len, false) {
        return ERR_BAD_ADDRESS;
    }

    let mut name_buf = [0u8; 64];
    // SAFETY: `[args.name_ptr, args.name_ptr + name_len)` is verified user memory.
    let name_slice = unsafe { core::slice::from_raw_parts(args.name_ptr as *const u8, name_len) };
    name_buf[..name_len].copy_from_slice(name_slice);
    let Ok(name) = core::str::from_utf8(&name_buf[..name_len]) else {
        return ERR_INVALID_ARG;
    };

    if args.args_len as usize > hal::syscall::SPAWN_MAX_ARGS {
        return ERR_INVALID_ARG;
    }
    let proc_args_len = args.args_len as usize;
    if proc_args_len > 0 && !validate_user_range(args.args_ptr, proc_args_len, false) {
        return ERR_BAD_ADDRESS;
    }
    let mut proc_args_buf = [0u8; hal::syscall::SPAWN_MAX_ARGS];
    if proc_args_len > 0 {
        // SAFETY: `[args.args_ptr, args.args_ptr + proc_args_len)` is verified user memory.
        let s = unsafe { core::slice::from_raw_parts(args.args_ptr as *const u8, proc_args_len) };
        proc_args_buf[..proc_args_len].copy_from_slice(s);
    }

    let mut bootstrap_buf: [(HandleId, EndpointRights); hal::syscall::SPAWN_MAX_HANDLES] = [
        (HandleId(0), EndpointRights::empty()),
        (HandleId(0), EndpointRights::empty()),
    ];
    let mut bootstrap_cnt = 0usize;
    for i in 0..hal::syscall::SPAWN_MAX_HANDLES {
        let h = args.bootstrap_handles[i];
        if h == NO_HANDLE {
            continue;
        }
        if runtime::require_cap(Cap::Ipc).is_err() {
            return ERR_PERMISSION_DENIED;
        }
        let Ok(h_idx) = u16::try_from(h) else {
            return ERR_IPC_FAILED;
        };
        bootstrap_buf[bootstrap_cnt] = (
            HandleId(h_idx),
            EndpointRights::from_bits_truncate(args.bootstrap_rights[i]),
        );
        bootstrap_cnt += 1;
    }

    let caller_caps = runtime::domain_info(runtime::current_domain())
        .map(|d| d.caps)
        .unwrap_or(CapSet::empty());
    let effective_caps = caller_caps.intersect(CapSet::from_bits_truncate(args.caps));
    let quota = if args.quota_frames == 0 {
        64
    } else {
        (args.quota_frames as usize).min(256)
    };

    let spawn_res = if args.elf_len > 0 {
        let elf_len = args.elf_len as usize;
        if elf_len > hal::syscall::SPAWN_MAX_ELF_BYTES || args.elf_ptr == 0 {
            return ERR_INVALID_ARG;
        }
        if !validate_user_range(args.elf_ptr, elf_len, false) {
            return ERR_BAD_ADDRESS;
        }
        let mut elf_copy = alloc::vec![0u8; elf_len];
        // SAFETY: `[args.elf_ptr, args.elf_ptr + elf_len)` is verified user memory.
        let src = unsafe { core::slice::from_raw_parts(args.elf_ptr as *const u8, elf_len) };
        elf_copy.copy_from_slice(src);
        let res = runtime::spawn_elf_app(
            "disk-elf",
            &elf_copy,
            &proc_args_buf[..proc_args_len],
            effective_caps,
            quota,
            &bootstrap_buf[..bootstrap_cnt],
        );
        elf_copy.fill(0);
        res
    } else {
        let Some((static_name, elf_bytes)) = initrd::find_entry(name) else {
            return ERR_INVALID_ARG;
        };
        runtime::spawn_elf_app(
            static_name,
            elf_bytes,
            &proc_args_buf[..proc_args_len],
            effective_caps,
            quota,
            &bootstrap_buf[..bootstrap_cnt],
        )
    };

    match spawn_res {
        Ok((dom, _tid)) => dom.0 as i64,
        Err(_) => ERR_INVALID_ARG,
    }
}

fn sys_wait_domain(raw_dom: u64) -> i64 {
    if runtime::require_cap(Cap::TaskControl).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let Ok(dom_idx) = u16::try_from(raw_dom) else {
        return ERR_INVALID_ARG;
    };
    let target = DomainId(dom_idx);
    if target.0 == 0 || target == runtime::current_domain() {
        return ERR_INVALID_ARG;
    }
    runtime::wait_domain(target) as i64
}
