#![no_std]
#![no_main]

use arkon_sdk::{
    FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FsClient, PROT_EXEC, PROT_READ,
    PROT_WRITE, block_info, get_dom, mmap, munmap, println,
};

arkon_sdk::entry!(main);

fn main() -> i32 {
    // 1. Verify least privilege: `fstest` must NOT hold `Cap::BlockIo`.
    let block_denied = block_info() < 0;

    // 2. Test dynamic `SYS_MMAP`, strict `W^X`, and `SYS_MUNMAP`.
    let wx_denied = mmap(0, 4096, PROT_WRITE | PROT_EXEC) < 0;
    let mapped_addr = mmap(0, 8192, PROT_READ | PROT_WRITE);
    let mmap_rw_ok = if mapped_addr > 0 {
        let ptr = mapped_addr as *mut u64;
        // SAFETY: kernel mapped 2 RW user pages at `mapped_addr`.
        let val = unsafe {
            ptr.write_volatile(0xCAFE_BABE_1234_5678);
            ptr.add(512).write_volatile(0xDEAD_BEEF_9988_7766);
            (ptr.read_volatile(), ptr.add(512).read_volatile())
        };
        let unmap_ok = munmap(mapped_addr as u64, 8192) == 0;
        val == (0xCAFE_BABE_1234_5678, 0xDEAD_BEEF_9988_7766) && unmap_ok
    } else {
        false
    };

    // 3. Test persistent `/disk` storage exclusively via Ring 3 `fs_srv` IPC handle 0.
    let Ok(fs) = FsClient::connect(0) else {
        println!("[elf:fstest] failed to connect IPC reply channel");
        return 1;
    };

    let Ok(fd) = fs.open(
        "/disk/ring3_ipc.txt",
        FS_OPEN_READ | FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC,
    ) else {
        println!("[elf:fstest] IPC open /disk/ring3_ipc.txt failed");
        return 2;
    };
    let payload = b"persisted via Ring 3 fs_srv IPC! (>56 byte multi-chunk transfer test)";
    let wrote = fs.write(fd, payload).unwrap_or(0);
    let _ = fs.close(fd);

    let mut back = [0u8; 80];
    let read_ok = fs
        .open("/disk/ring3_ipc.txt", FS_OPEN_READ)
        .ok()
        .is_some_and(|rfd| {
            let n = fs.read(rfd, &mut back[..payload.len()]).unwrap_or(0);
            let _ = fs.close(rfd);
            n == payload.len() && &back[..payload.len()] == payload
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
        "[elf:fstest] dom#{} block_denied={block_denied} wx_denied={wx_denied} mmap_rw={mmap_rw_ok} ipc_wrote={wrote} ipc_rw={read_ok} list={listed} unlink={tmp_ok}",
        get_dom()
    );
    0
}
