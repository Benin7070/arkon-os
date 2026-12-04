//! Shared capability-IPC + SHM wire protocol for Ring 3 filesystem servers and clients.

use core::mem::size_of;

use crate::ipc::{IPC_MAX_DATA, IpcMessage, NO_HANDLE};

/// File open mode flags carried inside FS open IPC requests.
pub const FS_OPEN_READ: u64 = 1 << 0;
pub const FS_OPEN_WRITE: u64 = 1 << 1;
pub const FS_OPEN_CREATE: u64 = 1 << 2;
pub const FS_OPEN_TRUNC: u64 = 1 << 3;

/// Seek anchor constants for `FS_TAG_SEEK`.
pub const FS_SEEK_SET: u32 = 0;
pub const FS_SEEK_CUR: u32 = 1;
pub const FS_SEEK_END: u32 = 2;

/// Default shared transfer buffer size (4 KiB = 1 page) attached per client session.
pub const FS_SHM_BYTES: usize = 4096;
pub const FS_MAX_PATH: usize = 32;

/// Fixed-layout directory entry metadata returned by `FS_TAG_LIST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// Fixed-layout file status returned by `FS_TAG_STAT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct FsStatInfo {
    pub size: u32,
    pub cursor: u32,
}

const _: () = {
    assert!(size_of::<FsDirEntryInfo>() <= IPC_MAX_DATA);
    assert!(size_of::<FsStatInfo>() <= IPC_MAX_DATA);
};

pub const FS_TAG_OPEN: u64 = 1;
pub const FS_TAG_READ: u64 = 2;
pub const FS_TAG_WRITE: u64 = 3;
pub const FS_TAG_CLOSE: u64 = 4;
pub const FS_TAG_UNLINK: u64 = 5;
pub const FS_TAG_LIST: u64 = 6;
pub const FS_TAG_SHUTDOWN: u64 = 7;
pub const FS_TAG_ATTACH_SHM: u64 = 8;
pub const FS_TAG_SEEK: u64 = 9;
pub const FS_TAG_STAT: u64 = 10;
pub const FS_TAG_DETACH: u64 = 11;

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

/// Encode a zero-copy `FS_TAG_READ` or `FS_TAG_WRITE` control message referencing client SHM.
pub fn encode_rw_shm(
    tag: u64,
    fd: u32,
    len: u32,
    shm_offset: u32,
    reply_handle: i32,
) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = tag;
    msg.transferred_handle = reply_handle;
    msg.data[0..4].copy_from_slice(&fd.to_le_bytes());
    msg.data[4..8].copy_from_slice(&len.to_le_bytes());
    msg.data[8..12].copy_from_slice(&shm_offset.to_le_bytes());
    msg.len = 12;
    msg
}

pub fn decode_rw_shm(msg: &IpcMessage) -> (usize, usize, usize) {
    let fd = u32::from_le_bytes(msg.data[0..4].try_into().unwrap()) as usize;
    let len = u32::from_le_bytes(msg.data[4..8].try_into().unwrap()) as usize;
    let off = u32::from_le_bytes(msg.data[8..12].try_into().unwrap()) as usize;
    (fd, len, off)
}

pub fn encode_seek(fd: u32, offset: i32, whence: u32, reply_handle: i32) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = FS_TAG_SEEK;
    msg.transferred_handle = reply_handle;
    msg.data[0..4].copy_from_slice(&fd.to_le_bytes());
    msg.data[4..8].copy_from_slice(&offset.to_le_bytes());
    msg.data[8..12].copy_from_slice(&whence.to_le_bytes());
    msg.len = 12;
    msg
}

pub fn decode_seek(msg: &IpcMessage) -> (usize, i32, u32) {
    let fd = u32::from_le_bytes(msg.data[0..4].try_into().unwrap()) as usize;
    let offset = i32::from_le_bytes(msg.data[4..8].try_into().unwrap());
    let whence = u32::from_le_bytes(msg.data[8..12].try_into().unwrap());
    (fd, offset, whence)
}

/// Encode `FS_TAG_ATTACH_SHM` transferring `shm_handle` directly to `fs_srv`.
pub fn encode_attach_shm(size_bytes: u32, shm_handle: i32) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = FS_TAG_ATTACH_SHM;
    msg.transferred_handle = shm_handle;
    msg.data[0..4].copy_from_slice(&size_bytes.to_le_bytes());
    msg.len = 4;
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

pub fn encode_dir_entry(info: &FsDirEntryInfo) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = 1;
    msg.transferred_handle = NO_HANDLE;
    // SAFETY: `FsDirEntryInfo` is plain-old-data `#[repr(C)]` fitting inside `IPC_MAX_DATA`.
    let bytes = unsafe {
        core::slice::from_raw_parts(
            info as *const FsDirEntryInfo as *const u8,
            size_of::<FsDirEntryInfo>(),
        )
    };
    msg.data[..bytes.len()].copy_from_slice(bytes);
    msg.len = bytes.len() as u32;
    msg
}

pub fn decode_dir_entry(msg: &IpcMessage) -> FsDirEntryInfo {
    let mut info = FsDirEntryInfo::zeroed();
    if (msg.len as usize) >= size_of::<FsDirEntryInfo>() {
        // SAFETY: `FsDirEntryInfo` is plain-old-data `#[repr(C)]` and `msg.data` holds enough bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(
                msg.data.as_ptr(),
                &mut info as *mut FsDirEntryInfo as *mut u8,
                size_of::<FsDirEntryInfo>(),
            );
        }
        info.name_len = info.name_len.min(FS_MAX_PATH as u32);
    }
    info
}

pub fn encode_stat_reply(stat: FsStatInfo) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = 0;
    msg.transferred_handle = NO_HANDLE;
    msg.data[0..4].copy_from_slice(&stat.size.to_le_bytes());
    msg.data[4..8].copy_from_slice(&stat.cursor.to_le_bytes());
    msg.len = 8;
    msg
}

pub fn decode_stat_reply(msg: &IpcMessage) -> FsStatInfo {
    FsStatInfo {
        size: u32::from_le_bytes(msg.data[0..4].try_into().unwrap()),
        cursor: u32::from_le_bytes(msg.data[4..8].try_into().unwrap()),
    }
}

pub fn encode_reply(status: i64, payload: &[u8]) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = status as u64;
    msg.transferred_handle = NO_HANDLE;
    let n = payload.len().min(IPC_MAX_DATA);
    msg.len = n as u32;
    if n > 0 {
        msg.data[..n].copy_from_slice(&payload[..n]);
    }
    msg
}
