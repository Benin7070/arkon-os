//! `x86_64` 4-level page-table mapper implementing [`hal::paging::PageMapper`].

use hal::addr::{PAGE_SIZE, PhysAddr, VirtAddr};
use hal::mem::{FrameSource, PhysFrame, PhysMemory};
use hal::paging::{MapError, PageFlags, PageMapper};

use crate::cpu::{invlpg, read_cr3, write_cr3};

const ENTRIES_PER_TABLE: usize = 512;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

const PTE_PRESENT: u64 = 1 << 0;
const PTE_WRITABLE: u64 = 1 << 1;
const PTE_USER: u64 = 1 << 2;
const PTE_WRITE_THROUGH: u64 = 1 << 3;
const PTE_NO_CACHE: u64 = 1 << 4;
const PTE_HUGE: u64 = 1 << 7;
const PTE_GLOBAL: u64 = 1 << 8;
const PTE_NO_EXECUTE: u64 = 1 << 63;

const fn is_canonical(addr: u64) -> bool {
    (((addr as i64) << 16) >> 16) as u64 == addr
}

const fn table_indices(virt: VirtAddr) -> [usize; 4] {
    let raw = virt.as_u64();
    [
        ((raw >> 39) & 0x1ff) as usize, // PML4
        ((raw >> 30) & 0x1ff) as usize, // PDPT
        ((raw >> 21) & 0x1ff) as usize, // PD
        ((raw >> 12) & 0x1ff) as usize, // PT
    ]
}

fn encode_leaf_flags(flags: PageFlags) -> u64 {
    let mut raw = PTE_PRESENT;
    if flags.contains(PageFlags::WRITE) {
        raw |= PTE_WRITABLE;
    }
    if !flags.contains(PageFlags::EXECUTE) {
        raw |= PTE_NO_EXECUTE;
    }
    if flags.contains(PageFlags::USER) {
        raw |= PTE_USER;
    }
    if flags.contains(PageFlags::WRITE_THROUGH) {
        raw |= PTE_WRITE_THROUGH;
    }
    if flags.contains(PageFlags::NO_CACHE) {
        raw |= PTE_NO_CACHE;
    }
    if flags.contains(PageFlags::GLOBAL) {
        raw |= PTE_GLOBAL;
    }
    raw
}

fn decode_flags(writable: bool, executable: bool, user: bool, leaf: u64) -> PageFlags {
    let mut flags = PageFlags::kernel_ro();
    if writable {
        flags = flags.union(PageFlags::WRITE);
    }
    if executable {
        flags = flags.union(PageFlags::EXECUTE);
    }
    if user {
        flags = flags.union(PageFlags::USER);
    }
    if (leaf & PTE_WRITE_THROUGH) != 0 {
        flags = flags.union(PageFlags::WRITE_THROUGH);
    }
    if (leaf & PTE_NO_CACHE) != 0 {
        flags = flags.union(PageFlags::NO_CACHE);
    }
    if (leaf & PTE_GLOBAL) != 0 {
        flags = flags.union(PageFlags::GLOBAL);
    }
    flags
}

fn read_table<M: PhysMemory>(phys_mem: &M, table_phys: PhysAddr) -> Option<*mut u64> {
    let ptr = phys_mem.phys_to_mut_ptr(table_phys, ENTRIES_PER_TABLE * size_of::<u64>())?;
    Some(ptr.cast::<u64>())
}

/// 4-level `x86_64` page-table mapper targeting a specific PML4 root frame.
pub struct ActivePageMapper {
    root: PhysFrame,
    flush_tlb: bool,
}

impl ActivePageMapper {
    /// Wrap the currently active `CR3` page-table root (flushes TLB on updates).
    pub fn from_current() -> Self {
        let cr3_phys = PhysAddr::new(read_cr3() & ADDR_MASK);
        Self {
            root: PhysFrame::from_start_address(cr3_phys).expect("CR3 aligned"),
            flush_tlb: true,
        }
    }

