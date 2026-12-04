#![no_std]
#![no_main]

use arkon_sdk::{
    EndpointRights, FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FS_SEEK_CUR,
    FS_SEEK_END, FS_SEEK_SET, FsClient, PROT_EXEC, PROT_READ, PROT_WRITE, block_info, get_dom,
    ipc_close, ipc_grant, mmap, munmap, println, shm_create, shm_map, shm_unmap,
};

arkon_sdk::entry!(main);

fn main() -> i32 {
    let dom = get_dom() as u16;
    // 1. Privilege & VMM/SHM guardrails.
    let block_denied = block_info() < 0;
    let wx_denied = mmap(0, 4096, PROT_WRITE | PROT_EXEC) < 0;
    let unmap_bad_denied =
        munmap(0x0000_0020_0000_0000, 4096) < 0 && shm_unmap(0x0000_0010_0000_0000) < 0;

    let shm_guards_ok = {
        let h = shm_create(4096, EndpointRights::all());
        let exec_denied = h >= 0 && shm_map(h as u32, 0, PROT_EXEC) < 0;
        let grant_denied = h >= 0 && ipc_grant(h as u32, dom, EndpointRights::READ) < 0;
        let direct_ro = shm_create(4096, EndpointRights::READ);
        let ro_write_denied =
            direct_ro >= 0 && shm_map(direct_ro as u32, 0, PROT_READ | PROT_WRITE) < 0;
        let ro_read_ok = direct_ro >= 0 && {
            let a = shm_map(direct_ro as u32, 0, PROT_READ);
            a > 0 && shm_unmap(a as u64) == 0
        };
        if direct_ro >= 0 {
            let _ = ipc_close(direct_ro as u32);
        }
        if h >= 0 {
            let _ = ipc_close(h as u32);
        }
        exec_denied && grant_denied && ro_write_denied && ro_read_ok
    };

    let mapped_addr = mmap(0, 8192, PROT_READ | PROT_WRITE);
    let mmap_rw_ok = if mapped_addr > 0 {
        let ptr = mapped_addr as *mut u64;
        // SAFETY: kernel mapped 2 RW user pages at `mapped_addr`.
        let val = unsafe {
            ptr.write_volatile(0xCAFE_BABE_1234_5678);
            ptr.add(512).write_volatile(0xDEAD_BEEF_9988_7766);
            (ptr.read_volatile(), ptr.add(512).read_volatile())
        };
        munmap(mapped_addr as u64, 8192) == 0
            && val == (0xCAFE_BABE_1234_5678, 0xDEAD_BEEF_9988_7766)
    } else {
        false
    };

    // 2. Multi-SHM-round (>4 KiB: 6000 B) read/write, seek, mid-file patch, and stat via `fs_srv`.
    let Ok(fs) = FsClient::connect(0) else {
        println!("[elf:fstest] failed to connect SHM FS client");
        return 1;
    };
    let Ok(fd) = fs.open(
        "/disk/ring3_ipc.txt",
        FS_OPEN_READ | FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC,
    ) else {
        println!("[elf:fstest] IPC open /disk/ring3_ipc.txt failed");
        return 2;
    };

    let mut payload = [0u8; 6000];
    for (i, b) in payload.iter_mut().enumerate() {
        *b = b'A' + (i % 26) as u8;
    }
    let wrote = fs.write(fd, &payload).unwrap_or(0);
    let stat_ok = fs
        .stat(fd)
        .is_ok_and(|st| st.size == 6000 && st.cursor == 6000);
    let seek_ok = fs.seek(fd, -100, FS_SEEK_END) == Ok(5900)
        && fs.seek(fd, 50, FS_SEEK_CUR) == Ok(5950)
        && fs.seek(fd, 123, FS_SEEK_SET) == Ok(123);
    // Mid-file patch at offset 123.
    let patch_ok = fs.write(fd, b"PATCHED!") == Ok(8);
    payload[123..131].copy_from_slice(b"PATCHED!");
    let _ = fs.close(fd);

    let mut back = [0u8; 6000];
    let read_ok = fs
        .open("/disk/ring3_ipc.txt", FS_OPEN_READ)
        .ok()
        .is_some_and(|rfd| {
            let n = fs.read(rfd, &mut back).unwrap_or(0);
            let _ = fs.close(rfd);
            n == payload.len() && back == payload
        });

    let listed = fs.list_entry(0).ok().flatten().is_some();
    let tmp_ok = fs
        .open(
            "/disk/tmp_ipc",
            FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC,
        )
        .ok()
        .is_some_and(|tfd| {
            let _ = fs.write(tfd, b"tmp");
            let _ = fs.close(tfd);
            fs.unlink("/disk/tmp_ipc").is_ok()
        });

    println!(
        "[elf:fstest] dom#{dom} block_denied={block_denied} wx_denied={wx_denied} unmap_guard={unmap_bad_denied} shm_guards={shm_guards_ok} mmap_rw={mmap_rw_ok} shm_wrote={wrote} patch={patch_ok} shm_rw={read_ok} stat={stat_ok} seek={seek_ok} list={listed} unlink={tmp_ok}"
    );
    0
}
