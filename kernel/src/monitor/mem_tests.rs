//! Kernel-mode memory, scheduler, and domain-isolation self-tests.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::isolation::{Cap, CapSet};
use hal::mem::{HhdmPhysMemory, PhysMemory};
use hal::paging::{MapError, PageFlags, PageMapper};
use hal::task::Priority;

use crate::{kprintln, runtime};

const SCRATCH_TEST_VADDR: u64 = 0xffff_ff00_0000_0000;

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

pub(super) fn spawn_demo_worker() {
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
            let _ = runtime::wait_domain(dom);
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

pub(super) fn run_isolation_test() {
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

pub(super) fn run_memtest() {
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

pub(super) fn run_vmemtest() {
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

pub(super) fn run_heaptest() {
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