    /// Wrap an arbitrary PML4 root frame without issuing `invlpg` (safe for inactive spaces/tests).
    pub const fn with_root(root: PhysFrame) -> Self {
        Self {
            root,
            flush_tlb: false,
        }
    }

    /// Return the PML4 physical root frame.
    pub const fn root_frame(&self) -> PhysFrame {
        self.root
    }

    /// Return the currently active CR3 root frame.
    pub fn current_root() -> PhysFrame {
        let cr3_phys = PhysAddr::new(read_cr3() & ADDR_MASK);
        PhysFrame::from_start_address(cr3_phys).expect("CR3 aligned")
    }

    /// Switch `CR3` if `root` differs from the currently active page-table root.
    ///
    /// # Safety
    /// `root` must point to a valid 4-level PML4 mapping active kernel code and data.
    pub unsafe fn switch_root(root: PhysFrame) {
        if Self::current_root() != root {
            unsafe {
                write_cr3(root.start_address().as_u64());
            }
        }
    }

    /// Create an isolated user PML4 sharing kernel upper-half (`256..512`) from `template_root`.
    pub fn create_user_root_from<M: PhysMemory>(
        template_root: PhysFrame,
        alloc: &mut impl FrameSource,
        phys_mem: &M,
    ) -> Result<PhysFrame, MapError> {
        let new_root = alloc
            .alloc_zeroed_frame()
            .ok_or(MapError::FrameAllocFailed)?;
        let src_ptr = read_table(phys_mem, template_root.start_address())
            .ok_or(MapError::TranslationFailed)?;
        let dst_ptr =
            read_table(phys_mem, new_root.start_address()).ok_or(MapError::TranslationFailed)?;

        // Share only upper-half kernel entries (256..512); lower-half (0..256) stays empty.
        for idx in 256..ENTRIES_PER_TABLE {
            // SAFETY: `idx < 512` and both pointers span 512 * 8 bytes.
            unsafe {
                let val = src_ptr.add(idx).read_unaligned();
                dst_ptr.add(idx).write_unaligned(val);
            }
        }
        Ok(new_root)
    }

    /// Free all lower-half user frames and page tables (`0..256`) under `root`, plus `root` itself.
    pub fn destroy_user_root<M: PhysMemory>(
        root: PhysFrame,
        phys_mem: &M,
        free_frame: &mut dyn FnMut(PhysFrame),
    ) {
        free_lower_table_level(root.start_address(), 4, phys_mem, free_frame);
        free_frame(root);
    }

    fn walk_to_pt<M: PhysMemory>(
        &self,
        virt: VirtAddr,
        create: Option<(&mut impl FrameSource, PageFlags)>,
        phys_mem: &M,
    ) -> Result<(*mut u64, usize), MapError> {
        let [p4, p3, p2, p1] = table_indices(virt);
        let mut table_phys = self.root.start_address();
        let mut create = create;

        for idx in [p4, p3, p2] {
            let table_ptr = read_table(phys_mem, table_phys).ok_or(MapError::TranslationFailed)?;
            // SAFETY: `idx < 512`, and `read_table` verified 512 * 8 bytes.
            let entry = unsafe { table_ptr.add(idx).read_unaligned() };

            if (entry & PTE_PRESENT) == 0 {
                let Some((alloc, leaf_flags)) = create.as_mut() else {
                    return Err(MapError::NotMapped);
                };
                let next_frame = alloc
                    .alloc_zeroed_frame()
                    .ok_or(MapError::FrameAllocFailed)?;
                let mut new_entry =
                    next_frame.start_address().as_u64() | PTE_PRESENT | PTE_WRITABLE;
                if leaf_flags.contains(PageFlags::USER) {
                    new_entry |= PTE_USER;
                }
                // SAFETY: valid entry slot in current page table.
                unsafe {
                    table_ptr.add(idx).write_unaligned(new_entry);
                }
                table_phys = next_frame.start_address();
            } else {
                if (entry & PTE_HUGE) != 0 {
                    return Err(MapError::UnsupportedHugePage);
                }
                if let Some((_, leaf_flags)) = create.as_ref() {
                    let mut updated = entry;
                    if leaf_flags.contains(PageFlags::WRITE) {
                        updated |= PTE_WRITABLE;
                    }
                    if leaf_flags.contains(PageFlags::USER) {
                        updated |= PTE_USER;
                    }
                    if leaf_flags.contains(PageFlags::EXECUTE) {
                        updated &= !PTE_NO_EXECUTE;
                    }
                    if updated != entry {
                        // SAFETY: valid entry slot in current page table.
                        unsafe {
                            table_ptr.add(idx).write_unaligned(updated);
                        }
                    }
                }
                table_phys = PhysAddr::new(entry & ADDR_MASK);
            }
        }

        let pt_ptr = read_table(phys_mem, table_phys).ok_or(MapError::TranslationFailed)?;
        Ok((pt_ptr, p1))
    }
}

