#![no_std]
#![no_main]

use arkon_sdk::{
    CapSet, FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FsClient, PROT_EXEC,
    PROT_READ, PROT_WRITE, get_dom, mmap, munmap, print, println, read_console, spawn, wait_domain,
};

arkon_sdk::entry!(main);

fn main() -> i32 {
    let fs = FsClient::connect(0).ok();
    println!(
        "[ash] arkon-os Ring 3 shell (dom#{}) - type 'help' or 'exit'",
        get_dom()
    );
    print!("ash> ");

    let mut line = [0u8; 128];
    let mut len = 0usize;
    let mut last_cr = false;

    loop {
        let mut ch = [0u8; 1];
        if read_console(&mut ch, true) <= 0 {
            continue;
        }
        let byte = ch[0];
        if byte == b'\n' && last_cr {
            last_cr = false;
            continue;
        }
        last_cr = byte == b'\r';

        match byte {
            b'\r' | b'\n' => {
                println!();
                let cmd = core::str::from_utf8(&line[..len]).unwrap_or("").trim();
                if cmd == "exit" || cmd == "quit" {
                    break;
                }
                if !cmd.is_empty() {
                    dispatch(cmd, fs.as_ref());
                }
                len = 0;
                print!("ash> ");
            }
            0x08 | 0x7f => {
                if len > 0 {
                    len -= 1;
                    print!("\x08 \x08");
                }
            }
            0x20..=0x7E if len < line.len() => {
                line[len] = byte;
                len += 1;
                let _ = arkon_sdk::write(&[byte]);
            }
            _ => {}
        }
    }
    0
}

fn dispatch(cmd: &str, fs: Option<&FsClient>) {
    match cmd {
        "help" => println!(
            "ash commands: help | ls | cat <f> | write <f> <txt> | rm <f> | mmaptest | run <app> | exit"
        ),
        "ls" => cmd_ls(fs),
        "mmaptest" => cmd_mmaptest(),
        c if c.starts_with("cat ") => cmd_cat(fs, c.strip_prefix("cat ").unwrap_or("").trim()),
        c if c.starts_with("write ") => cmd_write(fs, c.strip_prefix("write ").unwrap_or("")),
        c if c.starts_with("rm ") => cmd_rm(fs, c.strip_prefix("rm ").unwrap_or("").trim()),
        c if c.starts_with("run ") => {
            let app = c.strip_prefix("run ").unwrap_or("").trim();
            let dom = spawn(app, CapSet::worker_default(), 64, None);
            if dom > 0 {
                let _ = wait_domain(dom as u16);
            } else {
                println!("[ash] spawn '{app}' failed: {dom}");
            }
        }
        other => println!("[ash] unknown '{other}' (try 'help')"),
    }
}

fn cmd_ls(fs: Option<&FsClient>) {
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

fn cmd_cat(fs: Option<&FsClient>, path: &str) {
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

fn cmd_write(fs: Option<&FsClient>, rest: &str) {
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

fn cmd_rm(fs: Option<&FsClient>, path: &str) {
    let Some(fs) = fs else {
        return;
    };
    match fs.unlink(path) {
        Ok(()) => println!("[ash] unlinked {path}"),
        Err(e) => println!("[ash] rm failed: {e}"),
    }
}

fn cmd_mmaptest() {
    let wx_rej = mmap(0, 4096, PROT_WRITE | PROT_EXEC) < 0;
    let addr = mmap(0, 4096, PROT_READ | PROT_WRITE);
    if addr <= 0 {
        println!("[ash] mmap failed: {addr}");
        return;
    }
    let ptr = addr as *mut u64;
    // SAFETY: newly mapped RW user page at `addr`.
    let got = unsafe {
        ptr.write_volatile(0x1122_3344_5566_7788);
        ptr.read_volatile()
    };
    let unm = munmap(addr as u64, 4096) == 0;
    println!(
        "[ash] mmaptest addr={:#x} rw_ok={} wx_rejected={wx_rej} munmap={unm}",
        addr,
        got == 0x1122_3344_5566_7788
    );
}
