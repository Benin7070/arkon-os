//! Monitor shell commands for persistent `/disk` and read-only `/initrd` VFS inspection.

use hal::isolation::DomainId;
use hal::syscall::{FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE};

use crate::{fs_rt, kprint, kprintln};

pub(super) fn cmd_format() {
    match fs_rt::format() {
        Ok(st) => {
            kprintln!(
                "[fs] formatted ArkonFS ({} sectors, data_lba={})",
                st.total_sectors,
                st.data_start_lba
            );
        }
        Err(err) => kprintln!("[err] format failed: {err:?}"),
    }
}

pub(super) fn cmd_ls(arg: &str) {
    let target = arg.trim();
    let show_initrd = target == "/initrd" || target == "initrd";
    let label = if show_initrd { "/initrd" } else { "/disk" };
    if !show_initrd && fs_rt::stats().is_none() {
        kprintln!("[fs] /disk not mounted");
        return;
    }

    let mut idx = 0usize;
    let mut count = 0usize;
    while let Some(info) = fs_rt::list_entry(idx, show_initrd) {
        let name = core::str::from_utf8(&info.name[..info.name_len as usize]).unwrap_or("?");
        kprintln!("  {label}/{:<18} {} B", name, info.size);
        idx += 1;
        count += 1;
    }
    if count == 0 {
        kprintln!("[fs] {label} is empty");
    }
}

pub(super) fn cmd_write(rest: &str) {
    let mut parts = rest.trim_start().splitn(2, ' ');
    let Some(path) = parts.next().filter(|s| !s.is_empty()) else {
        kprintln!("usage: write <file> <text>");
        return;
    };
    let text = parts.next().unwrap_or("");
    let dom = DomainId(0);
    let fd = match fs_rt::open(dom, path, FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC) {
        Ok(fd) => fd,
        Err(err) => {
            kprintln!("[err] open '{path}': {err:?}");
            return;
        }
    };
    match fs_rt::write(dom, fd, text.as_bytes()) {
        Ok(n) => kprintln!("[fs] wrote {n} B to {path}"),
        Err(err) => kprintln!("[err] write '{path}': {err:?}"),
    }
    let _ = fs_rt::close(dom, fd);
}

pub(super) fn cmd_cat(path: &str) {
    let path = path.trim();
    if path.is_empty() {
        kprintln!("usage: cat <path>");
        return;
    }
    let dom = DomainId(0);
    let fd = match fs_rt::open(dom, path, FS_OPEN_READ) {
        Ok(fd) => fd,
        Err(err) => {
            kprintln!("[err] open '{path}': {err:?}");
            return;
        }
    };
    let mut buf = [0u8; 256];
    loop {
        match fs_rt::read(dom, fd, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b.is_ascii_graphic() || b == b' ' || b == b'\n' || b == b'\t' {
                        kprint!("{}", b as char);
                    } else {
                        kprint!(".");
                    }
                }
            }
            Err(err) => {
                kprintln!("\n[err] read: {err:?}");
                break;
            }
        }
    }
    kprintln!();
    let _ = fs_rt::close(dom, fd);
}

pub(super) fn cmd_rm(path: &str) {
    let path = path.trim();
    if path.is_empty() {
        kprintln!("usage: rm <file>");
        return;
    }
    match fs_rt::unlink(path) {
        Ok(()) => kprintln!("[fs] unlinked and scrubbed {path}"),
        Err(err) => kprintln!("[err] rm '{path}': {err:?}"),
    }
}

pub(super) fn run_fstest() {
    let dom = DomainId(0);
    let fd = match fs_rt::open(
        dom,
        "/disk/_selftest",
        FS_OPEN_READ | FS_OPEN_WRITE | FS_OPEN_CREATE | FS_OPEN_TRUNC,
    ) {
        Ok(fd) => fd,
        Err(err) => {
            kprintln!("[err] fstest open failed: {err:?}");
            return;
        }
    };
    let payload = [0x5Au8; 640];
    let w_ok = fs_rt::write(dom, fd, &payload) == Ok(640);
    let _ = fs_rt::close(dom, fd);

    let r_ok = fs_rt::open(dom, "/disk/_selftest", FS_OPEN_READ)
        .map(|rfd| {
            let mut rx = [0u8; 640];
            let ok = fs_rt::read(dom, rfd, &mut rx) == Ok(640) && rx == payload;
            let _ = fs_rt::close(dom, rfd);
            ok
        })
        .unwrap_or(false);
    let rm_ok = fs_rt::unlink("/disk/_selftest").is_ok();
    kprintln!("[fs] fstest write_640B={w_ok} read_verify={r_ok} unlink_scrub={rm_ok}");
}