impl PageMapper for ActivePageMapper {
    fn map_4k<M: PhysMemory>(
        &mut self,
        virt: VirtAddr,
        frame: PhysFrame,
        flags: PageFlags,
        alloc: &mut impl FrameSource,
        phys_mem: &M,
    ) -> Result<(), MapError> {
        if !virt.is_aligned(PAGE_SIZE) || !is_canonical(virt.as_u64()) {
            return Err(MapError::UnalignedAddress);
        }
        if flags.is_wx_violation() {
            return Err(MapError::WxViolation);
        }

        let (pt_ptr, p1) = self.walk_to_pt(virt, Some((alloc, flags)), phys_mem)?;
        // SAFETY: `p1 < 512`, and `pt_ptr` spans 512 * 8 bytes.
        let existing = unsafe { pt_ptr.add(p1).read_unaligned() };
        if (existing & PTE_PRESENT) != 0 {
            return Err(MapError::AlreadyMapped);
        }

        let entry = frame.start_address().as_u64() | encode_leaf_flags(flags);
        // SAFETY: valid leaf entry slot in PT.
        unsafe {
            pt_ptr.add(p1).write_unaligned(entry);
        }

        if self.flush_tlb {
            invlpg(virt.as_u64());
        }
        Ok(())
    }

    fn unmap_4k<M: PhysMemory>(
        &mut self,
        virt: VirtAddr,
        phys_mem: &M,
    ) -> Result<PhysFrame, MapError> {
        if !virt.is_aligned(PAGE_SIZE) || !is_canonical(virt.as_u64()) {
            return Err(MapError::UnalignedAddress);
        }

        let (pt_ptr, p1) =
            self.walk_to_pt(virt, None::<(&mut NoFrameSource, PageFlags)>, phys_mem)?;
        // SAFETY: `p1 < 512`, and `pt_ptr` spans 512 * 8 bytes.
        let existing = unsafe { pt_ptr.add(p1).read_unaligned() };
        if (existing & PTE_PRESENT) == 0 {
            return Err(MapError::NotMapped);
        }

        // SAFETY: valid leaf entry slot in PT.
        unsafe {
            pt_ptr.add(p1).write_unaligned(0);
        }
        if self.flush_tlb {
            invlpg(virt.as_u64());
        }

        let phys = PhysAddr::new(existing & ADDR_MASK);
        Ok(PhysFrame::from_start_address(phys).expect("PTE address aligned"))
    }

