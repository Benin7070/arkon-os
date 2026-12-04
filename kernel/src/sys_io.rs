//! System-call handlers for Ring 3 block I/O (`Cap::BlockIo`), console input, and user `mmap`.

use hal::block::SECTOR_SIZE;
use hal::isolation::Cap;
use hal::syscall::{ERR_BAD_ADDRESS, ERR_INVALID_ARG, ERR_IO_FAILED, ERR_PERMISSION_DENIED};

use crate::syscall::validate_user_range;
use crate::{drivers, runtime};

pub fn sys_block_info() -> i64 {
    if runtime::require_cap(Cap::BlockIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    drivers::with_block_device(|d| d.sector_count() as i64).unwrap_or(ERR_IO_FAILED)
}

pub fn sys_block_read(lba: u64, buf_ptr: u64) -> i64 {
    if runtime::require_cap(Cap::BlockIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if !validate_user_range(buf_ptr, SECTOR_SIZE, true) {
        return ERR_BAD_ADDRESS;
    }
    let mut ksec = [0u8; SECTOR_SIZE];
    let res = drivers::with_block_device(|d| d.read_sector(lba, &mut ksec));
    match res {
        Some(Ok(())) => {
            // SAFETY: `buf_ptr` is verified user space mapped `USER | WRITE` for 512 bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(ksec.as_ptr(), buf_ptr as *mut u8, SECTOR_SIZE);
            }
            ksec.fill(0);
            0
        }
        _ => {
            ksec.fill(0);
            ERR_IO_FAILED
        }
    }
}

pub fn sys_block_write(lba: u64, buf_ptr: u64) -> i64 {
    if runtime::require_cap(Cap::BlockIo).is_err() {
        return ERR_PERMISSION_DENIED;
    }
    if !validate_user_range(buf_ptr, SECTOR_SIZE, false) {
        return ERR_BAD_ADDRESS;
    }
    let mut ksec = [0u8; SECTOR_SIZE];
    // SAFETY: `buf_ptr` is verified canonical user space mapped `USER` for 512 bytes.
    let src = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, SECTOR_SIZE) };
    ksec.copy_from_slice(src);
    let res = drivers::with_block_device(|d| d.write_sector(lba, &ksec));
    ksec.fill(0);
    match res {
        Some(Ok(())) => 0,
        _ => ERR_IO_FAILED,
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
    let mut count = 0usize;
    loop {
        if let Some(b) = runtime::try_read_console_byte() {
            kbuf[count] = b;
            count += 1;
            while count < max_len {
                let Some(next) = runtime::try_read_console_byte() else {
                    break;
                };
                kbuf[count] = next;
                count += 1;
            }
            break;
        }
        if blocking == 0 {
            break;
        }
        runtime::sleep_ticks(1);
    }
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
