#![no_std]
#![no_main]

mod boot_info;
mod shell;

use core::fmt::Write;
use hal::mem::MemorySummary;
use hal::trap::FaultInfo;
use hal::{EarlyConsole, Platform};
use limine::BaseRevision;
use limine::request::{
    BootloaderInfoRequest, ExecutableAddressRequest, HhdmRequest, MemoryMapRequest,
    RequestsEndMarker, RequestsStartMarker,
};
use shell::SystemSnapshot;

#[cfg(target_arch = "x86_64")]
type CurrentPlatform = arch_x86_64::X86_64;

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

fn summarize_memory_map(entries: &[&limine::memory_map::Entry]) -> MemorySummary {
    let mut summary = MemorySummary::default();
    for entry in entries {
        summary.record(boot_info::convert_entry(entry));
    }
    summary
}

fn log_memory_map<C: EarlyConsole>(
    console: &mut C,
    entries: &[&limine::memory_map::Entry],
    summary: &MemorySummary,
) {
    for entry in entries {
        let region = boot_info::convert_entry(entry);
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
    let mem_summary = summarize_memory_map(memmap_entries);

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

    log_memory_map(&mut console, memmap_entries, &snapshot.mem_summary);

    shell::run_monitor::<P, _>(&mut console, &snapshot, |c| {
        log_memory_map(c, memmap_entries, &snapshot.mem_summary);
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    kernel_main::<CurrentPlatform>()
}
