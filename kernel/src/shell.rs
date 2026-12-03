use core::fmt::Write;
use hal::mem::{HhdmOffset, KernelImageBases, MemorySummary};
use hal::{EarlyConsole, Platform};

/// Snapshot of boot telemetry displayed by the interactive monitor shell.
pub struct SystemSnapshot {
    pub arch_name: &'static str,
    pub limine_supported: bool,
    pub bootloader_name: Option<&'static str>,
    pub bootloader_version: Option<&'static str>,
    pub hhdm: Option<HhdmOffset>,
    pub kernel_bases: Option<KernelImageBases>,
    pub mem_summary: MemorySummary,
}

/// Interactive serial monitor loop running inside the kernel.
pub fn run_monitor<P: Platform, F>(
    console: &mut P::Console,
    snapshot: &SystemSnapshot,
    mut print_memmap: F,
) -> !
where
    F: FnMut(&mut P::Console),
{
    let mut line = [0u8; 128];
    let mut len = 0usize;
    let mut cmd_count: u64 = 0;
    let mut idle_polls: u64 = 0;
    let mut last_was_cr = false;

    let _ = writeln!(
        console,
        "[shell] arkon-os interactive monitor ready (type 'help')"
    );
    let _ = write!(console, "arkon> ");

    loop {
        let Some(byte) = console.try_read_byte() else {
            idle_polls = idle_polls.wrapping_add(1);
            P::cpu_relax();
            continue;
        };

        if byte == b'\n' && last_was_cr {
            last_was_cr = false;
            continue;
        }
        last_was_cr = byte == b'\r';

        match byte {
            b'\r' | b'\n' => {
                let _ = writeln!(console);
                let cmd = core::str::from_utf8(&line[..len]).unwrap_or("").trim();
                if !cmd.is_empty() {
                    cmd_count += 1;
                    dispatch::<P, _>(
                        console,
                        cmd,
                        snapshot,
                        cmd_count,
                        idle_polls,
                        &mut print_memmap,
                    );
                }
                len = 0;
                let _ = write!(console, "arkon> ");
            }
            0x08 | 0x7f => {
                if len > 0 {
                    len -= 1;
                    let _ = write!(console, "\x08 \x08");
                }
            }
            0x20..=0x7e if len < line.len() => {
                line[len] = byte;
                len += 1;
                console.write_byte(byte);
            }
            _ => {}
        }
    }
}

fn dispatch<P: Platform, F>(
    console: &mut P::Console,
    cmd: &str,
    snapshot: &SystemSnapshot,
    cmd_count: u64,
    idle_polls: u64,
    print_memmap: &mut F,
) where
    F: FnMut(&mut P::Console),
{
    match cmd {
        "help" => {
            let _ = writeln!(
                console,
                "commands: help | info | mem | stats | trap | fault | panic | halt\n\
                 tip: press Ctrl-A c in terminal for the QEMU hardware monitor"
            );
        }
        "info" => {
            let _ = writeln!(console, "arch: {}", snapshot.arch_name);
            let _ = writeln!(
                console,
                "limine_base_supported: {}",
                snapshot.limine_supported
            );
            if let (Some(name), Some(ver)) = (snapshot.bootloader_name, snapshot.bootloader_version)
            {
                let _ = writeln!(console, "bootloader: {name} {ver}");
            }
            if let Some(hhdm) = snapshot.hhdm {
                let _ = writeln!(console, "hhdm_offset: {:#018x}", hhdm.as_u64());
            }
            if let Some(bases) = snapshot.kernel_bases {
                let _ = writeln!(
                    console,
                    "kernel_bases: phys={:#012x} virt={:#018x}",
                    bases.phys_base.as_u64(),
                    bases.virt_base.as_u64()
                );
            }
        }
        "mem" => {
            print_memmap(console);
        }
        "stats" => {
            let s = &snapshot.mem_summary;
            let _ = writeln!(
                console,
                "stats: commands={cmd_count} idle_polls={idle_polls} regions={} usable={} KiB kernel={} KiB reclaimable={} KiB",
                s.region_count,
                s.usable_bytes / 1024,
                s.kernel_and_modules_bytes / 1024,
                (s.bootloader_reclaimable_bytes + s.acpi_reclaimable_bytes) / 1024,
            );
        }
        "trap" => {
            let _ = writeln!(console, "[shell] triggering breakpoint trap...");
            P::trigger_breakpoint();
            let _ = writeln!(console, "[shell] resumed cleanly after breakpoint");
        }
        "fault" => {
            let _ = writeln!(console, "[shell] triggering invalid-opcode fault...");
            P::trigger_invalid_opcode();
        }
        "panic" => {
            panic!("user-triggered panic test from arkon> prompt");
        }
        "halt" => {
            let _ = writeln!(console, "[boot] halting CPU");
            P::halt_forever();
        }
        other => {
            let _ = writeln!(console, "[err] unknown command '{other}' (try 'help')");
        }
    }
}
