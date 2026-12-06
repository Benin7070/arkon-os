//! System-call handlers for Ring 3 batched block I/O, console input, `mmap`, and `Shm`.

use hal::block::SECTOR_SIZE;
use hal::ipc::EndpointRights;
use hal::isolation::Cap;
use hal::net::{MAX_ETH_FRAME, NetDeviceInfo, NetError};
use hal::syscall::{
    ERR_BAD_ADDRESS, ERR_INVALID_ARG, ERR_IO_FAILED, ERR_IPC_FAILED, ERR_PERMISSION_DENIED,
    ERR_WOULD_BLOCK,
};
use ipc::{HandleId, IpcError};

use crate::syscall::validate_user_range;
use crate::{drivers, runtime};

const MAX_SYSCALL_SECTORS: usize = 8;

pub fn sys_block_info() -> i64 {
    if runtime::require_cap(Cap::BlockIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    drivers::block_sector_count()
        .map(|s| s as i64)
        .unwrap_or(ERR_IO_FAILED)
}

pub fn sys_block_read(lba: u64, buf_ptr: u64, sector_count: u64) -> i64 {
    block_io(lba, buf_ptr, sector_count, true)
}

pub fn sys_block_write(lba: u64, buf_ptr: u64, sector_count: u64) -> i64 {
    block_io(lba, buf_ptr, sector_count, false)
}

fn block_io(lba: u64, buf_ptr: u64, sector_count: u64, is_read: bool) -> i64 {
    if runtime::require_cap(Cap::BlockIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let count = sector_count as usize;
    if count == 0 || count > MAX_SYSCALL_SECTORS {
        return ERR_INVALID_ARG;
    }
    let byte_len = count * SECTOR_SIZE;
    if !validate_user_range(buf_ptr, byte_len, is_read) {
        return ERR_BAD_ADDRESS;
    }

    let res = if is_read {
        // SAFETY: `buf_ptr` is verified canonical user space mapped `USER | WRITE` for `byte_len`.
        let dst = unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, byte_len) };
        drivers::blk_read_sectors(lba, dst)
    } else {
        // SAFETY: `buf_ptr` is verified canonical user space mapped `USER` for `byte_len`.
        let src = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, byte_len) };
        drivers::blk_write_sectors(lba, src)
    };

    match res {
        Ok(()) => 0,
        Err(_) => ERR_IO_FAILED,
    }
}

pub fn sys_read_console(buf_ptr: u64, len: u64, blocking: u64) -> i64 {
    if runtime::require_cap(Cap::ConsoleIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if len == 0 {
        return 0;
    }
    let max_len = (len as usize).min(256);
    if !validate_user_range(buf_ptr, max_len, true) {
        return ERR_BAD_ADDRESS;
    }
    let mut kbuf = [0u8; 256];
    let count = runtime::read_input_bytes(&mut kbuf[..max_len], blocking != 0);
    if count > 0 {
        // SAFETY: `[buf_ptr, buf_ptr + count)` is verified user space mapped `USER | WRITE`.
        unsafe {
            core::ptr::copy_nonoverlapping(kbuf.as_ptr(), buf_ptr as *mut u8, count);
        }
        kbuf[..count].fill(0);
    }
    count as i64
}

pub fn sys_mmap(addr_hint: u64, size: u64, prot: u64) -> i64 {
    let Ok(size_u) = usize::try_from(size) else {
        return ERR_INVALID_ARG;
    };
    match runtime::mmap_user_pages(runtime::current_domain(), addr_hint, size_u, prot) {
        Ok(addr) => addr as i64,
        Err(code) => code,
    }
}

pub fn sys_munmap(addr: u64, size: u64) -> i64 {
    let Ok(size_u) = usize::try_from(size) else {
        return ERR_INVALID_ARG;
    };
    match runtime::munmap_user_pages(runtime::current_domain(), addr, size_u) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

pub fn sys_shm_create(size: u64, rights_raw: u64) -> i64 {
    if runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let Ok(size_u) = usize::try_from(size) else {
        return ERR_INVALID_ARG;
    };
    let rights = EndpointRights::from_bits_truncate(rights_raw as u8);
    match runtime::shm_create_handle(runtime::current_domain(), size_u, rights) {
        Ok(h) => h.0 as i64,
        Err(IpcError::PermissionDenied) => ERR_PERMISSION_DENIED,
        Err(IpcError::MessageTooLarge) => ERR_INVALID_ARG,
        Err(_) => ERR_IPC_FAILED,
    }
}

pub fn sys_shm_map(raw_handle: u64, addr_hint: u64, prot: u64) -> i64 {
    if runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let Ok(h_idx) = u16::try_from(raw_handle) else {
        return ERR_IPC_FAILED;
    };
    match runtime::shm_map_user(runtime::current_domain(), HandleId(h_idx), addr_hint, prot) {
        Ok(addr) => addr as i64,
        Err(code) => code,
    }
}

pub fn sys_shm_unmap(addr: u64) -> i64 {
    if runtime::require_cap(Cap::Ipc).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    match runtime::shm_unmap_user(runtime::current_domain(), addr) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

pub fn sys_net_info(info_ptr: u64) -> i64 {
    if runtime::require_cap(Cap::NetIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if !validate_user_range(info_ptr, core::mem::size_of::<NetDeviceInfo>(), true) {
        return ERR_BAD_ADDRESS;
    }
    let Some(info) = drivers::net_info() else {
        return ERR_IO_FAILED;
    };
    // SAFETY: `info_ptr` is verified user space mapped `USER | WRITE`.
    unsafe {
        (info_ptr as *mut NetDeviceInfo).write_unaligned(info);
    }
    0
}

pub fn sys_net_send(buf_ptr: u64, len: u64) -> i64 {
    if runtime::require_cap(Cap::NetIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let frame_len = len as usize;
    if !(14..=MAX_ETH_FRAME).contains(&frame_len) {
        return ERR_INVALID_ARG;
    }
    if !validate_user_range(buf_ptr, frame_len, false) {
        return ERR_BAD_ADDRESS;
    }
    let mut kbuf = [0u8; MAX_ETH_FRAME];
    // SAFETY: `[buf_ptr, buf_ptr + frame_len)` is verified user memory.
    let src = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, frame_len) };
    kbuf[..frame_len].copy_from_slice(src);
    let res = drivers::net_send_frame(&kbuf[..frame_len]);
    kbuf[..frame_len].fill(0);
    match res {
        Ok(()) => frame_len as i64,
        Err(_) => ERR_IO_FAILED,
    }
}

pub fn sys_net_recv(buf_ptr: u64, cap: u64, blocking: u64) -> i64 {
    if runtime::require_cap(Cap::NetIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let max_len = (cap as usize).min(MAX_ETH_FRAME);
    if max_len < 14 {
        return ERR_INVALID_ARG;
    }
    if !validate_user_range(buf_ptr, max_len, true) {
        return ERR_BAD_ADDRESS;
    }
    let mut kbuf = [0u8; MAX_ETH_FRAME];
    match drivers::net_recv_frame(&mut kbuf[..max_len], blocking != 0) {
        Ok(n) => {
            // SAFETY: `[buf_ptr, buf_ptr + n)` is verified user space mapped `USER | WRITE`.
            unsafe {
                core::ptr::copy_nonoverlapping(kbuf.as_ptr(), buf_ptr as *mut u8, n);
            }
            kbuf[..n].fill(0);
            n as i64
        }
        Err(NetError::WouldBlock) => ERR_WOULD_BLOCK,
        Err(_) => ERR_IO_FAILED,
    }
}
