//! Architecture-neutral physical memory map and layout descriptors.

use crate::addr::{PAGE_SIZE, PhysAddr, VirtAddr};

/// A page-aligned physical memory frame (`PAGE_SIZE` bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct PhysFrame(PhysAddr);

impl PhysFrame {
    /// Construct a [`PhysFrame`] from a `PAGE_SIZE`-aligned physical address.
    pub const fn from_start_address(addr: PhysAddr) -> Option<Self> {
        if addr.is_aligned(PAGE_SIZE) {
            Some(Self(addr))
        } else {
            None
        }
    }

    /// Return the frame containing `addr`, aligning down to `PAGE_SIZE`.
    pub const fn containing_address(addr: PhysAddr) -> Self {
        Self(addr.align_down(PAGE_SIZE))
    }

    /// Physical start address of this frame.
    pub const fn start_address(self) -> PhysAddr {
        self.0
    }
}

/// Bridge for accessing physical memory frames from architecture-independent code.
///
/// # Safety
/// Implementations must ensure that any non-`None` pointer returned for `(phys, len)`
/// is valid for reads and writes of `len` bytes for the lifetime of the borrow.
pub unsafe trait PhysMemory {
    /// Translate a physical range `[phys, phys + len)` to a mutable byte pointer.
    fn phys_to_mut_ptr(&self, phys: PhysAddr, len: usize) -> Option<*mut u8>;
}

/// Source of zeroed 4 KiB physical frames for page-table allocations.
pub trait FrameSource {
    /// Allocate a single zeroed 4 KiB physical frame.
    fn alloc_zeroed_frame(&mut self) -> Option<PhysFrame>;
}

/// [`PhysMemory`] implementation backed by a bootloader Higher-Half Direct Map.
#[derive(Debug, Clone, Copy)]
pub struct HhdmPhysMemory(pub HhdmOffset);

unsafe impl PhysMemory for HhdmPhysMemory {
    fn phys_to_mut_ptr(&self, phys: PhysAddr, len: usize) -> Option<*mut u8> {
        let _end = phys.as_u64().checked_add(len as u64)?;
        let virt = self.0.phys_to_virt(phys)?;
        Some(virt.as_u64() as *mut u8)
    }
}

/// Classification of a physical memory region reported by firmware/bootloader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    /// Freely usable RAM for kernel and user allocations.
    Usable,
    /// Permanently reserved by firmware or hardware.
    Reserved,
    /// ACPI tables that can be reclaimed once ACPI setup completes.
    AcpiReclaimable,
    /// ACPI non-volatile storage; must remain reserved.
    AcpiNvs,
    /// Defective physical memory.
    BadMemory,
    /// Used by the bootloader; reclaimable once bootloader data is no longer needed.
    BootloaderReclaimable,
    /// Occupied by the kernel executable and boot modules.
    KernelAndModules,
    /// Occupied by the boot framebuffer.
    Framebuffer,
    /// Unknown region classification from firmware/bootloader.
    Unknown,
}

impl MemoryKind {
    /// Short human-readable label for diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usable => "usable",
            Self::Reserved => "reserved",
            Self::AcpiReclaimable => "acpi-reclaimable",
            Self::AcpiNvs => "acpi-nvs",
            Self::BadMemory => "bad-memory",
            Self::BootloaderReclaimable => "bootloader-reclaimable",
            Self::KernelAndModules => "kernel-and-modules",
            Self::Framebuffer => "framebuffer",
            Self::Unknown => "unknown",
        }
    }
}

/// A single physical memory region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRegion {
    /// Physical start address.
    pub base: PhysAddr,
    /// Region length in bytes.
    pub length: u64,
    /// Region classification.
    pub kind: MemoryKind,
}

impl MemoryRegion {
    /// Exclusive physical end address (`base + length`), saturating on overflow.
    pub const fn end(self) -> PhysAddr {
        PhysAddr::new(self.base.as_u64().saturating_add(self.length))
    }
}

/// Higher-Half Direct Map (HHDM) offset for translating physical addresses to virtual ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct HhdmOffset(u64);

impl HhdmOffset {
    /// Wrap a raw virtual offset.
    pub const fn new(offset: u64) -> Self {
        Self(offset)
    }

    /// Return the raw offset value.
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Convert a physical address into its direct-mapped virtual address.
    pub const fn phys_to_virt(self, phys: PhysAddr) -> Option<VirtAddr> {
        match phys.as_u64().checked_add(self.0) {
            Some(v) => Some(VirtAddr::new(v)),
            None => None,
        }
    }