    fn translate<M: PhysMemory>(
        &self,
        virt: VirtAddr,
        phys_mem: &M,
    ) -> Option<(PhysAddr, PageFlags)> {
        if !is_canonical(virt.as_u64()) {
            return None;
        }
        let [p4, p3, p2, p1] = table_indices(virt);
        let mut table_phys = self.root.start_address();
        let mut writable = true;
        let mut executable = true;
        let mut user = true;

        for (level, idx) in [(4, p4), (3, p3), (2, p2), (1, p1)] {
            let table_ptr = read_table(phys_mem, table_phys)?;
            // SAFETY: `idx < 512` and `read_table` verified 512 * 8 bytes.
            let entry = unsafe { table_ptr.add(idx).read_unaligned() };
            if (entry & PTE_PRESENT) == 0 {
                return None;
            }

            writable &= (entry & PTE_WRITABLE) != 0;
            executable &= (entry & PTE_NO_EXECUTE) == 0;
            user &= (entry & PTE_USER) != 0;

            if level == 1 {
                let phys_base = entry & ADDR_MASK;
                let offset = virt.as_u64() & 0xfff;
                return Some((
                    PhysAddr::new(phys_base | offset),
                    decode_flags(writable, executable, user, entry),
                ));
            }
            if (entry & PTE_HUGE) != 0 {
                let (mask, off_mask) = if level == 3 {
                    (0x000F_FFFF_C000_0000u64, 0x3FFF_FFFFu64) // 1 GiB
                } else {
                    (0x000F_FFFF_FFE0_0000u64, 0x001F_FFFFu64) // 2 MiB
                };
                let phys_base = entry & mask;
                let offset = virt.as_u64() & off_mask;
                return Some((
                    PhysAddr::new(phys_base | offset),
                    decode_flags(writable, executable, user, entry),
                ));
            }

            table_phys = PhysAddr::new(entry & ADDR_MASK);
        }

        None
    }
}

struct NoFrameSource;
impl FrameSource for NoFrameSource {
    fn alloc_zeroed_frame(&mut self) -> Option<PhysFrame> {
        None
    }
}

