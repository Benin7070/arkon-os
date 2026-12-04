#![no_std]
#![no_main]

extern crate alloc;

mod boot_info;
mod drivers;
mod initrd;
mod monitor;
mod runtime;
mod smp;
mod sys_io;
mod syscall;

use fb_console::FramebufferInfo;
use hal::Platform;
use hal::addr::{PhysAddr, VirtAddr};
use hal::mem::{HhdmPhysMemory, MemoryKind, MemoryRegion, MemorySummary};
use hal::paging::PageMapper;
use hal::trap::FaultInfo;
use limine::BaseRevision;
use limine::request::{
    BootloaderInfoRequest, ExecutableAddressRequest, FramebufferRequest, HhdmRequest,
    MemoryMapRequest, ModuleRequest, MpRequest, RequestsEndMarker, RequestsStartMarker,
    RsdpRequest,
};
use mm::{FrameAllocator, LockedHeap, map_heap_region};
use monitor::SystemSnapshot;

#[cfg(target_arch = "x86_64")]
pub type CurrentPlatform = arch_x86_64::X86_64;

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
#[unsafe(link_section = ".requests")]
static MODULE_REQUEST: ModuleRequest = ModuleRequest::new();

#[used]
#[unsafe(link_section = ".requests")]
static FRAMEBUFFER_REQUEST: FramebufferRequest = FramebufferRequest::new();

#[used]
#[unsafe(link_section = ".requests")]
static RSDP_REQUEST: RsdpRequest = RsdpRequest::new();

#[used]
#[unsafe(link_section = ".requests")]
static MP_REQUEST: MpRequest = MpRequest::new();

#[used]
#[unsafe(link_section = ".requests_end_marker")]
static _END_MARKER: RequestsEndMarker = RequestsEndMarker::new();

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    CurrentPlatform::disable_interrupts();
    kprintln!("[panic] {info}");
    CurrentPlatform::halt_forever();
}

fn handle_cpu_fault(info: &FaultInfo, frame_rsp: usize) -> Option<usize> {
    let kind = if info.recoverable { "trap" } else { "fault" };
    kprintln!(
        "\n[{kind}] vec={} ({}) user={} rip={:#018x} rsp={:#018x} flags={:#x}",
        info.vector,
        info.name,
        info.from_user,
        info.instruction_ptr,
        info.stack_ptr,
        info.flags
    );
    if let Some(err) = info.error_code {
        kprintln!("[{kind}] error_code={err:#x}");
    }
    if let Some(addr) = info.fault_addr {
        kprintln!("[{kind}] fault_addr={addr:#018x}");
    }
    if info.from_user && !info.recoverable {
        let tid = runtime::current_thread_id().0;
        let dom = runtime::current_domain().0;
        kprintln!("[sec] terminated faulting user th#{tid} (dom#{dom}); kernel unaffected");
        return runtime::terminate_faulting_user_thread(frame_rsp);
    }
    if !info.recoverable {
        kprintln!("[{kind}] fatal kernel CPU exception; halting");
    }
    None
}

fn log_memory_map(regions: &[MemoryRegion], summary: &MemorySummary) {
    for region in regions {
        kprintln!(
            "[mem]  {:#012x}..{:#012x} ({:>8} KiB) {}",
            region.base.as_u64(),
            region.end().as_u64(),
            region.length / 1024,
            region.kind.as_str()
        );
    }

    kprintln!(
        "[mem] summary: regions={} usable={} KiB reclaimable={} KiB kernel={} KiB reserved={} KiB max_phys={:#x}",
        summary.region_count,
        summary.usable_bytes / 1024,
        (summary.bootloader_reclaimable_bytes + summary.acpi_reclaimable_bytes) / 1024,
        summary.kernel_and_modules_bytes / 1024,
        summary.reserved_bytes / 1024,
        summary.max_phys_end,
    );
}

