#![no_std]
#![no_main]

use core::cell::UnsafeCell;

use arkon_sdk::{
    EndpointRights, IpcMessage, PROT_READ, PROT_WRITE, block_info, block_read, block_read_sectors,
    block_write, block_write_sectors, ipc_close, ipc_create, ipc_recv, ipc_send, println, shm_map,
    shm_unmap,
};
use fs::{FsError, Vfs};
use hal::block::{BlockDevice, BlockError, SECTOR_SIZE};
use hal::fs_ipc::{
    FS_TAG_ATTACH_SHM, FS_TAG_CLOSE, FS_TAG_DETACH, FS_TAG_LIST, FS_TAG_OPEN, FS_TAG_READ,
    FS_TAG_SEEK, FS_TAG_SHUTDOWN, FS_TAG_STAT, FS_TAG_UNLINK, FS_TAG_WRITE, decode_rw_shm,
    decode_seek, encode_dir_entry, encode_reply, encode_stat_reply,
};
use hal::isolation::DomainId;
use hal::syscall::{ERR_INVALID_ARG, ERR_IO_FAILED, ERR_PERMISSION_DENIED};

arkon_sdk::entry!(main);

const MAX_CLIENTS: usize = 32;
const MAX_BATCH_BYTES: usize = 8 * SECTOR_SIZE;

struct VfsStorage(UnsafeCell<Vfs>);
// SAFETY: `fs_srv` runs on a single thread owning `VFS` inside `main`.
unsafe impl Sync for VfsStorage {}

static VFS: VfsStorage = VfsStorage(UnsafeCell::new(Vfs::new()));

#[derive(Clone, Copy)]
struct ClientSession {
    shm_addr: u64,
    shm_len: usize,
}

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

    fn read_sectors(&mut self, start_lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        if !buf.len().is_multiple_of(SECTOR_SIZE) {
            return Err(BlockError::IoError);
        }
        let mut off = 0usize;
        while off < buf.len() {
            let chunk = (buf.len() - off).min(MAX_BATCH_BYTES);
            let lba = start_lba + (off / SECTOR_SIZE) as u64;
            if block_read_sectors(lba, &mut buf[off..off + chunk]) < 0 {
                return Err(BlockError::IoError);
            }
            off += chunk;
        }
        Ok(())
    }

    fn write_sectors(&mut self, start_lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        if !buf.len().is_multiple_of(SECTOR_SIZE) {
            return Err(BlockError::IoError);
        }
        let mut off = 0usize;
        while off < buf.len() {
            let chunk = (buf.len() - off).min(MAX_BATCH_BYTES);
            let lba = start_lba + (off / SECTOR_SIZE) as u64;
            if block_write_sectors(lba, &buf[off..off + chunk]) < 0 {
                return Err(BlockError::IoError);
            }
            off += chunk;
        }
        Ok(())
    }
}

fn map_err(err: FsError) -> i64 {
    match err {
        FsError::InvalidPath => ERR_INVALID_ARG,
        FsError::PermissionDenied | FsError::ReadOnlyFs => ERR_PERMISSION_DENIED,
        _ => ERR_IO_FAILED,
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
    // SAFETY: single-threaded server owning `VFS` in `.bss`.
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
    let mut reg = IpcMessage::zeroed();
    reg.tag = 1;
    reg.transferred_handle = fs_ep as i32;
    if ipc_send(0, &reg) < 0 {
        return 4;
    }
    let _ = ipc_close(0);

    let mut sessions: [Option<ClientSession>; MAX_CLIENTS] = [None; MAX_CLIENTS];

    loop {
        let mut req = IpcMessage::zeroed();
        if ipc_recv(fs_ep as u32, &mut req) < 0 {
            break;
        }
        let client = DomainId(req.sender_domain);

        if req.tag == FS_TAG_ATTACH_SHM {
            attach_shm(&mut sessions, client, &req);
            continue;
        }
        if req.tag == FS_TAG_DETACH {
            detach_client(vfs, &mut sessions, client);
            if req.transferred_handle >= 0 {
                let _ = ipc_close(req.transferred_handle as u32);
            }
            continue;
        }

        let reply_h = req.transferred_handle;
        if reply_h < 0 {
            continue;
        }

        let mut shutdown = false;
        let rep = match req.tag {
            FS_TAG_OPEN => handle_open(vfs, &mut blk, client, &req),
            FS_TAG_READ => handle_read_shm(vfs, &mut blk, &sessions, client, &req),
            FS_TAG_WRITE => handle_write_shm(vfs, &mut blk, &sessions, client, &req),
            FS_TAG_SEEK => {
                let (fd, off, whence) = decode_seek(&req);
                match vfs.seek(client, fd, off, whence) {
                    Ok(pos) => encode_reply(pos as i64, &[]),
                    Err(e) => encode_reply(map_err(e), &[]),
                }
            }
            FS_TAG_STAT => {
                let fd = u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize;
                match vfs.stat(client, fd) {
                    Ok(st) => encode_stat_reply(st),
                    Err(e) => encode_reply(map_err(e), &[]),
                }
            }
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
            _ => encode_reply(ERR_INVALID_ARG, &[]),
        };

        let _ = ipc_send(reply_h as u32, &rep);
        let _ = ipc_close(reply_h as u32);
        if shutdown {
            break;
        }
    }

    for slot in &mut sessions {
        if let Some(sess) = slot.take() {
            let _ = shm_unmap(sess.shm_addr);
        }
    }
    let _ = ipc_close(fs_ep as u32);
    0
}

fn attach_shm(
    sessions: &mut [Option<ClientSession>; MAX_CLIENTS],
    client: DomainId,
    req: &IpcMessage,
) {
    let shm_h = req.transferred_handle;
    if shm_h < 0 {
        return;
    }
    let shm_len = u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize;
    let Some(slot) = sessions.get_mut(client.0 as usize) else {
        let _ = ipc_close(shm_h as u32);
        return;
    };
    if let Some(old) = slot.take() {
        let _ = shm_unmap(old.shm_addr);
    }
    let addr = shm_map(shm_h as u32, 0, PROT_READ | PROT_WRITE);
    let _ = ipc_close(shm_h as u32);
    if addr > 0 && shm_len > 0 {
        *slot = Some(ClientSession {
            shm_addr: addr as u64,
            shm_len: shm_len.min(MAX_BATCH_BYTES),
        });
    }
}

fn detach_client(
    vfs: &mut Vfs,
    sessions: &mut [Option<ClientSession>; MAX_CLIENTS],
    client: DomainId,
) {
    vfs.revoke_domain(client);
    if let Some(sess) = sessions.get_mut(client.0 as usize).and_then(|s| s.take()) {
        let _ = shm_unmap(sess.shm_addr);
    }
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
        return encode_reply(ERR_INVALID_ARG, &[]);
    };
    match vfs.open(blk, client, path, flags) {
        Ok(fd) => encode_reply(fd as i64, &[]),
        Err(e) => encode_reply(map_err(e), &[]),
    }
}

