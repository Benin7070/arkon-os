use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::mem::{HhdmOffset, HhdmPhysMemory, KernelImageBases, MemorySummary, PhysMemory};
use hal::paging::{MapError, PageFlags, PageMapper};
use hal::{EarlyConsole, Platform};
use mm::FrameAllocator;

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

/// Interactive serial monitor loop running inside the kernel.
pub fn run_monitor<P: Platform, F>(
    console: &mut P::Console,
    snapshot: &SystemSnapshot,
    mut frames: Option<&mut FrameAllocator<HhdmPhysMemory>>,
    mut mapper: Option<&mut P::Mapper>,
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
                        frames.as_deref_mut(),
                        mapper.as_deref_mut(),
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

#[allow(clippy::too_many_arguments)]
fn dispatch<P: Platform, F>(
    console: &mut P::Console,
    cmd: &str,
    snapshot: &SystemSnapshot,
    frames: Option<&mut FrameAllocator<HhdmPhysMemory>>,
    mapper: Option<&mut P::Mapper>,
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
                "commands: help | info | mem | memtest | vmemtest | heaptest | stats | trap | fault | panic | halt\n\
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
        "memtest" => {
            let Some(alloc) = frames else {
                let _ = writeln!(console, "[err] frame allocator unavailable");
                return;
            };
            match alloc.alloc_frame() {
                Ok(frame) => {
                    let phys = frame.start_address();
                    let ptr = alloc
                        .phys_memory()
                        .phys_to_mut_ptr(phys, PAGE_SIZE as usize);
                    let all_zero = ptr.is_some_and(|p| {
                        // SAFETY: newly allocated frame of `PAGE_SIZE` bytes mapped via HHDM.
                        let slice = unsafe { core::slice::from_raw_parts(p, PAGE_SIZE as usize) };
                        slice.iter().all(|&b| b == 0)
                    });
                    let dealloc_ok = alloc.dealloc_frame(frame).is_ok();
                    let fs = alloc.stats();
                    let _ = writeln!(
                        console,
                        "[mm] memtest frame={:#012x} zeroed={all_zero} freed={dealloc_ok} free_frames={}/{}",
                        phys.as_u64(),
                        fs.free_frames,
                        fs.total_frames
                    );
                }
                Err(err) => {
                    let _ = writeln!(console, "[err] alloc_frame failed: {err:?}");
                }
            }
        }
        "vmemtest" => {
            run_vmemtest::<P>(console, snapshot.hhdm, frames, mapper);
        }
        "heaptest" => {
            run_heaptest(console);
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
            if let Some(alloc) = frames {
                let fs = alloc.stats();
                let _ = writeln!(
                    console,
                    "frames: regions={} total={} used={} free={} metadata={} B",
                    fs.regions,
                    fs.total_frames,
                    fs.allocated_frames,
                    fs.free_frames,
                    fs.metadata_bytes
                );
            }
            let hs = crate::heap_stats();
            let _ = writeln!(
                console,
                "heap:   total={} B used={} B free={} B allocs={} free_blocks={}",
                hs.total_bytes, hs.used_bytes, hs.free_bytes, hs.active_allocs, hs.free_blocks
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

fn run_vmemtest<P: Platform>(
    console: &mut P::Console,
    hhdm: Option<HhdmOffset>,
    frames: Option<&mut FrameAllocator<HhdmPhysMemory>>,
    mapper: Option<&mut P::Mapper>,
) {
    let (Some(hhdm_off), Some(alloc), Some(mapper)) = (hhdm, frames, mapper) else {
        let _ = writeln!(
            console,
            "[err] virtual memory test prerequisites unavailable"
        );
        return;
    };
    let phys_mem = HhdmPhysMemory(hhdm_off);
    let scratch_virt = VirtAddr::new(SCRATCH_TEST_VADDR);

    let Ok(frame) = alloc.alloc_frame() else {
        let _ = writeln!(console, "[err] failed to allocate frame for vmemtest");
        return;
    };

    let wx_rejected = matches!(
        mapper.map_4k(
            scratch_virt,
            frame,
            PageFlags::kernel_rw().union(PageFlags::EXECUTE),
            alloc,
            &phys_mem
        ),
        Err(MapError::WxViolation)
    );

    if let Err(err) = mapper.map_4k(
        scratch_virt,
        frame,
        PageFlags::kernel_rw(),
        alloc,
        &phys_mem,
    ) {
        let _ = writeln!(console, "[err] map_4k failed: {err:?}");
        let _ = alloc.dealloc_frame(frame);
        return;
    }

    let expected_magic: u64 = 0xCAFE_BABE_1234_5678;
    let ptr = scratch_virt.as_u64() as *mut u64;
    // SAFETY: `scratch_virt` was just mapped as writable kernel page backed by `frame`.
    let read_back = unsafe {
        ptr.write_volatile(expected_magic);
        ptr.read_volatile()
    };

    let translated_match = mapper
        .translate(scratch_virt, &phys_mem)
        .is_some_and(|(p, f)| {
            p == frame.start_address()
                && f.contains(PageFlags::WRITE)
                && !f.contains(PageFlags::EXECUTE)
        });

    let unmapped_ok = mapper.unmap_4k(scratch_virt, &phys_mem) == Ok(frame);
    let freed_ok = alloc.dealloc_frame(frame).is_ok();
    let fs = alloc.stats();

    let _ = writeln!(
        console,
        "[vmm] vmemtest virt={:#018x} phys={:#012x} wx_rejected={wx_rejected} rw_ok={} translated={translated_match} unmapped={unmapped_ok} freed={freed_ok} free_frames={}/{}",
        scratch_virt.as_u64(),
        frame.start_address().as_u64(),
        read_back == expected_magic,
        fs.free_frames,
        fs.total_frames
    );
}

fn run_heaptest<C: EarlyConsole>(console: &mut C) {
    let before = crate::heap_stats();
    if before.total_bytes == 0 {
        let _ = writeln!(console, "[err] kernel heap is not initialized");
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
    let _ = writeln!(
        console,
        "[heap] heaptest peak_used={} B (allocs={}) after_used={} B (allocs={}, free_blocks={})",
        peak.used_bytes,
        peak.active_allocs,
        after.used_bytes,
        after.active_allocs,
        after.free_blocks
    );
}
