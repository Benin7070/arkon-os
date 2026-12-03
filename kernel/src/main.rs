#![no_std]
#![no_main]

extern crate alloc;

mod boot_info;
mod shell;

use core::fmt::Write;
use hal::addr::{PhysAddr, VirtAddr};
use hal::mem::{HhdmPhysMemory, MemoryKind, MemoryRegion, MemorySummary};
use hal::paging::PageMapper;
use hal::trap::FaultInfo;
use hal::{EarlyConsole, Platform};
use limine::BaseRevision;
use limine::request::{
    BootloaderInfoRequest, ExecutableAddressRequest, HhdmRequest, MemoryMapRequest,
    RequestsEndMarker, RequestsStartMarker,
};
use mm::{FrameAllocator, LockedHeap, map_heap_region};
use shell::SystemSnapshot;

#[cfg(target_arch = "x86_64")]
type CurrentPlatform = arch_x86_64::X86_64;

const MAX_BOOT_REGIONS: usize = 128;
const KERNEL_HEAP_START: u64 = 0xffff_ff80_0000_0000;
const KERNEL_HEAP_PAGES: usize = 64; // 256 KiB compact initial heap

#[global_allocator]
static KERNEL_HEAP: LockedHeap = LockedHeap::empty();

pub fn heap_stats() -> mm::HeapStats {
    KERNEL_HEAP.stats()
}

#[used]
#[unsafe(link_section = ".requests_start_marker")]
static _START_MARKER: RequestsStartMarker = RequestsStartMarker::new();

#[used]
#[unsafe(link_section = ".requests")]
static BASE_REVISION: BaseRevision = BaseRevision::new();

#[used]
#[unsafe(link_section = ".requests")]
static BOOTLOADER_INFO: BootloaderInfoRequest = BootloaderInfoRequest::new();

#[used]
#[unsafe(link_section = ".requests")]
static HHDM_REQUEST: HhdmRequest = HhdmRequest::new();

#[used]
#[unsafe(link_section = ".requests")]
static KERNEL_ADDRESS_REQUEST: ExecutableAddressRequest = ExecutableAddressRequest::new();

#[used]
#[unsafe(link_section = ".requests")]
static MEMORY_MAP_REQUEST: MemoryMapRequest = MemoryMapRequest::new();

#[used]
#[unsafe(link_section = ".requests_end_marker")]
static _END_MARKER: RequestsEndMarker = RequestsEndMarker::new();

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut console = CurrentPlatform::console();
    let _ = writeln!(console, "[panic] {info}");
    CurrentPlatform::halt_forever();
}

fn handle_cpu_fault<P: Platform>(info: &FaultInfo) {
    let mut console = P::console();
    let kind = if info.recoverable { "trap" } else { "fault" };
    let _ = writeln!(
        console,
        "\n[{kind}] vec={} ({}) rip={:#018x} rsp={:#018x} flags={:#x}",
        info.vector, info.name, info.instruction_ptr, info.stack_ptr, info.flags
    );
    if let Some(err) = info.error_code {
        let _ = writeln!(console, "[{kind}] error_code={err:#x}");
    }
    if let Some(addr) = info.fault_addr {
        let _ = writeln!(console, "[{kind}] fault_addr={addr:#018x}");
    }
    if !info.recoverable {
        let _ = writeln!(console, "[{kind}] fatal CPU exception; halting");
    }
}

fn collect_memory_regions(
    entries: &[&limine::memory_map::Entry],
    out: &mut [MemoryRegion; MAX_BOOT_REGIONS],
) -> (usize, MemorySummary) {
    let mut summary = MemorySummary::default();
    let mut count = 0usize;
    for entry in entries {
        let region = boot_info::convert_entry(entry);
        summary.record(region);
        if count < out.len() {
            out[count] = region;
            count += 1;
        }
    }
    (count, summary)
}

fn log_memory_map<C: EarlyConsole>(
    console: &mut C,
    regions: &[MemoryRegion],
    summary: &MemorySummary,
) {
    for region in regions {
        let _ = writeln!(
            console,
            "[mem]  {:#012x}..{:#012x} ({:>8} KiB) {}",
            region.base.as_u64(),
            region.end().as_u64(),
            region.length / 1024,
            region.kind.as_str()
        );
    }

    let _ = writeln!(
        console,
        "[mem] summary: regions={} usable={} KiB reclaimable={} KiB kernel={} KiB reserved={} KiB max_phys={:#x}",
        summary.region_count,
        summary.usable_bytes / 1024,
        (summary.bootloader_reclaimable_bytes + summary.acpi_reclaimable_bytes) / 1024,
        summary.kernel_and_modules_bytes / 1024,
        summary.reserved_bytes / 1024,
        summary.max_phys_end,
    );
}

