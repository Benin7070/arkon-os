//! Interactive serial monitor shell running in kernel thread context.

use hal::Platform;
use hal::isolation::Cap;
use hal::mem::{HhdmOffset, KernelImageBases, MemorySummary};
use sched::MAX_THREADS;

use crate::{drivers, kprint, kprintln, runtime};

mod elf_exec;
mod mem_tests;
mod user_tests;

/// Snapshot of boot telemetry displayed by the interactive monitor shell.
pub struct SystemSnapshot {
    pub arch_name: &'static str,
    pub limine_supported: bool,
    pub bootloader_name: Option<&'static str>,
    pub bootloader_version: Option<&'static str>,
    pub hhdm: Option<HhdmOffset>,
    pub kernel_bases: Option<KernelImageBases>,
    pub mem_summary: MemorySummary,
    pub initrd: Option<&'static [u8]>,
}

/// Interactive serial monitor loop running inside the `kernel-monitor` thread.
pub fn run_monitor<P: Platform, F>(snapshot: &SystemSnapshot, mut print_memmap: F) -> !
where
    F: FnMut(),
{
    let mut line = [0u8; 128];
    let mut len = 0usize;
    let mut cmd_count: u64 = 0;
    let mut idle_sleeps: u64 = 0;
    let mut last_was_cr = false;

    kprintln!("[shell] arkon-os interactive monitor ready (type 'help')");
    kprint!("arkon> ");

    loop {
        let _ = runtime::reap_exited_threads();

        let next_byte = runtime::try_read_console_byte();
        let Some(byte) = next_byte else {
            idle_sleeps = idle_sleeps.wrapping_add(1);
            runtime::sleep_ticks(1);
            continue;
        };

        if byte == b'\n' && last_was_cr {
            last_was_cr = false;
            continue;
        }
        last_was_cr = byte == b'\r';

        match byte {
            b'\r' | b'\n' => {
                kprintln!();
                let cmd = core::str::from_utf8(&line[..len]).unwrap_or("").trim();
                if !cmd.is_empty() {
                    cmd_count += 1;
                    dispatch::<P, _>(cmd, snapshot, cmd_count, idle_sleeps, &mut print_memmap);
                }
                len = 0;
                kprint!("arkon> ");
            }
            0x08 | 0x7f => {
                if len > 0 {
                    len -= 1;
                    kprint!("\x08 \x08");
                }
            }
            0x20..=0x7e if len < line.len() => {
                line[len] = byte;
                len += 1;
                runtime::console_write_byte(byte);
            }
            _ => {}
        }
    }
}

fn dispatch<P: Platform, F>(
    cmd: &str,
    snapshot: &SystemSnapshot,
    cmd_count: u64,
    idle_sleeps: u64,
    print_memmap: &mut F,
) where
    F: FnMut(),
{
    match cmd {
        "help" => {
            kprintln!(
                "commands: help | info | cpus | clear | lspci | blktest | mem | memtest | vmemtest | heaptest | stats | threads | apps | exec <app> | spawn | isotest | usertest | ipctest | trap | fault | panic | halt | shutdown\n\
                 tip: press Ctrl-A c in terminal for the QEMU hardware monitor"
            );
        }
        "cpus" => print_cpus::<P>(),
        "clear" => runtime::clear_framebuffer(),
        "lspci" => drivers::list_pci(),
        "blktest" => drivers::run_blktest(),
        "info" => print_info(snapshot),
        "mem" => print_memmap(),
        "memtest" => mem_tests::run_memtest(),
        "vmemtest" => mem_tests::run_vmemtest(),
        "heaptest" => mem_tests::run_heaptest(),
        "stats" => print_stats(snapshot, cmd_count, idle_sleeps),
        "tasks" | "threads" => print_threads(),
        "apps" | "ls" => elf_exec::list_apps(snapshot.initrd),
        cmd if cmd == "exec" || cmd.starts_with("exec ") => {
            let name = cmd.strip_prefix("exec").unwrap_or("").trim();
            elf_exec::exec_app(snapshot.initrd, name);
        }
        "spawn" => mem_tests::spawn_demo_worker(),
        "isotest" => mem_tests::run_isolation_test(),
        "usertest" => user_tests::run_user_test(),
        "ipctest" => user_tests::run_ipc_test(),
        "trap" => {
            kprintln!("[shell] triggering breakpoint trap...");
            P::trigger_breakpoint();
            kprintln!("[shell] resumed cleanly after breakpoint");
        }
        "fault" => {
            kprintln!("[shell] triggering invalid-opcode fault...");
            P::trigger_invalid_opcode();
        }
        "panic" => {
            panic!("user-triggered panic test from arkon> prompt");
        }
        "halt" => {
            kprintln!("[boot] halting CPU");
            P::disable_interrupts();
            P::halt_forever();
        }
        "shutdown" | "exit" => {
            if let Err(err) = runtime::require_cap(Cap::SysAdmin) {
                kprintln!("[sec] shutdown denied: {err:?}");
                return;
            }
            kprintln!("[boot] powering off system...");
            P::shutdown();
        }
        other => {
            kprintln!("[err] unknown command '{other}' (try 'help')");
        }
    }
}

