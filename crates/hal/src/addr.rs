//! Architecture-neutral physical and virtual address types.

/// Default base page size (4 KiB).
pub const PAGE_SIZE: u64 = 4096;

/// A physical memory address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct PhysAddr(u64);

/// A virtual memory address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct VirtAddr(u64);

macro_rules! impl_addr {
    ($name:ident) => {
        impl $name {
            /// Create an address from a raw `u64`.
            pub const fn new(addr: u64) -> Self {
                Self(addr)
            }

            /// Return the raw `u64` value.
            pub const fn as_u64(self) -> u64 {
                self.0
            }

            /// Return the offset within a 4 KiB page.
            pub const fn page_offset(self) -> u64 {
                self.0 & (PAGE_SIZE - 1)
            }

            /// Check whether the address is aligned to `align` (must be a power of two).
            pub const fn is_aligned(self, align: u64) -> bool {
                debug_assert!(align.is_power_of_two());
                (self.0 & (align - 1)) == 0
            }

            /// Align the address down to `align` (must be a power of two).
            pub const fn align_down(self, align: u64) -> Self {
                debug_assert!(align.is_power_of_two());
                Self(self.0 & !(align - 1))
            }

            /// Align the address up to `align` (must be a power of two), returning `None` on overflow.
            pub const fn align_up(self, align: u64) -> Option<Self> {
                debug_assert!(align.is_power_of_two());
                let mask = align - 1;
                match self.0.checked_add(mask) {
                    Some(v) => Some(Self(v & !mask)),
                    None => None,
                }
            }
        }
    };
}

impl_addr!(PhysAddr);
impl_addr!(VirtAddr);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align_down_and_up() {
        let a = PhysAddr::new(0x1234);
        assert_eq!(a.align_down(PAGE_SIZE), PhysAddr::new(0x1000));
        assert_eq!(a.align_up(PAGE_SIZE), Some(PhysAddr::new(0x2000)));
        assert_eq!(a.page_offset(), 0x234);
        assert!(!a.is_aligned(PAGE_SIZE));
        assert!(PhysAddr::new(0x2000).is_aligned(PAGE_SIZE));
    }

    #[test]
    fn align_up_overflow_returns_none() {
        let max = VirtAddr::new(u64::MAX);
        assert_eq!(max.align_up(PAGE_SIZE), None);
    }
}
