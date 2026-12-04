//! Ergonomic Ring 3 SHM + IPC client for communicating with `fs_srv`.

use hal::fs_ipc::{
    FS_SHM_BYTES, FS_TAG_CLOSE, FS_TAG_DETACH, FS_TAG_LIST, FS_TAG_READ, FS_TAG_SHUTDOWN,
    FS_TAG_STAT, FS_TAG_UNLINK, FS_TAG_WRITE, FsDirEntryInfo, FsStatInfo, decode_dir_entry,
    decode_stat_reply, encode_attach_shm, encode_open, encode_path_op, encode_rw_shm, encode_seek,
    encode_u32_op,
};
use hal::ipc::{EndpointRights, IpcMessage, NO_HANDLE};
use hal::syscall::{PROT_READ, PROT_WRITE};

use crate::{ipc_close, ipc_create, ipc_recv, ipc_send, shm_create, shm_map, shm_unmap};

pub struct FsClient {
    fs_handle: u32,
    reply_ep: u32,
    shm_addr: u64,
    shm_len: usize,
    shut_down: bool,
}

impl FsClient {
    /// Return the underlying IPC capability handle connected to `fs_srv`.
    pub fn endpoint(&self) -> u32 {
        self.fs_handle
    }

    /// Connect to `fs_srv` and attach a shared 4 KiB zero-copy transfer window.
    pub fn connect(fs_handle: u32) -> Result<Self, i64> {
        let reply_ep = ipc_create(EndpointRights::all());
        if reply_ep < 0 {
            return Err(reply_ep);
        }
        let shm_h = shm_create(FS_SHM_BYTES, EndpointRights::all());
        if shm_h < 0 {
            let _ = ipc_close(reply_ep as u32);
            return Err(shm_h);
        }
        let shm_addr = shm_map(shm_h as u32, 0, PROT_READ | PROT_WRITE);
        if shm_addr < 0 {
            let _ = ipc_close(shm_h as u32);
            let _ = ipc_close(reply_ep as u32);
            return Err(shm_addr);
        }

        let attach = encode_attach_shm(FS_SHM_BYTES as u32, shm_h as i32);
        let rc = ipc_send(fs_handle, &attach);
        // Server received a queued capability ref; client mapping stays alive after closing handle.
        let _ = ipc_close(shm_h as u32);
        if rc < 0 {
            let _ = shm_unmap(shm_addr as u64);
            let _ = ipc_close(reply_ep as u32);
            return Err(rc);
        }

        Ok(Self {
            fs_handle,
            reply_ep: reply_ep as u32,
            shm_addr: shm_addr as u64,
            shm_len: FS_SHM_BYTES,
            shut_down: false,
        })
    }

    fn call(&self, msg: &IpcMessage) -> Result<IpcMessage, i64> {
        let rc = ipc_send(self.fs_handle, msg);
        if rc < 0 {
            return Err(rc);
        }
        let mut rep = IpcMessage::zeroed();
        let rc = ipc_recv(self.reply_ep, &mut rep);
        if rc < 0 {
            return Err(rc);
        }
        let status = rep.tag as i64;
        if status < 0 {
            return Err(status);
        }
        Ok(rep)
    }

    pub fn open(&self, path: &str, flags: u64) -> Result<u32, i64> {
        let req = encode_open(flags as u32, path, self.reply_ep as i32).ok_or(-5i64)?;
        let rep = self.call(&req)?;
        Ok(rep.tag as u32)
    }

    pub fn read(&self, fd: u32, buf: &mut [u8]) -> Result<usize, i64> {
        let mut total = 0usize;
        while total < buf.len() {
            let chunk = (buf.len() - total).min(self.shm_len);
            let req = encode_rw_shm(FS_TAG_READ, fd, chunk as u32, 0, self.reply_ep as i32);
            let rep = self.call(&req)?;
            let got = (rep.tag as usize).min(chunk);
            // SAFETY: `self.shm_addr` spans `self.shm_len` mapped user pages (`got <= self.shm_len`).
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.shm_addr as *const u8,
                    buf[total..].as_mut_ptr(),
                    got,
                );
            }
            total += got;
            if got < chunk {
                break;
            }
        }
        Ok(total)
    }

    pub fn write(&self, fd: u32, data: &[u8]) -> Result<usize, i64> {
        let mut total = 0usize;
        while total < data.len() {
            let chunk = (data.len() - total).min(self.shm_len);
            // SAFETY: `self.shm_addr` spans `self.shm_len` mapped RW user pages.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data[total..].as_ptr(),
                    self.shm_addr as *mut u8,
                    chunk,
                );
            }
            let req = encode_rw_shm(FS_TAG_WRITE, fd, chunk as u32, 0, self.reply_ep as i32);
            let rep = self.call(&req)?;
            let wrote = rep.tag as usize;
            total += wrote;
            if wrote < chunk {
                break;
            }
        }
        Ok(total)
    }

    pub fn seek(&self, fd: u32, offset: i32, whence: u32) -> Result<usize, i64> {
        let req = encode_seek(fd, offset, whence, self.reply_ep as i32);
        let rep = self.call(&req)?;
        Ok(rep.tag as usize)
    }

    pub fn stat(&self, fd: u32) -> Result<FsStatInfo, i64> {
        let req = encode_u32_op(FS_TAG_STAT, fd, self.reply_ep as i32);
        let rep = self.call(&req)?;
        Ok(decode_stat_reply(&rep))
    }

    pub fn close(&self, fd: u32) -> Result<(), i64> {
        let req = encode_u32_op(FS_TAG_CLOSE, fd, self.reply_ep as i32);
        let _ = self.call(&req)?;
        Ok(())
    }

    pub fn unlink(&self, path: &str) -> Result<(), i64> {
        let req = encode_path_op(FS_TAG_UNLINK, path, self.reply_ep as i32).ok_or(-5i64)?;
        let _ = self.call(&req)?;
        Ok(())
    }

    pub fn list_entry(&self, index: u32) -> Result<Option<FsDirEntryInfo>, i64> {
        let req = encode_u32_op(FS_TAG_LIST, index, self.reply_ep as i32);
        let rep = self.call(&req)?;
        if rep.tag == 0 {
            return Ok(None);
        }
        Ok(Some(decode_dir_entry(&rep)))
    }

    pub fn shutdown_server(mut self) -> Result<(), i64> {
        let req = encode_u32_op(FS_TAG_SHUTDOWN, 0, self.reply_ep as i32);
        self.shut_down = true;
        let _ = self.call(&req)?;
        Ok(())
    }
}

impl Drop for FsClient {
    fn drop(&mut self) {
        if !self.shut_down {
            let detach = encode_u32_op(FS_TAG_DETACH, 0, NO_HANDLE);
            let _ = ipc_send(self.fs_handle, &detach);
        }
        let _ = shm_unmap(self.shm_addr);
        let _ = ipc_close(self.reply_ep);
    }
}