fn print_info(snapshot: &SystemSnapshot) {
    kprintln!("arch: {}", snapshot.arch_name);
    kprintln!("limine_base_supported: {}", snapshot.limine_supported);
    if let (Some(name), Some(ver)) = (snapshot.bootloader_name, snapshot.bootloader_version) {
        kprintln!("bootloader: {name} {ver}");
    }
    if let Some(hhdm) = snapshot.hhdm {
        kprintln!("hhdm_offset: {:#018x}", hhdm.as_u64());
    }
    if let Some(bases) = snapshot.kernel_bases {
        kprintln!(
            "kernel_bases: phys={:#012x} virt={:#018x}",
            bases.phys_base.as_u64(),
            bases.virt_base.as_u64()
        );
    }
}

fn print_stats(snapshot: &SystemSnapshot, cmd_count: u64, idle_sleeps: u64) {
    let s = &snapshot.mem_summary;
    let ss = runtime::sched_stats();
    kprintln!(
        "stats: commands={cmd_count} idle_sleeps={idle_sleeps} ticks={} switches={} runnable={} blocked={}",
        ss.total_ticks,
        ss.context_switches,
        ss.runnable_threads,
        ss.blocked_threads
    );
    kprintln!(
        "ram:   regions={} usable={} KiB kernel={} KiB reclaimable={} KiB",
        s.region_count,
        s.usable_bytes / 1024,
        s.kernel_and_modules_bytes / 1024,
        (s.bootloader_reclaimable_bytes + s.acpi_reclaimable_bytes) / 1024,
    );
    if let Some(fs) = runtime::frame_stats() {
        kprintln!(
            "frames: regions={} total={} used={} free={} metadata={} B",
            fs.regions,
            fs.total_frames,
            fs.allocated_frames,
            fs.free_frames,
            fs.metadata_bytes
        );
    }
    let hs = crate::heap_stats();
    kprintln!(
        "heap:   total={} B used={} B free={} B allocs={} free_blocks={}",
        hs.total_bytes,
        hs.used_bytes,
        hs.free_bytes,
        hs.active_allocs,
        hs.free_blocks
    );
    let is = runtime::ipc_stats();
    kprintln!(
        "ipc:    active_endpoints={} active_shm={} sent={} received={} blk_irqs={} net_irqs={}",
        is.active_endpoints,
        is.active_shm,
        is.messages_sent,
        is.messages_received,
        drivers::irq_count(),
        drivers::net_irq_count()
    );
}

fn print_cpus<P: Platform>() {
    let online = P::cpu_count();
    let me = P::cpu_id();
    let mut table = [None; MAX_THREADS];
    let _ = runtime::sched_snapshot(&mut table);
    kprintln!(
        "[smp] online_cpus={online} active_cpu={me} blk_irqs={} ps2_irqs={} net_irqs={}",
        drivers::irq_count(),
        drivers::ps2_irq_count(),
        drivers::net_irq_count()
    );
    for (slot, tcb) in table.iter().enumerate() {
        if slot < online
            && let Some(t) = tcb
        {
            kprintln!(
                "  cpu#{slot} idle_ticks={} sw={} state={}",
                t.ticks,
                t.switches,
                t.state.as_str()
            );
        }
    }
}

fn print_threads() {
    let reaped = runtime::reap_exited_threads();
    if reaped > 0 {
        kprintln!("[sched] reaped {reaped} exited thread(s)");
    }

    let ss = runtime::sched_stats();
    kprintln!(
        "[sched] hz={} ticks={} switches={} runnable={} blocked={} exited={}",
        runtime::TIMER_HZ,
        ss.total_ticks,
        ss.context_switches,
        ss.runnable_threads,
        ss.blocked_threads,
        ss.exited_threads
    );

    let mut buf = [None; MAX_THREADS];
    let _ = runtime::sched_snapshot(&mut buf);
    for t in buf.iter().flatten() {
        let dom = runtime::domain_info(t.domain);
        let (dom_name, caps, used_f, quota_f) = match dom {
            Some(d) => (d.name, d.caps.bits(), d.used_frames, d.quota_frames),
            None => ("?", 0, 0, 0),
        };
        kprintln!(
            "  th#{:<2} {:<15} ring={} prio={:<6} state={:<7} dom={}({:#x}) frames={}/{} ticks={} sw={}",
            t.id.0,
            t.name,
            if t.is_user { "u3" } else { "k0" },
            t.priority.as_str(),
            t.state.as_str(),
            dom_name,
            caps,
            used_f,
            if quota_f == usize::MAX { 0 } else { quota_f },
            t.ticks,
            t.switches
        );
    }
}
