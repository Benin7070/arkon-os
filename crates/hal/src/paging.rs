//! Architecture-neutral virtual memory mapping contracts.

use crate::addr::{PhysAddr, VirtAddr};
use crate::mem::{FrameSource, PhysFrame, PhysMemory};

/// Architecture-neutral page permission and caching attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct PageFlags(u32);

impl PageFlags {
    /// Page is readable (implied on x86_64 when present; explicit on AArch64).
    pub const READ: Self = Self(1 << 0);
    /// Page is writable.
    pub const WRITE: Self = Self(1 << 1);
    /// Page is executable.
    pub const EXECUTE: Self = Self(1 << 2);
    /// Page is accessible from user privilege level (ring 3 / EL0).
    pub const USER: Self = Self(1 << 3);
    /// Write-through caching policy.
    pub const WRITE_THROUGH: Self = Self(1 << 4);
    /// Disable CPU caching (useful for MMIO mappings).
    pub const NO_CACHE: Self = Self(1 << 5);
    /// Keep TLB entry across address-space switches.
    pub const GLOBAL: Self = Self(1 << 6);

    /// Empty flags.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Kernel read-only data mapping (`R`).
    pub const fn kernel_ro() -> Self {
        Self::READ
    }

    /// Kernel read-write data mapping (`R | W`).
    pub const fn kernel_rw() -> Self {
        Self(Self::READ.0 | Self::WRITE.0)
    }

    /// Kernel read-execute code mapping (`R | X`).
    pub const fn kernel_rx() -> Self {
        Self(Self::READ.0 | Self::EXECUTE.0)
    }

    /// User read-only mapping (`R | USER`).
    pub const fn user_ro() -> Self {
        Self(Self::READ.0 | Self::USER.0)
    }

    /// User read-write mapping (`R | W | USER`).
    pub const fn user_rw() -> Self {
        Self(Self::READ.0 | Self::WRITE.0 | Self::USER.0)
    }

    /// User read-execute mapping (`R | X | USER`).
    pub const fn user_rx() -> Self {
        Self(Self::READ.0 | Self::EXECUTE.0 | Self::USER.0)
    }

    /// Combine two flag sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Check whether all bits in `other` are present in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if both `WRITE` and `EXECUTE` are set (violates `W^X`).
    pub const fn is_wx_violation(self) -> bool {
        self.contains(Self::WRITE) && self.contains(Self::EXECUTE)
    }
}

/// Errors returned by [`PageMapper`] operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    /// Virtual address was not aligned to `PAGE_SIZE`.
    UnalignedAddress,
    /// Target virtual page is already mapped.
    AlreadyMapped,
    /// Target virtual page is not mapped.
    NotMapped,
    /// Could not allocate an intermediate page-table frame.
    FrameAllocFailed,
    /// Failed to translate a physical page-table frame via [`PhysMemory`].
    TranslationFailed,
    /// Attempted to map a page both writable and executable (`W^X` policy).
    WxViolation,
    /// Encountered an existing huge-page mapping (`2 MiB` / `1 GiB`) along the walk.
    UnsupportedHugePage,
}

/// Architecture-neutral virtual page-table mapper.
pub trait PageMapper {
    /// Map a 4 KiB virtual page `virt` to `frame` with `flags`.
    fn map_4k<M: PhysMemory>(
        &mut self,
        virt: VirtAddr,
        frame: PhysFrame,
        flags: PageFlags,
        alloc: &mut impl FrameSource,
        phys_mem: &M,
    ) -> Result<(), MapError>;

    /// Unmap a 4 KiB virtual page, returning the previously mapped physical frame.
    fn unmap_4k<M: PhysMemory>(
        &mut self,
        virt: VirtAddr,
        phys_mem: &M,
    ) -> Result<PhysFrame, MapError>;

    /// Translate a mapped virtual address to its physical address and effective permissions.
    fn translate<M: PhysMemory>(
        &self,
        virt: VirtAddr,
        phys_mem: &M,
    ) -> Option<(PhysAddr, PageFlags)>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wx_policy_flags() {
        assert!(!PageFlags::kernel_ro().is_wx_violation());
        assert!(!PageFlags::kernel_rw().is_wx_violation());
        assert!(!PageFlags::kernel_rx().is_wx_violation());
        assert!(
            PageFlags::kernel_rw()
                .union(PageFlags::EXECUTE)
                .is_wx_violation()
        );
    }
}
