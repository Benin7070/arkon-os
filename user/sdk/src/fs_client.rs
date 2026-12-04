//! Ergonomic Ring 3 IPC client for communicating with `fs_srv`.

use hal::fs_ipc::{
    FS_IPC_CHUNK, FS_TAG_CLOSE, FS_TAG_LIST, FS_TAG_READ, FS_TAG_SHUTDOWN, FS_TAG_UNLINK,
    FS_TAG_WRITE, FsDirEntryInfo, encode_open, encode_path_op, encode_rw, encode_u32_op,
};
use hal::ipc::{EndpointRights, IpcMessage};

use crate::{ipc_close, ipc_create, ipc_recv, ipc_send};

pub struct FsClient {
    fs_handle: u32,
    reply_ep: u32,
}

impl FsClient {
    /// Wrap an IPC capability handle connected to `fs_srv`.
    pub fn connect(fs_handle: u32) -> Result<Self, i64> {
        let reply_ep = ipc_create(EndpointRights::all());
        if reply_ep < 0 {
            return Err(reply_ep);
        }
        Ok(Self {
            fs_handle,
            reply_ep: reply_ep as u32,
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
            let chunk = (buf.len() - total).min(FS_IPC_CHUNK);
            let req = encode_rw(FS_TAG_READ, fd, chunk, &[], self.reply_ep as i32);
            let rep = self.call(&req)?;
            let got = (rep.tag as usize).min(rep.len as usize).min(chunk);
            buf[total..total + got].copy_from_slice(&rep.data[..got]);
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
            let chunk = (data.len() - total).min(FS_IPC_CHUNK);
            let req = encode_rw(
                FS_TAG_WRITE,
                fd,
                chunk,
                &data[total..total + chunk],
                self.reply_ep as i32,
            );
            let rep = self.call(&req)?;
            let wrote = rep.tag as usize;
            total += wrote;
            if wrote < chunk {
                break;
            }
        }
        Ok(total)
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
        let name_len = (rep.data[0] as usize).min(32);
        let size = u32::from_le_bytes(rep.data[4..8].try_into().unwrap());
        let mut info = FsDirEntryInfo::zeroed();
        info.name[..name_len].copy_from_slice(&rep.data[8..8 + name_len]);
        info.name_len = name_len as u32;
        info.size = size;
        Ok(Some(info))
    }

    pub fn shutdown_server(&self) -> Result<(), i64> {
        let req = encode_u32_op(FS_TAG_SHUTDOWN, 0, self.reply_ep as i32);
        let _ = self.call(&req)?;
        Ok(())
    }
}

impl Drop for FsClient {
    fn drop(&mut self) {
        let _ = ipc_close(self.reply_ep);
    }
}
