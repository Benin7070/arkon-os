//! Minimal ACPI MADT (`APIC`) reader for locating the IOAPIC and ISA IRQ overrides.

use core::ptr;

use hal::addr::{PAGE_SIZE, PhysAddr, VirtAddr};
use hal::mem::{FrameSource, HhdmOffset, PhysFrame, PhysMemory};
use hal::paging::{PageFlags, PageMapper};

const DEFAULT_IOAPIC_PHYS: u64 = 0xFEC0_0000;
const ACPI_SCRATCH_VIRT: u64 = 0xFFFF_FF80_0100_2000;

#[derive(Debug, Clone, Copy)]
pub struct MadtInfo {
    pub ioapic_phys: u64,
    pub isa_gsi: [u8; 16],
}

impl MadtInfo {
    pub const fn fallback() -> Self {
        Self {
            ioapic_phys: DEFAULT_IOAPIC_PHYS,
            isa_gsi: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        }
    }
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct SdtHeader {
    sig: [u8; 4],
    length: u32,
    revision: u8,
    checksum: u8,
    oem_id: [u8; 6],
    oem_table_id: [u8; 8],
    oem_rev: u32,
    creator_id: u32,
    creator_rev: u32,
}

fn copy_phys_bytes<M: PageMapper, PM: PhysMemory>(
    mapper: &mut M,
    alloc: &mut impl FrameSource,
    phys_mem: &PM,
    hhdm: HhdmOffset,
    phys_addr: u64,
    out: &mut [u8],
) -> bool {
    let mut done = 0usize;
    while done < out.len() {
        let cur_phys = phys_addr + done as u64;
        let page_phys = cur_phys & !(PAGE_SIZE - 1);
        let page_off = (cur_phys & (PAGE_SIZE - 1)) as usize;
        let chunk = ((PAGE_SIZE as usize) - page_off).min(out.len() - done);

        let hhdm_virt = VirtAddr::new(hhdm.as_u64().wrapping_add(cur_phys));
        if mapper
            .translate(hhdm_virt.align_down(PAGE_SIZE), phys_mem)
            .is_some()
        {
            let Some(ptr) = phys_mem.phys_to_mut_ptr(PhysAddr::new(cur_phys), chunk) else {
                return false;
            };
            // SAFETY: verified mapped via `mapper.translate` above.
            unsafe { ptr::copy_nonoverlapping(ptr, out[done..].as_mut_ptr(), chunk) };
        } else {
            let scratch = VirtAddr::new(ACPI_SCRATCH_VIRT);
            let frame = PhysFrame::containing_address(PhysAddr::new(page_phys));
            if mapper
                .map_4k(scratch, frame, PageFlags::kernel_ro(), alloc, phys_mem)
                .is_err()
            {
                return false;
            }
            // SAFETY: `scratch` is freshly mapped to `page_phys`.
            unsafe {
                let src = (ACPI_SCRATCH_VIRT as *const u8).add(page_off);
                ptr::copy_nonoverlapping(src, out[done..].as_mut_ptr(), chunk);
            }
            let _ = mapper.unmap_4k(scratch, phys_mem);
        }
        done += chunk;
    }
    true
}

fn read_phys<T: Copy, M: PageMapper, PM: PhysMemory>(
    mapper: &mut M,
    alloc: &mut impl FrameSource,
    phys_mem: &PM,
    hhdm: HhdmOffset,
    phys: u64,
) -> Option<T> {
    let mut tmp = core::mem::MaybeUninit::<T>::uninit();
    // SAFETY: writing exact `size_of::<T>()` initialized bytes on success.
    let buf = unsafe {
        core::slice::from_raw_parts_mut(tmp.as_mut_ptr().cast::<u8>(), core::mem::size_of::<T>())
    };
    if !copy_phys_bytes(mapper, alloc, phys_mem, hhdm, phys, buf) {
        return None;
    }
    Some(unsafe { tmp.assume_init() })
}

/// Locate the ACPI MADT table from Limine's RSDP pointer and extract IOAPIC + ISO overrides.
pub fn parse_madt<M: PageMapper, PM: PhysMemory>(
    mapper: &mut M,
    alloc: &mut impl FrameSource,
    phys_mem: &PM,
    hhdm: HhdmOffset,
    rsdp_raw: usize,
) -> MadtInfo {
    let mut info = MadtInfo::fallback();
    if rsdp_raw == 0 {
        return info;
    }
    let rsdp_phys = (rsdp_raw as u64)
        .checked_sub(hhdm.as_u64())
        .unwrap_or(rsdp_raw as u64);

    let Some(sig) = read_phys::<[u8; 8], _, _>(mapper, alloc, phys_mem, hhdm, rsdp_phys) else {
        return info;
    };
    if &sig != b"RSD PTR " {
        return info;
    }
    let revision =
        read_phys::<u8, _, _>(mapper, alloc, phys_mem, hhdm, rsdp_phys + 15).unwrap_or(0);
    let rsdt_phys =
        read_phys::<u32, _, _>(mapper, alloc, phys_mem, hhdm, rsdp_phys + 16).unwrap_or(0) as u64;
    let xsdt_phys = if revision >= 2 {
        read_phys::<u64, _, _>(mapper, alloc, phys_mem, hhdm, rsdp_phys + 24).unwrap_or(0)
    } else {
        0
    };

    let madt_phys = if xsdt_phys != 0 {
        find_table(mapper, alloc, phys_mem, hhdm, xsdt_phys, true, *b"APIC")
    } else {
        None
    }
    .or_else(|| {
        (rsdt_phys != 0)
            .then(|| find_table(mapper, alloc, phys_mem, hhdm, rsdt_phys, false, *b"APIC"))
            .flatten()
    });

    let Some(madt) = madt_phys else {
        return info;
    };
    let Some(hdr) = read_phys::<SdtHeader, _, _>(mapper, alloc, phys_mem, hhdm, madt) else {
        return info;
    };
    let total_len = hdr.length as usize;
    let mut off = core::mem::size_of::<SdtHeader>() + 8;
    while off + 2 <= total_len {
        let entry_ty =
            read_phys::<u8, _, _>(mapper, alloc, phys_mem, hhdm, madt + off as u64).unwrap_or(0xFF);
        let entry_len = read_phys::<u8, _, _>(mapper, alloc, phys_mem, hhdm, madt + off as u64 + 1)
            .unwrap_or(0) as usize;
        if entry_len < 2 || off + entry_len > total_len {
            break;
        }
        if entry_ty == 1 && entry_len >= 12 {
            let addr = read_phys::<u32, _, _>(mapper, alloc, phys_mem, hhdm, madt + off as u64 + 4)
                .unwrap_or(0) as u64;
            let gsi_base =
                read_phys::<u32, _, _>(mapper, alloc, phys_mem, hhdm, madt + off as u64 + 8)
                    .unwrap_or(0);
            if addr != 0 && gsi_base == 0 {
                info.ioapic_phys = addr;
            }
        } else if entry_ty == 2 && entry_len >= 10 {
            let src = read_phys::<u8, _, _>(mapper, alloc, phys_mem, hhdm, madt + off as u64 + 3)
                .unwrap_or(255) as usize;
            let gsi = read_phys::<u32, _, _>(mapper, alloc, phys_mem, hhdm, madt + off as u64 + 4)
                .unwrap_or(0) as u8;
            if src < 16 {
                info.isa_gsi[src] = gsi;
            }
        }
        off += entry_len;
    }
    info
}

fn find_table<M: PageMapper, PM: PhysMemory>(
    mapper: &mut M,
    alloc: &mut impl FrameSource,
    phys_mem: &PM,
    hhdm: HhdmOffset,
    root_phys: u64,
    is_xsdt: bool,
    target: [u8; 4],
) -> Option<u64> {
    let hdr = read_phys::<SdtHeader, _, _>(mapper, alloc, phys_mem, hhdm, root_phys)?;
    let hdr_len = core::mem::size_of::<SdtHeader>();
    let step = if is_xsdt { 8 } else { 4 };
    if (hdr.length as usize) < hdr_len {
        return None;
    }
    let count = (hdr.length as usize - hdr_len) / step;
    for i in 0..count {
        let entry_off = root_phys + (hdr_len + i * step) as u64;
        let table_phys = if is_xsdt {
            read_phys::<u64, _, _>(mapper, alloc, phys_mem, hhdm, entry_off)?
        } else {
            read_phys::<u32, _, _>(mapper, alloc, phys_mem, hhdm, entry_off)? as u64
        };
        if let Some(sub) = read_phys::<SdtHeader, _, _>(mapper, alloc, phys_mem, hhdm, table_phys)
            && sub.sig == target
        {
            return Some(table_phys);
        }
    }
    None
}