fn kernel_main<P: Platform>() -> ! {
    let mut console = P::console();
    console.init();
    P::init_cpu(handle_cpu_fault::<P>);

    let bootloader = BOOTLOADER_INFO.get_response();
    let hhdm = HHDM_REQUEST.get_response().map(boot_info::convert_hhdm);
    let kernel_bases = KERNEL_ADDRESS_REQUEST
        .get_response()
        .map(boot_info::convert_kernel_bases);
    let memmap_entries = MEMORY_MAP_REQUEST
        .get_response()
        .map(|resp| resp.entries())
        .unwrap_or(&[]);

    let empty_region = MemoryRegion {
        base: PhysAddr::new(0),
        length: 0,
        kind: MemoryKind::Unknown,
    };
    let mut regions_buf = [empty_region; MAX_BOOT_REGIONS];
    let (region_count, mem_summary) = collect_memory_regions(memmap_entries, &mut regions_buf);
    let regions = &regions_buf[..region_count];

    let snapshot = SystemSnapshot {
        arch_name: P::arch_name(),
        limine_supported: BASE_REVISION.is_supported(),
        bootloader_name: bootloader.map(|b| b.name()),
        bootloader_version: bootloader.map(|b| b.version()),
        hhdm,
        kernel_bases,
        mem_summary,
    };

    let _ = writeln!(
        console,
        "[boot] arkon-os kernel reached _start ({})",
        snapshot.arch_name
    );
    let _ = writeln!(
        console,
        "[cpu]  descriptors and exception handlers initialized"
    );
    let _ = writeln!(
        console,
        "[boot] limine base revision supported: {}",
        snapshot.limine_supported
    );
    if let (Some(name), Some(ver)) = (snapshot.bootloader_name, snapshot.bootloader_version) {
        let _ = writeln!(console, "[boot] bootloader: {name} {ver}");
    }
    if let Some(hhdm_off) = snapshot.hhdm {
        let _ = writeln!(console, "[boot] hhdm offset: {:#018x}", hhdm_off.as_u64());
    }
    if let Some(bases) = snapshot.kernel_bases {
        let _ = writeln!(
            console,
            "[boot] kernel bases: phys={:#012x} virt={:#018x}",
            bases.phys_base.as_u64(),
            bases.virt_base.as_u64()
        );
    }

    log_memory_map(&mut console, regions, &snapshot.mem_summary);

    let mut frame_alloc = match hhdm {
        Some(hhdm_off) => match FrameAllocator::init(HhdmPhysMemory(hhdm_off), regions) {
            Ok(alloc) => {
                let fs = alloc.stats();
                let _ = writeln!(
                    console,
                    "[mm]   frame allocator ready: total={} free={} used={} metadata={} B",
                    fs.total_frames, fs.free_frames, fs.allocated_frames, fs.metadata_bytes
                );
                Some(alloc)
            }
            Err(err) => {
                let _ = writeln!(console, "[err]  frame allocator init failed: {err:?}");
                None
            }
        },
        None => {
            let _ = writeln!(console, "[warn] skipping frame allocator (missing HHDM)");
            None
        }
    };

    let mut mapper = P::active_page_mapper();
    if let (Some(hhdm_off), Some(bases)) = (hhdm, snapshot.kernel_bases) {
        let phys_mem = HhdmPhysMemory(hhdm_off);
        if let Some((translated_phys, flags)) = mapper.translate(bases.virt_base, &phys_mem) {
            let _ = writeln!(
                console,
                "[vmm]  verified kernel mapping: virt={:#018x} -> phys={:#012x} (exec={})",
                bases.virt_base.as_u64(),
                translated_phys.as_u64(),
                flags.contains(hal::paging::PageFlags::EXECUTE)
            );
        }
    }

    if let (Some(hhdm_off), Some(alloc)) = (hhdm, frame_alloc.as_mut()) {
        let phys_mem = HhdmPhysMemory(hhdm_off);
        let heap_virt = VirtAddr::new(KERNEL_HEAP_START);
        match map_heap_region(&mut mapper, alloc, &phys_mem, heap_virt, KERNEL_HEAP_PAGES) {
            Ok(heap_bytes) => {
                // SAFETY: `heap_virt..heap_virt+heap_bytes` was just mapped RW and zeroed.
                unsafe {
                    KERNEL_HEAP.init(heap_virt.as_u64() as *mut u8, heap_bytes);
                }
                let hs = KERNEL_HEAP.stats();
                let _ = writeln!(
                    console,
                    "[heap] initialized at {:#018x} ({} KiB, free_blocks={})",
                    KERNEL_HEAP_START,
                    hs.total_bytes / 1024,
                    hs.free_blocks
                );
            }
            Err(err) => {
                let _ = writeln!(console, "[err]  kernel heap mapping failed: {err:?}");
            }
        }
    }

    shell::run_monitor::<P, _>(
        &mut console,
        &snapshot,
        frame_alloc.as_mut(),
        Some(&mut mapper),
        |c| {
            log_memory_map(c, regions, &snapshot.mem_summary);
        },
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    kernel_main::<CurrentPlatform>()
}
