//! Execute ELF64 user binaries loaded from the Limine boot initrd module.

use hal::isolation::{Cap, CapSet};

use crate::{initrd, kprintln, runtime};

/// Print all executable files bundled in the boot initrd archive.
pub(super) fn list_apps(archive: Option<&[u8]>) {
    let Some(bytes) = archive else {
        kprintln!("[initrd] no initrd module loaded");
        return;
    };
    let mut count = 0usize;
    initrd::for_each_file(bytes, |name, data| {
        kprintln!("  {:<16} {} B", name, data.len());
        count += 1;
    });
    if count == 0 {
        kprintln!("[initrd] archive is empty");
    }
}

/// Parse, isolate, and run a named ELF64 application from the boot initrd archive.
pub(super) fn exec_app(archive: Option<&[u8]>, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        kprintln!("usage: exec <app>");
        return;
    }

    let Some(bytes) = archive else {
        kprintln!("[err] no initrd module loaded");
        return;
    };
    let Some(elf_bytes) = initrd::find_file(bytes, name) else {
        kprintln!("[err] app '{name}' not found in initrd (try 'apps')");
        return;
    };

    let mut caps = CapSet::of(Cap::ConsoleIo)
        .with(Cap::Ipc)
        .with(Cap::MemAlloc);
    if name == "init" {
        caps = caps
            .with(Cap::TaskControl)
            .with(Cap::BlockIo)
            .with(Cap::NetIo)
            .with(Cap::Net);
    } else if name == "fs_srv" {
        caps = caps.with(Cap::BlockIo);
    } else if name == "net_srv" {
        caps = caps.with(Cap::NetIo);
    }

    match runtime::spawn_elf_app("elf-app", elf_bytes, &[], caps, 64, &[]) {
        Ok((dom, tid)) => {
            kprintln!("[elf] spawned '{}' th#{} dom#{}", name, tid.0, dom.0);
            let _ = runtime::wait_domain(dom);
        }
        Err(err) => {
            kprintln!("[err] exec '{}' failed: {err}", name);
        }
    }
}
