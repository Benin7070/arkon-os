use hal::addr::{PhysAddr, VirtAddr};
use hal::mem::{HhdmOffset, KernelImageBases, MemoryKind, MemoryRegion, MemorySummary};
use limine::memory_map::{Entry, EntryType};
use limine::response::{ExecutableAddressResponse, HhdmResponse};

/// Convert a Limine memory-map entry type to an architecture-neutral [`MemoryKind`].
pub fn convert_entry_type(ty: EntryType) -> MemoryKind {
    match ty {
        EntryType::USABLE => MemoryKind::Usable,
        EntryType::RESERVED => MemoryKind::Reserved,
        EntryType::ACPI_RECLAIMABLE => MemoryKind::AcpiReclaimable,
        EntryType::ACPI_NVS => MemoryKind::AcpiNvs,
        EntryType::BAD_MEMORY => MemoryKind::BadMemory,
        EntryType::BOOTLOADER_RECLAIMABLE => MemoryKind::BootloaderReclaimable,
        EntryType::EXECUTABLE_AND_MODULES => MemoryKind::KernelAndModules,
        EntryType::FRAMEBUFFER => MemoryKind::Framebuffer,
        _ => MemoryKind::Unknown,
    }
}

/// Convert a Limine memory-map entry into a [`MemoryRegion`].
pub fn convert_entry(entry: &Entry) -> MemoryRegion {
    MemoryRegion {
        base: PhysAddr::new(entry.base),
        length: entry.length,
        kind: convert_entry_type(entry.entry_type),
    }
}

/// Convert Limine's HHDM response into [`HhdmOffset`].
pub fn convert_hhdm(resp: &HhdmResponse) -> HhdmOffset {
    HhdmOffset::new(resp.offset())
}

/// Convert Limine's executable address response into [`KernelImageBases`].
pub fn convert_kernel_bases(resp: &ExecutableAddressResponse) -> KernelImageBases {
    KernelImageBases {
        phys_base: PhysAddr::new(resp.physical_base()),
        virt_base: VirtAddr::new(resp.virtual_base()),
    }
}

/// Convert Limine memory map entries into a bounded [`MemoryRegion`] buffer and summary.
pub fn collect_memory_regions<const N: usize>(
    entries: &[&Entry],
    out: &mut [MemoryRegion; N],
) -> (usize, MemorySummary) {
    let mut summary = MemorySummary::default();
    let mut count = 0usize;
    for entry in entries {
        let region = convert_entry(entry);
        summary.record(region);
        if count < out.len() {
            out[count] = region;
            count += 1;
        }
    }
    (count, summary)
}
