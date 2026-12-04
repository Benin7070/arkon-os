//! Built-in filesystem, heap/mmap tests, pipeline, and `/disk` ELF runner for `ash`.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use arkon_sdk::{
    CapSet, EndpointRights, FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FsClient,
    PROT_EXEC, PROT_READ, PROT_WRITE, ipc_close, ipc_create, mmap, munmap, println, spawn_ex,
    wait_domain,
};

pub fn cmd_ls(fs: Option<&FsClient>) {
    let Some(fs) = fs else {
        println!("[ash] fs_srv disconnected");
        return;
    };
    let mut idx = 0u32;
    let mut count = 0u32;
    while let Ok(Some(info)) = fs.list_entry(idx) {
        let name = core::str::from_utf8(&info.name[..info.name_len as usize]).unwrap_or("?");
        println!("  /disk/{:<20} {} B", name, info.size);
        idx += 1;
        count += 1;
    }
    if count == 0 {
        println!("[ash] /disk is empty");
    }
}

pub fn cmd_cat(fs: Option<&FsClient>, path: &str) {
    let Some(fs) = fs else {
        return;
    };
    let Ok(fd) = fs.open(path, FS_OPEN_READ) else {
        println!("[ash] cannot open '{path}'");
        return;
    };
    let mut buf = [0u8; 512];
    loop {
        match fs.read(fd, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let _ = arkon_sdk::write(&buf[..n]);
            }
        }
    }
    println!();
    let _ = fs.close(fd);
}

pub fn cmd_write(fs: Option<&FsClient>, rest: &str) {
    let Some(fs) = fs else {
        return;
    };
    let mut parts = rest.trim_start().splitn(2, ' ');
    let Some(path) = parts.next().filter(|s| !s.is_empty()) else {
        println!("usage: write <file> <text>");
        return;
    };
    let text = parts.next().unwrap_or("");
    let Ok(fd) = fs.open(path, FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC) else {
        println!("[ash] cannot open '{path}'");
        return;
    };
    match fs.write(fd, text.as_bytes()) {
        Ok(n) => println!("[ash] wrote {n} B to {path}"),
        Err(e) => println!("[ash] write failed: {e}"),
    }
    let _ = fs.close(fd);
}

pub fn cmd_rm(fs: Option<&FsClient>, path: &str) {
    let Some(fs) = fs else {
        return;
    };
    match fs.unlink(path) {
        Ok(()) => println!("[ash] unlinked {path}"),
        Err(e) => println!("[ash] rm failed: {e}"),
    }
}

pub fn cmd_mmaptest() {
    let wx_rej = mmap(0, 4096, PROT_WRITE | PROT_EXEC) < 0;
    let addr = mmap(0, 4096, PROT_READ | PROT_WRITE);
    if addr <= 0 {
        println!("[ash] mmaptest failed: {addr}");
        return;
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, 4096) };
    slice[0] = 0xAA;
    slice[4095] = 0x55;
    let unmap_ok = munmap(addr as u64, 4096) == 0;
    println!("[ash] mmaptest wx_rejected={wx_rej} rw_ok=true unmap_ok={unmap_ok}");
}

pub fn cmd_heaptest() {
    let mut items: Vec<String> = Vec::new();
    for i in 0..8u8 {
        items.push(alloc::format!("item-{i}"));
    }
    let big = Box::new([0x5Au8; 2048]);
    let ok = items.len() == 8 && items[7] == "item-7" && big[2047] == 0x5A;
    drop(big);
    drop(items);
    println!("[ash] heaptest alloc_ok={ok}");
}

/// Write a tiny self-contained static W^X ELF64 binary onto `/disk/<name>` for testing disk execution.
pub fn cmd_mkbin(fs: Option<&FsClient>, name: &str) {
    let Some(fs) = fs else {
        println!("[ash] fs_srv disconnected");
        return;
    };
    let name = name.trim();
    if name.is_empty() {
        println!("usage: mkbin <filename>");
        return;
    }
    let elf = build_sample_elf64();
    let Ok(fd) = fs.open(name, FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC) else {
        println!("[ash] cannot create '{name}'");
        return;
    };
    let res = fs.write(fd, &elf);
    let _ = fs.close(fd);
    match res {
        Ok(n) => println!("[ash] wrote ELF64 binary /disk/{name} ({n} B, exit=7)"),
        Err(e) => println!("[ash] mkbin failed: {e}"),
    }
}

pub fn cmd_run(fs: Option<&FsClient>, spec: &str) -> i32 {
    let mut parts = spec.trim().splitn(2, ' ');
    let target = parts.next().unwrap_or("").trim();
    let args = parts.next().unwrap_or("").trim();
    if target.is_empty() {
        println!("usage: run <app|/disk/file> [args]");
        return -1;
    }

    let caps = CapSet::worker_default();
    let pass_fs = matches!(target, "fstest") || target.starts_with("/disk/");
    let fs_grant = if pass_fs {
        fs.map(|c| {
            (
                c.endpoint(),
                EndpointRights::SEND.union(EndpointRights::GRANT),
            )
        })
    } else {
        None
    };

    let dom = if let Some(disk_path) = target.strip_prefix("/disk/") {
        let Some(fs_client) = fs else {
            println!("[ash] fs_srv disconnected");
            return -1;
        };
        let Some(elf_bytes) = read_disk_file(fs_client, disk_path) else {
            println!("[ash] cannot read /disk/{disk_path}");
            return -1;
        };
        spawn_ex(
            "disk-elf",
            Some(&elf_bytes),
            args,
            caps,
            128,
            [fs_grant, None],
        )
    } else {
        spawn_ex(target, None, args, caps, 128, [fs_grant, None])
    };

    if dom > 0 {
        let code = wait_domain(dom as u16);
        println!("[ash] '{target}' exited status={code}");
        code
    } else {
        println!("[ash] spawn '{target}' failed: {dom}");
        dom as i32
    }
}