    /// Convert a direct-mapped virtual address back into a physical address.
    pub const fn virt_to_phys(self, virt: VirtAddr) -> Option<PhysAddr> {
        match virt.as_u64().checked_sub(self.0) {
            Some(p) => Some(PhysAddr::new(p)),
            None => None,
        }
    }
}

/// Base addresses where the kernel executable is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelImageBases {
    /// Physical base address of the kernel image.
    pub phys_base: PhysAddr,
    /// Virtual base address of the kernel image.
    pub virt_base: VirtAddr,
}

/// Aggregate physical memory counters derived from a memory map.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemorySummary {
    /// Total number of regions in the memory map.
    pub region_count: usize,
    /// Sum of all usable RAM bytes.
    pub usable_bytes: u64,
    /// Sum of bootloader-reclaimable bytes.
    pub bootloader_reclaimable_bytes: u64,
    /// Sum of ACPI-reclaimable bytes.
    pub acpi_reclaimable_bytes: u64,
    /// Sum of kernel/module bytes.
    pub kernel_and_modules_bytes: u64,
    /// Sum of framebuffer bytes.
    pub framebuffer_bytes: u64,
    /// Sum of permanently reserved / NVS / bad / unknown bytes.
    pub reserved_bytes: u64,
    /// Highest physical end address across all regions.
    pub max_phys_end: u64,
}

impl MemorySummary {
    /// Accumulate a single [`MemoryRegion`] into the summary counters.
    pub fn record(&mut self, region: MemoryRegion) {
        self.region_count += 1;
        let end = region.end().as_u64();
        if end > self.max_phys_end {
            self.max_phys_end = end;
        }
        match region.kind {
            MemoryKind::Usable => {
                self.usable_bytes = self.usable_bytes.saturating_add(region.length);
            }
            MemoryKind::BootloaderReclaimable => {
                self.bootloader_reclaimable_bytes = self
                    .bootloader_reclaimable_bytes
                    .saturating_add(region.length);
            }
            MemoryKind::AcpiReclaimable => {
                self.acpi_reclaimable_bytes =
                    self.acpi_reclaimable_bytes.saturating_add(region.length);
            }
            MemoryKind::KernelAndModules => {
                self.kernel_and_modules_bytes =
                    self.kernel_and_modules_bytes.saturating_add(region.length);
            }
            MemoryKind::Framebuffer => {
                self.framebuffer_bytes = self.framebuffer_bytes.saturating_add(region.length);
            }
            MemoryKind::Reserved
            | MemoryKind::AcpiNvs
            | MemoryKind::BadMemory
            | MemoryKind::Unknown => {
                self.reserved_bytes = self.reserved_bytes.saturating_add(region.length);
            }
        }
    }

    /// Compute summary counters over an iterator of [`MemoryRegion`]s.
    pub fn from_regions<'a>(regions: impl IntoIterator<Item = &'a MemoryRegion>) -> Self {
        let mut summary = Self::default();
        for region in regions {
            summary.record(*region);
        }
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phys_frame_alignment() {
        assert_eq!(PhysFrame::from_start_address(PhysAddr::new(0x1001)), None);
        let frame = PhysFrame::from_start_address(PhysAddr::new(0x2000)).expect("aligned");
        assert_eq!(frame.start_address(), PhysAddr::new(0x2000));
        assert_eq!(PhysFrame::containing_address(PhysAddr::new(0x2abc)), frame);
    }

    #[test]
    fn hhdm_roundtrip() {
        let hhdm = HhdmOffset::new(0xffff_8000_0000_0000);
        let p = PhysAddr::new(0x0010_0000);
        let v = hhdm.phys_to_virt(p).expect("no overflow");
        assert_eq!(v, VirtAddr::new(0xffff_8000_0010_0000));
        assert_eq!(hhdm.virt_to_phys(v), Some(p));
        assert_eq!(hhdm.virt_to_phys(VirtAddr::new(0x1000)), None);
    }

    #[test]
    fn summary_totals_regions() {
        let regions = [
            MemoryRegion {
                base: PhysAddr::new(0x1000),
                length: 0x2000,
                kind: MemoryKind::Usable,
            },
            MemoryRegion {
                base: PhysAddr::new(0x10_0000),
                length: 0x4000,
                kind: MemoryKind::KernelAndModules,
            },
            MemoryRegion {
                base: PhysAddr::new(0x20_0000),
                length: 0x1000,
                kind: MemoryKind::Reserved,
            },
        ];
        let s = MemorySummary::from_regions(&regions);
        assert_eq!(s.region_count, 3);
        assert_eq!(s.usable_bytes, 0x2000);
        assert_eq!(s.kernel_and_modules_bytes, 0x4000);
        assert_eq!(s.reserved_bytes, 0x1000);
        assert_eq!(s.max_phys_end, 0x20_1000);
    }
}
