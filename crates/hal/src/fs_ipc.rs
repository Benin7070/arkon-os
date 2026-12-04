//! Shared capability-IPC wire protocol for Ring 3 filesystem servers and clients.

use crate::ipc::{IpcMessage, NO_HANDLE};

/// File open mode flags carried inside FS open IPC requests.
pub const FS_OPEN_READ: u64 = 1 << 0;
pub const FS_OPEN_WRITE: u64 = 1 << 1;
pub const FS_OPEN_CREATE: u64 = 1 << 2;
pub const FS_OPEN_TRUNC: u64 = 1 << 3;

/// Fixed-layout directory entry metadata returned by directory listing.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct FsDirEntryInfo {
    pub name: [u8; 32],
    pub name_len: u32,
    pub size: u32,
}

impl FsDirEntryInfo {
    pub const fn zeroed() -> Self {
        Self {
            name: [0; 32],
            name_len: 0,
            size: 0,
        }
    }
}

pub const FS_TAG_OPEN: u64 = 1;
pub const FS_TAG_READ: u64 = 2;
pub const FS_TAG_WRITE: u64 = 3;
pub const FS_TAG_CLOSE: u64 = 4;
pub const FS_TAG_UNLINK: u64 = 5;
pub const FS_TAG_LIST: u64 = 6;
pub const FS_TAG_SHUTDOWN: u64 = 7;

/// Maximum raw file payload bytes carried in a single 64-byte IPC read/write chunk.
pub const FS_IPC_CHUNK: usize = 56;
pub const FS_MAX_PATH: usize = 32;

pub fn encode_open(flags: u32, path: &str, reply_handle: i32) -> Option<IpcMessage> {
    if path.is_empty() || path.len() > FS_MAX_PATH {
        return None;
    }
    let mut msg = IpcMessage::zeroed();
    msg.tag = FS_TAG_OPEN;
    msg.transferred_handle = reply_handle;
    msg.data[0..4].copy_from_slice(&flags.to_le_bytes());
    msg.data[4..8].copy_from_slice(&(path.len() as u32).to_le_bytes());
    msg.data[8..8 + path.len()].copy_from_slice(path.as_bytes());
    msg.len = (8 + path.len()) as u32;
    Some(msg)
}

pub fn encode_path_op(tag: u64, path: &str, reply_handle: i32) -> Option<IpcMessage> {
    if path.is_empty() || path.len() > FS_MAX_PATH {
        return None;
    }
    let mut msg = IpcMessage::zeroed();
    msg.tag = tag;
    msg.transferred_handle = reply_handle;
    msg.data[0..4].copy_from_slice(&(path.len() as u32).to_le_bytes());
    msg.data[4..4 + path.len()].copy_from_slice(path.as_bytes());
    msg.len = (4 + path.len()) as u32;
    Some(msg)
}

pub fn encode_rw(
    tag: u64,
    fd: u32,
    count: usize,
    write_data: &[u8],
    reply_handle: i32,
) -> IpcMessage {
    let clamped = count.min(FS_IPC_CHUNK);
    let mut msg = IpcMessage::zeroed();
    msg.tag = tag;
    msg.transferred_handle = reply_handle;
    msg.data[0..4].copy_from_slice(&fd.to_le_bytes());
    msg.data[4..8].copy_from_slice(&(clamped as u32).to_le_bytes());
    if !write_data.is_empty() {
        let n = write_data.len().min(clamped);
        msg.data[8..8 + n].copy_from_slice(&write_data[..n]);
        msg.len = (8 + n) as u32;
    } else {
        msg.len = 8;
    }
    msg
}

pub fn encode_u32_op(tag: u64, arg: u32, reply_handle: i32) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = tag;
    msg.transferred_handle = reply_handle;
    msg.data[0..4].copy_from_slice(&arg.to_le_bytes());
    msg.len = 4;
    msg
}

pub fn encode_reply(status: i64, payload: &[u8]) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = status as u64;
    msg.transferred_handle = NO_HANDLE;
    let n = payload.len().min(crate::ipc::IPC_MAX_DATA);
    msg.len = n as u32;
    if n > 0 {
        msg.data[..n].copy_from_slice(&payload[..n]);
    }
    msg
}
