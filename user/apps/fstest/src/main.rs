#![no_std]
#![no_main]

use arkon_sdk::{
    FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FsDirEntryInfo, fs_close, fs_list,
    fs_open, fs_read, fs_unlink, fs_write, println,
};

arkon_sdk::entry!(main);

fn main() -> i32 {
    // Verify `/initrd` is strictly read-only.
    let ro_err = fs_open(
        "/initrd/hello",
        FS_OPEN_READ | FS_OPEN_WRITE | FS_OPEN_TRUNC,
    );

    // Verify reading ELF header from `/initrd/hello`.
    let rfd = fs_open("/initrd/hello", FS_OPEN_READ);
    let mut magic = [0u8; 4];
    let elf_ok = if rfd >= 0 {
        let n = fs_read(rfd as u32, &mut magic);
        let _ = fs_close(rfd as u32);
        n == 4 && &magic == b"\x7fELF"
    } else {
        false
    };

    // Create/write a persistent file `/disk/note.txt`, read it back, list, and test temp scrub.
    let wfd = fs_open(
        "/disk/note.txt",
        FS_OPEN_READ | FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC,
    );
    if wfd < 0 {
        println!("[elf:fstest] open /disk/note.txt failed: {wfd}");
        return 1;
    }
    let payload = b"arkon-os persistent file";
    let written = fs_write(wfd as u32, payload);
    let _ = fs_close(wfd as u32);

    let rfd2 = fs_open("/disk/note.txt", FS_OPEN_READ);
    let mut back = [0u8; 32];
    let read_n = if rfd2 >= 0 {
        let n = fs_read(rfd2 as u32, &mut back);
        let _ = fs_close(rfd2 as u32);
        n
    } else {
        -1
    };
    let read_ok = read_n as usize == payload.len() && &back[..payload.len()] == payload;

    // Create + unlink temp file to exercise Ring 3 unlink.
    let tfd = fs_open("/disk/tmp", FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC);
    if tfd >= 0 {
        let _ = fs_write(tfd as u32, b"tmp");
        let _ = fs_close(tfd as u32);
    }
    let unlink_ok = fs_unlink("/disk/tmp") == 0;

    let mut entry = FsDirEntryInfo::zeroed();
    let has_entry = fs_list(0, &mut entry, false) == 1;

    println!(
        "[elf:fstest] initrd_ro_denied={} initrd_elf={} written={written} disk_rw={read_ok} unlink={unlink_ok} list={has_entry}",
        ro_err < 0,
        elf_ok
    );
    0
}