fn handle_read_shm(
    vfs: &mut Vfs,
    blk: &mut UserBlock,
    sessions: &[Option<ClientSession>; MAX_CLIENTS],
    client: DomainId,
    req: &IpcMessage,
) -> IpcMessage {
    let Some(sess) = sessions.get(client.0 as usize).copied().flatten() else {
        return encode_reply(ERR_INVALID_ARG, &[]);
    };
    let (fd, req_len, off) = decode_rw_shm(req);
    let Some(end) = off.checked_add(req_len) else {
        return encode_reply(ERR_INVALID_ARG, &[]);
    };
    if end > sess.shm_len {
        return encode_reply(ERR_INVALID_ARG, &[]);
    }
    // SAFETY: `sess.shm_addr` is mapped RW for `sess.shm_len` bytes in `fs_srv`.
    let dst = unsafe {
        core::slice::from_raw_parts_mut((sess.shm_addr + off as u64) as *mut u8, req_len)
    };
    match vfs.read(blk, client, fd, dst) {
        Ok(n) => encode_reply(n as i64, &[]),
        Err(e) => encode_reply(map_err(e), &[]),
    }
}

fn handle_write_shm(
    vfs: &mut Vfs,
    blk: &mut UserBlock,
    sessions: &[Option<ClientSession>; MAX_CLIENTS],
    client: DomainId,
    req: &IpcMessage,
) -> IpcMessage {
    let Some(sess) = sessions.get(client.0 as usize).copied().flatten() else {
        return encode_reply(ERR_INVALID_ARG, &[]);
    };
    let (fd, req_len, off) = decode_rw_shm(req);
    let Some(end) = off.checked_add(req_len) else {
        return encode_reply(ERR_INVALID_ARG, &[]);
    };
    if end > sess.shm_len {
        return encode_reply(ERR_INVALID_ARG, &[]);
    }
    // SAFETY: `sess.shm_addr` is mapped RW for `sess.shm_len` bytes in `fs_srv`.
    let src =
        unsafe { core::slice::from_raw_parts((sess.shm_addr + off as u64) as *const u8, req_len) };
    match vfs.write(blk, client, fd, src) {
        Ok(n) => encode_reply(n as i64, &[]),
        Err(e) => encode_reply(map_err(e), &[]),
    }
}

fn handle_unlink(vfs: &mut Vfs, blk: &mut UserBlock, req: &IpcMessage) -> IpcMessage {
    let plen = (u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize).min(32);
    let Ok(path) = core::str::from_utf8(&req.data[4..4 + plen]) else {
        return encode_reply(ERR_INVALID_ARG, &[]);
    };
    match vfs.unlink(blk, path) {
        Ok(()) => encode_reply(0, &[]),
        Err(e) => encode_reply(map_err(e), &[]),
    }
}

fn handle_list(vfs: &Vfs, req: &IpcMessage) -> IpcMessage {
    let idx = u32::from_le_bytes(req.data[0..4].try_into().unwrap()) as usize;
    let Some(info) = vfs.list_entry(idx) else {
        return encode_reply(0, &[]);
    };
    encode_dir_entry(&info)
}
