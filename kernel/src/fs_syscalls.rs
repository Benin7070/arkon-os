//! System-call handlers for capability-gated VFS operations.

use core::mem::size_of;

use fs::FsError;
use hal::isolation::Cap;
use hal::syscall::{
    ERR_BAD_ADDRESS, ERR_FS_FAILED, ERR_INVALID_ARG, ERR_PERMISSION_DENIED, FS_OPEN_CREATE,
    FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FsDirEntryInfo,
};

use crate::syscall::validate_user_range;
use crate::{fs_rt, runtime};

const MAX_IO_CHUNK: usize = 1024;
const MAX_PATH_BYTES: usize = 64;

fn map_fs_error(err: FsError) -> i64 {
    match err {
        FsError::PermissionDenied | FsError::ReadOnlyFs => ERR_PERMISSION_DENIED,
        FsError::InvalidPath => ERR_INVALID_ARG,
        _ => ERR_FS_FAILED,
    }
}

fn read_user_path(ptr: u64, len: u64, buf: &mut [u8; MAX_PATH_BYTES]) -> Result<&str, i64> {
    if len == 0 || len > MAX_PATH_BYTES as u64 {
        return Err(ERR_INVALID_ARG);
    }
    let len_u = len as usize;
    if !validate_user_range(ptr, len_u, false) {
        return Err(ERR_BAD_ADDRESS);
    }
    // SAFETY: `[ptr, ptr + len_u)` is verified canonical user space mapped `USER`.
    let slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, len_u) };
    buf[..len_u].copy_from_slice(slice);
    core::str::from_utf8(&buf[..len_u]).map_err(|_| ERR_INVALID_ARG)
}

pub fn sys_fs_open(path_ptr: u64, path_len: u64, flags: u64) -> i64 {
    let needs_write = (flags & (FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC)) != 0;
    let needs_read = (flags & FS_OPEN_READ) != 0;
    if needs_write && runtime::require_cap(Cap::FsWrite).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if needs_read && runtime::require_cap(Cap::FsRead).is_err() {
        return ERR_PERMISSION_DENIED;
    }

    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path = match read_user_path(path_ptr, path_len, &mut path_buf) {
        Ok(p) => p,
        Err(code) => return code,
    };

    match fs_rt::open(runtime::current_domain(), path, flags) {
        Ok(fd) => fd as i64,
        Err(err) => map_fs_error(err),
    }
}

pub fn sys_fs_read(fd: u64, buf_ptr: u64, len: u64) -> i64 {
    if runtime::require_cap(Cap::FsRead).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if len == 0 {
        return 0;
    }
    let count = (len as usize).min(MAX_IO_CHUNK);
    if !validate_user_range(buf_ptr, count, true) {
        return ERR_BAD_ADDRESS;
    }

    let mut kbuf = [0u8; MAX_IO_CHUNK];
    match fs_rt::read(runtime::current_domain(), fd as usize, &mut kbuf[..count]) {
        Ok(n) => {
            // SAFETY: `[buf_ptr, buf_ptr + n)` is verified user space mapped `USER | WRITE`.
            unsafe {
                core::ptr::copy_nonoverlapping(kbuf.as_ptr(), buf_ptr as *mut u8, n);
            }
            kbuf[..n].fill(0);
            n as i64
        }
        Err(err) => map_fs_error(err),
    }
}

pub fn sys_fs_write(fd: u64, buf_ptr: u64, len: u64) -> i64 {
    if runtime::require_cap(Cap::FsWrite).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if len == 0 {
        return 0;
    }
    let count = (len as usize).min(MAX_IO_CHUNK);
    if !validate_user_range(buf_ptr, count, false) {
        return ERR_BAD_ADDRESS;
    }

    let mut kbuf = [0u8; MAX_IO_CHUNK];
    // SAFETY: `[buf_ptr, buf_ptr + count)` is verified canonical user space mapped `USER`.
    let user_slice = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, count) };
    kbuf[..count].copy_from_slice(user_slice);

    let res = fs_rt::write(runtime::current_domain(), fd as usize, &kbuf[..count]);
    kbuf[..count].fill(0);
    match res {
        Ok(n) => n as i64,
        Err(err) => map_fs_error(err),
    }
}

pub fn sys_fs_close(fd: u64) -> i64 {
    match fs_rt::close(runtime::current_domain(), fd as usize) {
        Ok(()) => 0,
        Err(err) => map_fs_error(err),
    }
}

pub fn sys_fs_unlink(path_ptr: u64, path_len: u64) -> i64 {
    if runtime::require_cap(Cap::FsWrite).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path = match read_user_path(path_ptr, path_len, &mut path_buf) {
        Ok(p) => p,
        Err(code) => return code,
    };
    match fs_rt::unlink(path) {
        Ok(()) => 0,
        Err(err) => map_fs_error(err),
    }
}

pub fn sys_fs_list(index: u64, out_ptr: u64, from_initrd: u64) -> i64 {
    if runtime::require_cap(Cap::FsRead).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if !validate_user_range(out_ptr, size_of::<FsDirEntryInfo>(), true) {
        return ERR_BAD_ADDRESS;
    }
    match fs_rt::list_entry(index as usize, from_initrd != 0) {
        Some(info) => {
            // SAFETY: `out_ptr` is verified canonical user space mapped `USER | WRITE`.
            unsafe {
                (out_ptr as *mut FsDirEntryInfo).write_unaligned(info);
            }
            1
        }
        None => 0,
    }
}