fn free_lower_table_level<M: PhysMemory>(
    table_phys: PhysAddr,
    level: u8,
    phys_mem: &M,
    free_frame: &mut dyn FnMut(PhysFrame),
) {
    let Some(table_ptr) = read_table(phys_mem, table_phys) else {
        return;
    };
    let limit = if level == 4 { 256 } else { ENTRIES_PER_TABLE };

    for idx in 0..limit {
        // SAFETY: `idx < 512` and `read_table` verified table size.
        let entry = unsafe { table_ptr.add(idx).read_unaligned() };
        if (entry & PTE_PRESENT) == 0 {
            continue;
        }
        let child_phys = PhysAddr::new(entry & ADDR_MASK);
        let Some(child_frame) = PhysFrame::from_start_address(child_phys) else {
            continue;
        };

        if level > 1 && (entry & PTE_HUGE) == 0 {
            free_lower_table_level(child_phys, level - 1, phys_mem, free_frame);
        }
        free_frame(child_frame);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::UnsafeCell;
    use std::vec;
    use std::vec::Vec;

    struct MockPhysMem {
        ram: UnsafeCell<Vec<u8>>,
    }

    impl MockPhysMem {
        fn new(frames: usize) -> Self {
            Self {
                ram: UnsafeCell::new(vec![0u8; frames * PAGE_SIZE as usize]),
            }
        }
    }

    unsafe impl PhysMemory for MockPhysMem {
        fn phys_to_mut_ptr(&self, phys: PhysAddr, len: usize) -> Option<*mut u8> {
            let start = phys.as_u64() as usize;
            let end = start.checked_add(len)?;
            let buf = unsafe { &mut *self.ram.get() };
            if end > buf.len() {
                return None;
            }
            Some(unsafe { buf.as_mut_ptr().add(start) })
        }
    }

    struct BumpAlloc {
        next_frame: u64,
        limit: u64,
    }

    impl FrameSource for BumpAlloc {
        fn alloc_zeroed_frame(&mut self) -> Option<PhysFrame> {
            if self.next_frame >= self.limit {
                return None;
            }
            let frame = PhysFrame::from_start_address(PhysAddr::new(self.next_frame * PAGE_SIZE))?;
            self.next_frame += 1;
            Some(frame)
        }
    }

    #[test]
    fn map_translate_unmap_and_wx_enforcement() {
        let phys_mem = MockPhysMem::new(32);
        let mut alloc = BumpAlloc {
            next_frame: 1,
            limit: 32,
        };
        let root = alloc.alloc_zeroed_frame().expect("root frame");
        let mut mapper = ActivePageMapper::with_root(root);

        let virt = VirtAddr::new(0xffff_ff00_0012_3000);
        let data_frame = alloc.alloc_zeroed_frame().expect("data frame");

        // W^X violation must be rejected before touching tables.
        assert_eq!(
            mapper.map_4k(
                virt,
                data_frame,
                PageFlags::kernel_rw().union(PageFlags::EXECUTE),
                &mut alloc,
                &phys_mem
            ),
            Err(MapError::WxViolation)
        );

        mapper
            .map_4k(
                virt,
                data_frame,
                PageFlags::kernel_rw(),
                &mut alloc,
                &phys_mem,
            )
            .expect("map succeeds");

        let (resolved, flags) = mapper
            .translate(VirtAddr::new(virt.as_u64() + 0x456), &phys_mem)
            .expect("mapped");
        assert_eq!(
            resolved.as_u64(),
            data_frame.start_address().as_u64() + 0x456
        );
        assert!(flags.contains(PageFlags::WRITE));
        assert!(!flags.contains(PageFlags::EXECUTE));

        // Double map rejected.
        assert_eq!(
            mapper.map_4k(
                virt,
                data_frame,
                PageFlags::kernel_rw(),
                &mut alloc,
                &phys_mem
            ),
            Err(MapError::AlreadyMapped)
        );

        let unmapped = mapper.unmap_4k(virt, &phys_mem).expect("unmap");
        assert_eq!(unmapped, data_frame);
        assert_eq!(mapper.translate(virt, &phys_mem), None);
    }

    #[test]
    fn user_root_shares_kernel_half_and_reclaims_user_half() {
        let phys_mem = MockPhysMem::new(32);
        let mut alloc = BumpAlloc {
            next_frame: 1,
            limit: 32,
        };
        let kernel_root = alloc.alloc_zeroed_frame().unwrap();
        let mut kernel_mapper = ActivePageMapper::with_root(kernel_root);
        let k_virt = VirtAddr::new(0xffff_ffff_8000_0000);
        let k_frame = alloc.alloc_zeroed_frame().unwrap();
        kernel_mapper
            .map_4k(
                k_virt,
                k_frame,
                PageFlags::kernel_rx(),
                &mut alloc,
                &phys_mem,
            )
            .unwrap();

        let user_root =
            ActivePageMapper::create_user_root_from(kernel_root, &mut alloc, &phys_mem).unwrap();
        let mut user_mapper = ActivePageMapper::with_root(user_root);

        // User space inherits kernel upper-half mappings.
        assert_eq!(
            user_mapper.translate(k_virt, &phys_mem).map(|(p, _)| p),
            Some(k_frame.start_address())
        );

        let u_virt = VirtAddr::new(0x0000_0000_0040_0000);
        let u_frame = alloc.alloc_zeroed_frame().unwrap();
        user_mapper
            .map_4k(u_virt, u_frame, PageFlags::user_rx(), &mut alloc, &phys_mem)
            .unwrap();
        assert_eq!(kernel_mapper.translate(u_virt, &phys_mem), None);

        let mut freed = Vec::new();
        ActivePageMapper::destroy_user_root(user_root, &phys_mem, &mut |f| freed.push(f));
        assert!(freed.contains(&u_frame));
        assert!(freed.contains(&user_root));
        assert!(!freed.contains(&k_frame));
        assert!(!freed.contains(&kernel_root));
    }
}
