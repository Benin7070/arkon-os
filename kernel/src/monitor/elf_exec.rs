//! Execute ELF64 user binaries loaded from the Limine boot initrd module.

use hal::isolation::{Cap, CapSet};
use hal::task::Priority;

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

    let caps = CapSet::of(Cap::ConsoleIo)
        .with(Cap::Ipc)
        .with(Cap::MemAlloc);
    let Ok(dom) = runtime::create_user_domain("elf-app", caps, 64) else {
        kprintln!("[err] failed to create user domain for '{name}'");
        return;
    };

    let (entry, stack_top) = match runtime::map_elf_image(dom, elf_bytes) {
        Ok(res) => res,
        Err(err) => {
            let _ = runtime::destroy_domain(dom);
            kprintln!("[err] ELF load failed for '{name}': {err}");
            return;
        }
    };

    match runtime::spawn_user_thread("elf-app", dom, Priority::Normal, entry, stack_top, 0) {
        Ok(tid) => {
            kprintln!(
                "[elf] spawned '{}' th#{} dom#{} entry={:#x}",
                name,
                tid.0,
                dom.0,
                entry
            );
            for _ in 0..200 {
                runtime::sleep_ms(10);
                let _ = runtime::reap_exited_threads();
                if runtime::domain_info(dom).is_none() {
                    break;
                }
            }
        }
        Err(err) => {
            let _ = runtime::destroy_domain(dom);
            kprintln!("[err] spawn_user_thread failed: {err}");
        }
    }
}