fn kernel_main<P: Platform<Mapper = <CurrentPlatform as Platform>::Mapper>>() -> ! {
    runtime::init_console();
    P::init_cpu(handle_cpu_fault);

    let fb_geom = FRAMEBUFFER_REQUEST
        .get_response()
        .and_then(|resp| resp.framebuffers().next())
        .and_then(|fb| {
            runtime::init_framebuffer(FramebufferInfo {
                addr: fb.addr() as usize,
                width: fb.width() as usize,
                height: fb.height() as usize,
                pitch: fb.pitch() as usize,
                bpp: fb.bpp(),
                red_mask_size: fb.red_mask_size(),
                red_mask_shift: fb.red_mask_shift(),
                green_mask_size: fb.green_mask_size(),
                green_mask_shift: fb.green_mask_shift(),
                blue_mask_size: fb.blue_mask_size(),
                blue_mask_shift: fb.blue_mask_shift(),
            })
        });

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
    let (region_count, mem_summary) =
        boot_info::collect_memory_regions(memmap_entries, &mut regions_buf);
    let regions = &regions_buf[..region_count];

    let initrd_bytes = MODULE_REQUEST.get_response().and_then(|resp| {
        resp.modules()
            .iter()
            .find(|f| f.string().to_bytes() == b"initrd")
            .or_else(|| resp.modules().first())
            .map(|f| {
                // SAFETY: Limine guarantees module memory `[addr, addr + size)` is mapped via HHDM.
                unsafe { core::slice::from_raw_parts(f.addr(), f.size() as usize) }
            })
    });

    let snapshot = SystemSnapshot {
        arch_name: P::arch_name(),
        limine_supported: BASE_REVISION.is_supported(),
        bootloader_name: bootloader.map(|b| b.name()),
        bootloader_version: bootloader.map(|b| b.version()),
        hhdm,
        kernel_bases,
        mem_summary,
        initrd: initrd_bytes,
    };

    kprintln!(
        "[boot] arkon-os kernel reached _start ({})",
        snapshot.arch_name
    );
    kprintln!("[cpu]  descriptors and exception handlers initialized");
    if let Some((w, h, bpp, cols, rows)) = fb_geom {
        kprintln!("[fb]   framebuffer ready {w}x{h}x{bpp} ({cols}x{rows} text)");
    }
    kprintln!(
        "[boot] limine base revision supported: {}",
        snapshot.limine_supported
    );
    if let (Some(name), Some(ver)) = (snapshot.bootloader_name, snapshot.bootloader_version) {
        kprintln!("[boot] bootloader: {name} {ver}");
    }
    if let Some(hhdm_off) = snapshot.hhdm {
        kprintln!("[boot] hhdm offset: {:#018x}", hhdm_off.as_u64());
    }
    if let Some(bases) = snapshot.kernel_bases {
        kprintln!(
            "[boot] kernel bases: phys={:#012x} virt={:#018x}",
            bases.phys_base.as_u64(),
            bases.virt_base.as_u64()
        );
    }

    if let Some(bytes) = snapshot.initrd {
        initrd::init(bytes);
        kprintln!(
            "[initrd] loaded {} B ({} user apps)",
            bytes.len(),
            initrd::count_files(bytes)
        );
    }

    log_memory_map(regions, &snapshot.mem_summary);

    let mut mapper = P::active_page_mapper();
    if let Some(hhdm_off) = hhdm {
        let phys_mem = HhdmPhysMemory(hhdm_off);
        if let Some(bases) = snapshot.kernel_bases
            && let Some((translated_phys, flags)) = mapper.translate(bases.virt_base, &phys_mem)
        {
            kprintln!(
                "[vmm]  verified kernel mapping: virt={:#018x} -> phys={:#012x} (exec={})",
                bases.virt_base.as_u64(),
                translated_phys.as_u64(),
                flags.contains(hal::paging::PageFlags::EXECUTE)
            );
        }

        match FrameAllocator::init(phys_mem, regions) {
            Ok(mut alloc) => {
                let fs = alloc.stats();
                kprintln!(
                    "[mm]   frame allocator ready: total={} free={} used={} metadata={} B",
                    fs.total_frames,
                    fs.free_frames,
                    fs.allocated_frames,
                    fs.metadata_bytes
                );

                let heap_virt = VirtAddr::new(KERNEL_HEAP_START);
                match map_heap_region(
                    &mut mapper,
                    &mut alloc,
                    &phys_mem,
                    heap_virt,
                    KERNEL_HEAP_PAGES,
                ) {
                    Ok(heap_bytes) => {
                        // SAFETY: `heap_virt..heap_virt+heap_bytes` was just mapped RW and zeroed.
                        unsafe {
                            KERNEL_HEAP.init(heap_virt.as_u64() as *mut u8, heap_bytes);
                        }
                        let hs = KERNEL_HEAP.stats();
                        kprintln!(
                            "[heap] initialized at {:#018x} ({} KiB, free_blocks={})",
                            KERNEL_HEAP_START,
                            hs.total_bytes / 1024,
                            hs.free_blocks
                        );
                    }
                    Err(err) => {
                        kprintln!("[err]  kernel heap mapping failed: {err:?}");
                    }
                }

                runtime::init_memory(hhdm_off, alloc, mapper);

                let rsdp_addr = RSDP_REQUEST.get_response().map_or(0, |r| r.address());
                let mp_resp = MP_REQUEST.get_response();
                let bsp_lapic = mp_resp.map_or(0, |m| m.bsp_lapic_id());
                smp::init_bsp_interrupts(hhdm_off, rsdp_addr, bsp_lapic, runtime::TIMER_HZ);

                drivers::init(Some(hhdm_off));

                runtime::init_idle_thread();
                P::register_post_switch_handler(runtime::finish_context_switch);
                P::init_syscalls(syscall::handle_syscall);
                P::init_timer(runtime::TIMER_HZ, runtime::on_schedule_trap);
                #[cfg(target_arch = "x86_64")]
                arch_x86_64::pic::disable();

                smp::boot_application_processors(mp_resp, bsp_lapic, runtime::TIMER_HZ);
            }
            Err(err) => {
                kprintln!("[err]  frame allocator init failed: {err:?}");
                runtime::init_idle_thread();
                P::register_post_switch_handler(runtime::finish_context_switch);
                P::init_syscalls(syscall::handle_syscall);
                P::init_timer(runtime::TIMER_HZ, runtime::on_schedule_trap);
            }
        }
    } else {
        kprintln!("[warn] skipping memory runtime (missing HHDM)");
        drivers::init(None);
        runtime::init_idle_thread();
        P::register_post_switch_handler(runtime::finish_context_switch);
        P::init_syscalls(syscall::handle_syscall);
        P::init_timer(runtime::TIMER_HZ, runtime::on_schedule_trap);
    }

    P::enable_interrupts();
    kprintln!(
        "[sched] 4-band O(1) SMP scheduler ({} Hz, {} CPU(s)), ring 3 syscalls, and isolation domains enabled",
        runtime::TIMER_HZ,
        CurrentPlatform::cpu_count()
    );

    monitor::run_monitor::<P, _>(&snapshot, || {
        if let Some(bytes) = snapshot.initrd {
            kprintln!(
                "[initrd] loaded {} B ({} user apps)",
                bytes.len(),
                initrd::count_files(bytes)
            );
        }

        if let Some(bytes) = snapshot.initrd {
            initrd::init(bytes);
            initrd::init(bytes);
            kprintln!(
                "[initrd] loaded {} B ({} user apps)",
                bytes.len(),
                initrd::count_files(bytes)
            );
        }

        log_memory_map(regions, &snapshot.mem_summary);
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    kernel_main::<CurrentPlatform>()
}