pub fn cmd_pipeline(left: &str, right: &str) -> i32 {
    let (l_app, l_args) = split_prog_args(left);
    let (r_app, r_args) = split_prog_args(right);
    if l_app.is_empty() || r_app.is_empty() {
        println!("usage: <app> [args] | <app> [args]");
        return -1;
    }
    let pipe_ep = ipc_create(EndpointRights::all());
    if pipe_ep < 0 {
        println!("[ash] pipe create failed: {pipe_ep}");
        return -1;
    }
    let ep = pipe_ep as u32;
    let caps = CapSet::worker_default();
    let left_arg = alloc::format!("pipe-out:{l_args}");
    let right_arg = alloc::format!("pipe-in:{r_args}");

    let d1 = spawn_ex(
        l_app,
        None,
        &left_arg,
        caps,
        128,
        [Some((ep, EndpointRights::SEND)), None],
    );
    let d2 = spawn_ex(
        r_app,
        None,
        &right_arg,
        caps,
        128,
        [Some((ep, EndpointRights::RECV)), None],
    );
    let _ = ipc_close(ep);

    if d1 > 0 {
        let _ = wait_domain(d1 as u16);
    }
    if d2 > 0 {
        wait_domain(d2 as u16)
    } else {
        println!("[ash] pipeline failed: d1={d1} d2={d2}");
        -1
    }
}

fn split_prog_args(s: &str) -> (&str, &str) {
    let mut parts = s.trim().splitn(2, ' ');
    let p = parts.next().unwrap_or("").trim();
    let a = parts.next().unwrap_or("").trim();
    (p, a)
}

fn read_disk_file(fs: &FsClient, path: &str) -> Option<Vec<u8>> {
    let fd = fs.open(path, FS_OPEN_READ).ok()?;
    let st = fs.stat(fd).ok()?;
    let mut out = Vec::with_capacity(st.size as usize);
    let mut chunk = [0u8; 512];
    while let Ok(n) = fs.read(fd, &mut chunk) {
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    let _ = fs.close(fd);
    (!out.is_empty()).then_some(out)
}

fn build_sample_elf64() -> [u8; 175] {
    let total_len: u64 = 175;
    let mut b = [0u8; 175];
    // ELF64 header
    b[0..4].copy_from_slice(b"\x7fELF");
    b[4] = 2; // 64-bit
    b[5] = 1; // little-endian
    b[6] = 1; // EV_CURRENT
    b[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    b[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    b[20..24].copy_from_slice(&1u32.to_le_bytes());
    b[24..32].copy_from_slice(&0x40_0078u64.to_le_bytes()); // e_entry
    b[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    b[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    b[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    b[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

    // Program header: single R|X PT_LOAD covering headers + code + string
    let ph = &mut b[64..120];
    ph[0..4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    ph[4..8].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
    ph[8..16].copy_from_slice(&0u64.to_le_bytes()); // p_offset
    ph[16..24].copy_from_slice(&0x40_0000u64.to_le_bytes()); // p_vaddr
    ph[24..32].copy_from_slice(&0x40_0000u64.to_le_bytes()); // p_paddr
    ph[32..40].copy_from_slice(&total_len.to_le_bytes()); // p_filesz
    ph[40..48].copy_from_slice(&total_len.to_le_bytes()); // p_memsz
    ph[48..56].copy_from_slice(&0x1000u64.to_le_bytes()); // p_align

    // Entry code at offset 0x78 (0x40_0078): SYS_WRITE("[disk-elf] ok\n", 14), SYS_EXIT(7)
    let code: [u8; 41] = [
        0x48, 0xC7, 0xC0, 0x01, 0x00, 0x00, 0x00, // mov rax, 1 (Write)
        0x48, 0x8D, 0x3D, 0x1B, 0x00, 0x00, 0x00, // lea rdi, [rip + 0x1B] -> 0x40_00A1
        0x48, 0xC7, 0xC6, 0x0E, 0x00, 0x00, 0x00, // mov rsi, 14
        0x31, 0xD2, // xor edx, edx
        0x0F, 0x05, // syscall
        0x48, 0xC7, 0xC0, 0x04, 0x00, 0x00, 0x00, // mov rax, 4 (Exit)
        0x48, 0xC7, 0xC7, 0x07, 0x00, 0x00, 0x00, // mov rdi, 7
        0x0F, 0x05, // syscall
    ];
    b[120..161].copy_from_slice(&code);
    b[161..175].copy_from_slice(b"[disk-elf] ok\n");
    b
}
