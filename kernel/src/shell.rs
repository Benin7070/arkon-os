use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::isolation::{Cap, CapSet};
use hal::mem::{HhdmOffset, HhdmPhysMemory, KernelImageBases, MemorySummary, PhysMemory};
use hal::paging::{MapError, PageFlags, PageMapper};
use hal::task::Priority;
use hal::{EarlyConsole, Platform};
use sched::MAX_THREADS;

use crate::{kprint, kprintln, runtime};

const SCRATCH_TEST_VADDR: u64 = 0xffff_ff00_0000_0000;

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

        let next_byte = runtime::with_console(|c| c.try_read_byte());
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
                runtime::with_console(|c| c.write_byte(byte));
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
                "commands: help | info | mem | memtest | vmemtest | heaptest | stats | threads | spawn | isotest | trap | fault | panic | halt | shutdown\n\
                 tip: press Ctrl-A c in terminal for the QEMU hardware monitor"
            );
        }
        "info" => {
            kprintln!("arch: {}", snapshot.arch_name);
            kprintln!("limine_base_supported: {}", snapshot.limine_supported);
            if let (Some(name), Some(ver)) = (snapshot.bootloader_name, snapshot.bootloader_version)
            {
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
        "mem" => {
            print_memmap();
        }
        "memtest" => run_memtest(),
        "vmemtest" => run_vmemtest(),
        "heaptest" => run_heaptest(),
        "stats" => {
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
        }
        "tasks" | "threads" => print_threads(),
        "spawn" => spawn_demo_worker(),
        "isotest" => run_isolation_test(),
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
            "  th#{:<2} {:<15} prio={:<6} state={:<7} dom={}({:#x}) frames={}/{} ticks={} sw={}",
            t.id.0,
            t.name,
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

extern "C" fn worker_thread_entry(rounds: usize) -> ! {
    let tid = runtime::current_thread_id().0;
    let dom = runtime::current_domain().0;
    for step in 0..rounds {
        runtime::sleep_ms(60);
        kprintln!("[th#{tid}:dom#{dom}] heartbeat step={step}");
    }
    kprintln!("[th#{tid}:dom#{dom}] finished; exiting");
    runtime::exit_current_thread()
}

fn spawn_demo_worker() {
    let Ok(dom) = runtime::create_domain("worker", CapSet::worker_default(), 8) else {
        kprintln!("[err] failed to create worker domain");
        return;
    };
    match runtime::spawn_thread("worker-beat", dom, Priority::Normal, worker_thread_entry, 3) {
        Ok(tid) => {
            kprintln!(
                "[sched] spawned thread#{} (normal) in domain#{} (caps={:#x}, quota=8 frames)",
                tid.0,
                dom.0,
                CapSet::worker_default().bits()
            );
        }
        Err(err) => {
            kprintln!("[err] spawn failed: {err}");
        }
    }
}

extern "C" fn quota_thread_entry(_arg: usize) -> ! {
    let tid = runtime::current_thread_id().0;
    let dom = runtime::current_domain().0;
    let first = runtime::domain_alloc_frame();
    let second_denied = runtime::domain_alloc_frame().is_err();
    let freed = first.is_ok_and(runtime::domain_free_frame);
    kprintln!(
        "[sec] th#{tid} (dom#{dom} quota-1): first_ok={} second_denied={second_denied} freed={freed}",
        first.is_ok()
    );
    runtime::exit_current_thread()
}

extern "C" fn sandbox_thread_entry(_arg: usize) -> ! {
    let tid = runtime::current_thread_id().0;
    let dom = runtime::current_domain().0;
    let admin_denied = runtime::require_cap(Cap::SysAdmin).is_err();
    let alloc_denied = runtime::domain_alloc_frame().is_err();
    kprintln!(
        "[sec] th#{tid} (dom#{dom} sandbox): sysadmin_denied={admin_denied} mem_alloc_denied={alloc_denied}"
    );
    runtime::exit_current_thread()
}

fn run_isolation_test() {
    let quota_test = match runtime::create_domain("quota-1", CapSet::worker_default(), 1) {
        Ok(dom) => {
            let mut res = false;
            if runtime::spawn_thread("quota-probe", dom, Priority::Normal, quota_thread_entry, 0)
                .is_ok()
            {
                runtime::sleep_ms(30);
                let _ = runtime::reap_exited_threads();
                res = true;
            }
            let _ = runtime::destroy_domain(dom);
            res
        }
        Err(_) => false,
    };

    let sandbox_caps = CapSet::of(Cap::ConsoleIo);
    let Ok(sandbox_dom) = runtime::create_domain("sandbox", sandbox_caps, 0) else {
        kprintln!("[err] failed to create sandbox domain");
        return;
    };

    match runtime::spawn_thread(
        "sandbox-probe",
        sandbox_dom,
        Priority::Normal,
        sandbox_thread_entry,
        0,
    ) {
        Ok(tid) => {
            kprintln!(
                "[sec] isotest spawned thread#{} in sandbox dom#{} (caps={:#x}, quota_check={quota_test})",
                tid.0,
                sandbox_dom.0,
                sandbox_caps.bits()
            );
            runtime::sleep_ms(30);
            let reaped = runtime::reap_exited_threads();
            kprintln!("[sec] isotest reaped={reaped}");
        }
        Err(err) => {
            kprintln!("[err] sandbox spawn failed: {err}");
        }
    }
}

fn run_memtest() {
    let res = runtime::with_memory(|mem| match mem.frames.alloc_frame() {
        Ok(frame) => {
            let phys = frame.start_address();
            let ptr = mem
                .frames
                .phys_memory()
                .phys_to_mut_ptr(phys, PAGE_SIZE as usize);
            let all_zero = ptr.is_some_and(|p| {
                // SAFETY: newly allocated frame of `PAGE_SIZE` bytes mapped via HHDM.
                let slice = unsafe { core::slice::from_raw_parts(p, PAGE_SIZE as usize) };
                slice.iter().all(|&b| b == 0)
            });
            let dealloc_ok = mem.frames.dealloc_frame(frame).is_ok();
            let fs = mem.frames.stats();
            Ok((phys, all_zero, dealloc_ok, fs))
        }
        Err(err) => Err(err),
    });

    match res {
        Some(Ok((phys, all_zero, dealloc_ok, fs))) => {
            kprintln!(
                "[mm] memtest frame={:#012x} zeroed={all_zero} freed={dealloc_ok} free_frames={}/{}",
                phys.as_u64(),
                fs.free_frames,
                fs.total_frames
            );
        }
        Some(Err(err)) => kprintln!("[err] alloc_frame failed: {err:?}"),
        None => kprintln!("[err] frame allocator unavailable"),
    }
}

fn run_vmemtest() {
    let res = runtime::with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        let scratch_virt = VirtAddr::new(SCRATCH_TEST_VADDR);
        let Ok(frame) = mem.frames.alloc_frame() else {
            return Err("failed to allocate frame for vmemtest");
        };

        let wx_rejected = matches!(
            mem.mapper.map_4k(
                scratch_virt,
                frame,
                PageFlags::kernel_rw().union(PageFlags::EXECUTE),
                &mut mem.frames,
                &phys_mem
            ),
            Err(MapError::WxViolation)
        );

        if mem
            .mapper
            .map_4k(
                scratch_virt,
                frame,
                PageFlags::kernel_rw(),
                &mut mem.frames,
                &phys_mem,
            )
            .is_err()
        {
            let _ = mem.frames.dealloc_frame(frame);
            return Err("map_4k failed");
        }

        let expected_magic: u64 = 0xCAFE_BABE_1234_5678;
        let ptr = scratch_virt.as_u64() as *mut u64;
        // SAFETY: `scratch_virt` was just mapped as writable kernel page backed by `frame`.
        let read_back = unsafe {
            ptr.write_volatile(expected_magic);
            ptr.read_volatile()
        };

        let translated_match =
            mem.mapper
                .translate(scratch_virt, &phys_mem)
                .is_some_and(|(p, f)| {
                    p == frame.start_address()
                        && f.contains(PageFlags::WRITE)
                        && !f.contains(PageFlags::EXECUTE)
                });

        let unmapped_ok = mem.mapper.unmap_4k(scratch_virt, &phys_mem) == Ok(frame);
        let freed_ok = mem.frames.dealloc_frame(frame).is_ok();
        let fs = mem.frames.stats();

        Ok((
            scratch_virt,
            frame,
            wx_rejected,
            read_back == expected_magic,
            translated_match,
            unmapped_ok,
            freed_ok,
            fs,
        ))
    });

    match res {
        Some(Ok((virt, frame, wx_rej, rw_ok, tr_ok, unm_ok, fr_ok, fs))) => {
            kprintln!(
                "[vmm] vmemtest virt={:#018x} phys={:#012x} wx_rejected={wx_rej} rw_ok={rw_ok} translated={tr_ok} unmapped={unm_ok} freed={fr_ok} free_frames={}/{}",
                virt.as_u64(),
                frame.start_address().as_u64(),
                fs.free_frames,
                fs.total_frames
            );
        }
        Some(Err(msg)) => kprintln!("[err] {msg}"),
        None => kprintln!("[err] memory runtime unavailable"),
    }
}

fn run_heaptest() {
    let before = crate::heap_stats();
    if before.total_bytes == 0 {
        kprintln!("[err] kernel heap is not initialized");
        return;
    }

    let peak = {
        let boxed = Box::new(0x1122_3344_5566_7788u64);
        let mut vec = Vec::with_capacity(16);
        for i in 0..16u64 {
            vec.push(i.wrapping_mul(3));
        }
        let mut s = String::from("arkon");
        s.push_str("-os");
        assert_eq!(*boxed, 0x1122_3344_5566_7788);
        assert_eq!(vec.len(), 16);
        assert_eq!(s, "arkon-os");
        crate::heap_stats()
    };

    let after = crate::heap_stats();
    kprintln!(
        "[heap] heaptest peak_used={} B (allocs={}) after_used={} B (allocs={}, free_blocks={})",
        peak.used_bytes,
        peak.active_allocs,
        after.used_bytes,
        after.active_allocs,
        after.free_blocks
    );
}
