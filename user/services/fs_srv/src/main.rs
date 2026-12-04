#![no_std]
#![no_main]

use core::cell::UnsafeCell;

use arkon_sdk::{
    EndpointRights, IpcMessage, block_info, block_read, block_write, ipc_close, ipc_create,
    ipc_recv, ipc_send, println,
};
use fs::{FsError, ReadOnlyTree, Vfs};
use hal::block::{BlockDevice, BlockError, SECTOR_SIZE};
use hal::fs_ipc::{
    FS_IPC_CHUNK, FS_TAG_CLOSE, FS_TAG_LIST, FS_TAG_OPEN, FS_TAG_READ, FS_TAG_SHUTDOWN,
    FS_TAG_UNLINK, FS_TAG_WRITE, encode_reply,
};
use hal::isolation::DomainId;

arkon_sdk::entry!(main);

struct VfsStorage(UnsafeCell<Vfs>);
// SAFETY: `fs_srv` runs on a single thread and only accesses `VFS` inside `main`.
unsafe impl Sync for VfsStorage {}

static VFS: VfsStorage = VfsStorage(UnsafeCell::new(Vfs::new()));

struct UserBlock {
    sectors: u64,
}

impl BlockDevice for UserBlock {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        if block_read(lba, buf) < 0 {
            Err(BlockError::IoError)
        } else {
            Ok(())
        }
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        if block_write(lba, buf) < 0 {
            Err(BlockError::IoError)
        } else {
            Ok(())
        }
    }
}

struct NoInitrd;

impl ReadOnlyTree for NoInitrd {
    fn find(&self, _name: &str) -> Option<&[u8]> {
        None
    }

    fn entry_at(&self, _index: usize) -> Option<(&str, usize)> {
        None
    }
}

fn map_err(err: FsError) -> i64 {
    match err {
        FsError::InvalidPath => -5,
        FsError::PermissionDenied | FsError::ReadOnlyFs => -2,
        _ => -6,
    }
}

fn main() -> i32 {
    let sectors = block_info();
    if sectors <= 0 {
        println!("[fs_srv] no BlockIo device available ({sectors})");
        return 1;
    }

    let mut blk = UserBlock {
        sectors: sectors as u64,
    };
    // SAFETY: single-threaded server owning `VFS` in `.bss` (avoids large stack frame).
    let vfs = unsafe { &mut *VFS.0.get() };
    let formatted = match vfs.mount_or_format(&mut blk) {
        Ok(f) => f,
        Err(err) => {
            println!("[fs_srv] mount/format failed: {err:?}");
            return 2;
        }
    };
    if let Some(st) = vfs.disk_stats() {
        let mode = if formatted { "formatted" } else { "mounted" };
        println!(
            "[fs_srv] ring 3 ArkonFS {mode} ({} sectors, files={})",
            st.total_sectors, st.used_files
        );
    }

    let fs_ep = ipc_create(EndpointRights::all());
    if fs_ep < 0 {
        return 3;
    }

    // Register `fs_ep` capability with `init` over bootstrap handle 0.
    let mut reg = IpcMessage::zeroed();
    reg.tag = 1;
    reg.transferred_handle = fs_ep as i32;
    if ipc_send(0, &reg) < 0 {
        return 4;
    }
    let _ = ipc_close(0);

    loop {
        let mut req = IpcMessage::zeroed();
        if ipc_recv(fs_ep as u32, &mut req) < 0 {
            break;
        }
        let reply_h = req.transferred_handle;
        if reply_h < 0 {
            continue;
        }
        let client = DomainId(req.sender_domain);

        let mut shutdown = false;
        let rep = match req.tag {
            FS_TAG_OPEN => handle_open(vfs, &mut blk, client, &req),
            FS_TAG_READ => handle_read(vfs, &mut blk, client, &req),
            FS_TAG_WRITE => handle_write(vfs, &mut blk, client, &req),
            FS_TAG_CLOSE => {
                let fd = u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize;
                match vfs.close(client, fd) {
                    Ok(()) => encode_reply(0, &[]),
                    Err(e) => encode_reply(map_err(e), &[]),
                }
            }
            FS_TAG_UNLINK => handle_unlink(vfs, &mut blk, &req),
            FS_TAG_LIST => handle_list(vfs, &req),
            FS_TAG_SHUTDOWN => {
                shutdown = true;
                encode_reply(0, &[])
            }
            _ => encode_reply(-5, &[]),
        };

        let _ = ipc_send(reply_h as u32, &rep);
        let _ = ipc_close(reply_h as u32);
        if shutdown {
            break;
        }
    }

    let _ = ipc_close(fs_ep as u32);
    0
}

fn handle_open(
    vfs: &mut Vfs,
    blk: &mut UserBlock,
    client: DomainId,
    req: &IpcMessage,
) -> IpcMessage {
    let flags = u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as u64;
    let plen = (u32::from_le_bytes(req.data[4..8].try_into().unwrap()) as usize).min(32);
    let Ok(path) = core::str::from_utf8(&req.data[8..8 + plen]) else {
        return encode_reply(-5, &[]);
    };
    match vfs.open::<_, NoInitrd>(Some(blk), None, client, path, flags) {
        Ok(fd) => encode_reply(fd as i64, &[]),
        Err(e) => encode_reply(map_err(e), &[]),
    }
}

fn handle_read(
    vfs: &mut Vfs,
    blk: &mut UserBlock,
    client: DomainId,
    req: &IpcMessage,
) -> IpcMessage {
    let fd = u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize;
    let req_len =
        (u32::from_le_bytes(req.data[4..8].try_into().unwrap()) as usize).min(FS_IPC_CHUNK);
    let mut buf = [0u8; FS_IPC_CHUNK];
    match vfs.read::<_, NoInitrd>(Some(blk), None, client, fd, &mut buf[..req_len]) {
        Ok(n) => encode_reply(n as i64, &buf[..n]),
        Err(e) => encode_reply(map_err(e), &[]),
    }
}

fn handle_write(
    vfs: &mut Vfs,
    blk: &mut UserBlock,
    client: DomainId,
    req: &IpcMessage,
) -> IpcMessage {
    let fd = u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize;
    let req_len =
        (u32::from_le_bytes(req.data[4..8].try_into().unwrap()) as usize).min(FS_IPC_CHUNK);
    match vfs.write(Some(blk), client, fd, &req.data[8..8 + req_len]) {
        Ok(n) => encode_reply(n as i64, &[]),
        Err(e) => encode_reply(map_err(e), &[]),
    }
}

fn handle_unlink(vfs: &mut Vfs, blk: &mut UserBlock, req: &IpcMessage) -> IpcMessage {
    let plen = (u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize).min(32);
    let Ok(path) = core::str::from_utf8(&req.data[4..4 + plen]) else {
        return encode_reply(-5, &[]);
    };
    match vfs.unlink(Some(blk), path) {
        Ok(()) => encode_reply(0, &[]),
        Err(e) => encode_reply(map_err(e), &[]),
    }
}

fn handle_list(vfs: &Vfs, req: &IpcMessage) -> IpcMessage {
    let idx = u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize;
    let Some(info) = vfs.list_entry::<NoInitrd>(None, idx, false) else {
        return encode_reply(0, &[]);
    };
    let mut payload = [0u8; 40];
    payload[0] = info.name_len as u8;
    payload[4..8].copy_from_slice(&info.size.to_le_bytes());
    let n = (info.name_len as usize).min(32);
    payload[8..8 + n].copy_from_slice(&info.name[..n]);
    encode_reply(1, &payload)
}
