//! Privacy-preserving bitmap physical page-frame allocator.
//!
//! Stores 1 bit per 4 KiB usable physical frame inside the first usable region
//! large enough to hold the bitmap (~0.003% RAM overhead) and zeroes frames on
//! both allocation and deallocation so stale data never leaks across owners.

use core::ptr;
use hal::addr::{PAGE_SIZE, PhysAddr};
use hal::mem::{FrameSource, MemoryKind, MemoryRegion, PhysFrame, PhysMemory};

/// Maximum number of disjoint usable physical RAM regions tracked by the allocator.
pub const MAX_USABLE_REGIONS: usize = 64;

/// Errors returned by [`FrameAllocator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// No usable memory region was large enough to hold the frame bitmap.
    NoUsableMemory,
    /// More than [`MAX_USABLE_REGIONS`] usable memory regions were supplied.
    TooManyRegions,
    /// All usable physical frames are currently allocated.
    OutOfMemory,
    /// Attempted to free a frame that was already free.
    DoubleFree,
    /// Attempted to free a frame outside managed usable memory (or a bitmap metadata frame).
    NotOwned,
    /// Physical memory translation failed when accessing a frame or bitmap.
    TranslationFailed,
}

/// Live physical frame accounting snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Number of usable physical regions managed.
    pub regions: usize,
    /// Total managed 4 KiB frames (including metadata frames).
    pub total_frames: usize,
    /// Currently allocated frames (including bitmap metadata frames).
    pub allocated_frames: usize,
    /// Currently free frames available for allocation.
    pub free_frames: usize,
    /// Physical bytes reserved for the frame allocator's own bitmap.
    pub metadata_bytes: usize,
}

#[derive(Clone, Copy)]
struct RegionBitmap {
    base: PhysAddr,
    frame_count: usize,
    free_frames: usize,
    word_count: usize,
    bitmap_phys: PhysAddr,
    next_word: usize,
}

impl RegionBitmap {
    fn end_addr(&self) -> u64 {
        self.base.as_u64() + (self.frame_count as u64) * PAGE_SIZE
    }

    fn contains(&self, addr: PhysAddr) -> bool {
        let raw = addr.as_u64();
        raw >= self.base.as_u64() && raw < self.end_addr()
    }
}

/// Physical page-frame allocator backed by a packed per-region bitmap.
pub struct FrameAllocator<M: PhysMemory> {
    phys_mem: M,
    regions: [Option<RegionBitmap>; MAX_USABLE_REGIONS],
    region_count: usize,
    total_frames: usize,
    allocated_frames: usize,
    metadata_start: PhysAddr,
    metadata_end: PhysAddr,
}

impl<M: PhysMemory> FrameAllocator<M> {
    /// Initialize a [`FrameAllocator`] from firmware/bootloader memory regions.
    pub fn init(phys_mem: M, memory_map: &[MemoryRegion]) -> Result<Self, FrameError> {
        let mut regions = [None; MAX_USABLE_REGIONS];
        let mut region_count = 0usize;
        let mut total_frames = 0usize;
        let mut total_bitmap_bytes = 0usize;

        for region in memory_map {
            if region.kind != MemoryKind::Usable {
                continue;
            }
            let Some(aligned_start) = region.base.align_up(PAGE_SIZE) else {
                continue;
            };
            // Never hand out physical frame 0x0 so null physical pointers stay invalid.
            let start = if aligned_start.as_u64() == 0 {
                PhysAddr::new(PAGE_SIZE)
            } else {
                aligned_start
            };
            let end = region.end().align_down(PAGE_SIZE);
            if end.as_u64() <= start.as_u64() {
                continue;
            }

            if region_count >= MAX_USABLE_REGIONS {
                return Err(FrameError::TooManyRegions);
            }

            let frame_count = ((end.as_u64() - start.as_u64()) / PAGE_SIZE) as usize;
            let word_count = frame_count.div_ceil(64);
            let bitmap_bytes = word_count * size_of::<u64>();

            regions[region_count] = Some(RegionBitmap {
                base: start,
                frame_count,
                free_frames: frame_count,
                word_count,
                bitmap_phys: PhysAddr::new(0),
                next_word: 0,
            });
            region_count += 1;
            total_frames += frame_count;
            total_bitmap_bytes += bitmap_bytes;
        }

        if region_count == 0 {
            return Err(FrameError::NoUsableMemory);
        }

        let metadata_pages = total_bitmap_bytes.div_ceil(PAGE_SIZE as usize);
        let metadata_bytes = metadata_pages * PAGE_SIZE as usize;

        let host_idx = regions[..region_count]
            .iter()
            .position(|slot| {
                slot.as_ref()
                    .is_some_and(|r| r.frame_count >= metadata_pages)
            })
            .ok_or(FrameError::NoUsableMemory)?;

        let metadata_start = regions[host_idx].as_ref().unwrap().base;
        let metadata_end = PhysAddr::new(metadata_start.as_u64() + metadata_bytes as u64);

        let meta_ptr = phys_mem
            .phys_to_mut_ptr(metadata_start, metadata_bytes)
            .ok_or(FrameError::TranslationFailed)?;
        // SAFETY: `phys_to_mut_ptr` guarantees `metadata_bytes` valid writable bytes.
        unsafe {
            ptr::write_bytes(meta_ptr, 0, metadata_bytes);
        }

        // Assign each region's bitmap slice inside `[metadata_start, metadata_end)`.
        let mut cursor = metadata_start.as_u64();
        for slot in &mut regions[..region_count] {
            let r = slot.as_mut().unwrap();
            r.bitmap_phys = PhysAddr::new(cursor);
            cursor += (r.word_count * size_of::<u64>()) as u64;

            // Mark padding bits in the final u64 word as occupied so scans stay in bounds.
            let rem = r.frame_count % 64;
            if rem != 0 {
                let last_word_phys = PhysAddr::new(
                    r.bitmap_phys.as_u64() + ((r.word_count - 1) * size_of::<u64>()) as u64,
                );
                let ptr = phys_mem
                    .phys_to_mut_ptr(last_word_phys, size_of::<u64>())
                    .ok_or(FrameError::TranslationFailed)?;
                let mask = !((1u64 << rem) - 1);
                // SAFETY: aligned/writable within `metadata_bytes`, using unaligned write for host safety.
                unsafe {
                    let prev = ptr.cast::<u64>().read_unaligned();
                    ptr.cast::<u64>().write_unaligned(prev | mask);
                }
            }
        }

        // Reserve the metadata pages themselves in the hosting region's bitmap.
        {
            let host = regions[host_idx].as_mut().unwrap();
            for frame_idx in 0..metadata_pages {
                set_bit(&phys_mem, host.bitmap_phys, frame_idx)?;
            }
            host.free_frames -= metadata_pages;
        }

        Ok(Self {
            phys_mem,
            regions,
            region_count,
            total_frames,
            allocated_frames: metadata_pages,
            metadata_start,
            metadata_end,
        })
    }

    /// Allocate a single zeroed 4 KiB physical frame.
    pub fn alloc_frame(&mut self) -> Result<PhysFrame, FrameError> {
        for slot in &mut self.regions[..self.region_count] {
            let r = slot.as_mut().unwrap();
            if r.free_frames == 0 {
                continue;
            }

            let word_bytes = r.word_count * size_of::<u64>();
            let base_ptr = self
                .phys_mem
                .phys_to_mut_ptr(r.bitmap_phys, word_bytes)
                .ok_or(FrameError::TranslationFailed)?
                .cast::<u64>();

            for offset in 0..r.word_count {
                let w = (r.next_word + offset) % r.word_count;
                // SAFETY: `w < r.word_count`, and `base_ptr` spans `word_bytes`.
                let word = unsafe { base_ptr.add(w).read_unaligned() };
                if word == u64::MAX {
                    continue;
                }

                let bit = word.trailing_ones() as usize;
                let updated = word | (1u64 << bit);
                // SAFETY: same valid word slot.
                unsafe {
                    base_ptr.add(w).write_unaligned(updated);
                }

                r.next_word = w;
                r.free_frames -= 1;
                self.allocated_frames += 1;

                let frame_idx = w * 64 + bit;
                let phys = PhysAddr::new(r.base.as_u64() + (frame_idx as u64) * PAGE_SIZE);
                zero_frame(&self.phys_mem, phys)?;
                return Ok(PhysFrame::from_start_address(phys).expect("page-aligned"));
            }
        }

        Err(FrameError::OutOfMemory)
    }

    /// Allocate `count` physically contiguous zeroed 4 KiB frames (for DMA rings).
    pub fn alloc_contiguous_frames(&mut self, count: usize) -> Result<PhysFrame, FrameError> {
        if count == 0 {
            return Err(FrameError::NotOwned);
        }
        if count == 1 {
            return self.alloc_frame();
        }

        for slot in &mut self.regions[..self.region_count] {
            let r = slot.as_mut().unwrap();
            if r.free_frames < count || r.frame_count < count {
                continue;
            }
            let word_bytes = r.word_count * size_of::<u64>();
            let base_ptr = self
                .phys_mem
                .phys_to_mut_ptr(r.bitmap_phys, word_bytes)
                .ok_or(FrameError::TranslationFailed)?
                .cast::<u64>();

            let mut run = 0usize;
            let mut run_start = 0usize;
            for idx in 0..r.frame_count {
                // SAFETY: `idx / 64 < r.word_count`.
                let word = unsafe { base_ptr.add(idx / 64).read_unaligned() };
                let occupied = (word & (1u64 << (idx % 64))) != 0;
                if occupied {
                    run = 0;
                    run_start = idx + 1;
                    continue;
                }
                run += 1;
                if run == count {
                    for f in run_start..run_start + count {
                        set_bit(&self.phys_mem, r.bitmap_phys, f)?;
                        let phys = PhysAddr::new(r.base.as_u64() + (f as u64) * PAGE_SIZE);
                        zero_frame(&self.phys_mem, phys)?;
                    }
                    r.free_frames -= count;
                    self.allocated_frames += count;
                    let start_phys =
                        PhysAddr::new(r.base.as_u64() + (run_start as u64) * PAGE_SIZE);
                    return Ok(PhysFrame::from_start_address(start_phys).expect("page-aligned"));
                }
            }
        }

        Err(FrameError::OutOfMemory)
    }

    /// Scrub (zero) and return a previously allocated 4 KiB physical frame.
    pub fn dealloc_frame(&mut self, frame: PhysFrame) -> Result<(), FrameError> {
        let addr = frame.start_address();
        if addr.as_u64() >= self.metadata_start.as_u64()
            && addr.as_u64() < self.metadata_end.as_u64()
        {
            return Err(FrameError::NotOwned);
        }

        let Some(region_idx) = self.regions[..self.region_count]
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|r| r.contains(addr)))
        else {
            return Err(FrameError::NotOwned);
        };

        let r = self.regions[region_idx].as_mut().unwrap();
        let frame_idx = ((addr.as_u64() - r.base.as_u64()) / PAGE_SIZE) as usize;
        let w = frame_idx / 64;
        let bit = frame_idx % 64;

        let word_phys = PhysAddr::new(r.bitmap_phys.as_u64() + (w * size_of::<u64>()) as u64);
        let word_ptr = self
            .phys_mem
            .phys_to_mut_ptr(word_phys, size_of::<u64>())
            .ok_or(FrameError::TranslationFailed)?
            .cast::<u64>();

        // SAFETY: `word_ptr` points to a valid `u64` bitmap word.
        let word = unsafe { word_ptr.read_unaligned() };
        if (word & (1u64 << bit)) == 0 {
            return Err(FrameError::DoubleFree);
        }

        // Scrub frame contents before returning it to the free pool.
        zero_frame(&self.phys_mem, addr)?;

        // SAFETY: `word_ptr` remains valid for writing back the cleared bit.
        unsafe {
            word_ptr.write_unaligned(word & !(1u64 << bit));
        }

        r.free_frames += 1;
        self.allocated_frames -= 1;
        if w < r.next_word {
            r.next_word = w;
        }
        Ok(())
    }

    /// Return live physical frame usage statistics.
    pub fn stats(&self) -> FrameStats {
        FrameStats {
            regions: self.region_count,
            total_frames: self.total_frames,
            allocated_frames: self.allocated_frames,
            free_frames: self.total_frames - self.allocated_frames,
            metadata_bytes: (self.metadata_end.as_u64() - self.metadata_start.as_u64()) as usize,
        }
    }

    /// Borrow the underlying [`PhysMemory`] adapter.
    pub fn phys_memory(&self) -> &M {
        &self.phys_mem
    }
}

impl<M: PhysMemory> FrameSource for FrameAllocator<M> {
    fn alloc_zeroed_frame(&mut self) -> Option<PhysFrame> {
        self.alloc_frame().ok()
    }
}

fn set_bit<M: PhysMemory>(
    phys_mem: &M,
    bitmap_phys: PhysAddr,
    frame_idx: usize,
) -> Result<(), FrameError> {
    let w = frame_idx / 64;
    let bit = frame_idx % 64;
    let word_phys = PhysAddr::new(bitmap_phys.as_u64() + (w * size_of::<u64>()) as u64);
    let word_ptr = phys_mem
        .phys_to_mut_ptr(word_phys, size_of::<u64>())
        .ok_or(FrameError::TranslationFailed)?
        .cast::<u64>();
    // SAFETY: `word_ptr` points to an initialized `u64` bitmap word.
    unsafe {
        let word = word_ptr.read_unaligned();
        word_ptr.write_unaligned(word | (1u64 << bit));
    }
    Ok(())
}

fn zero_frame<M: PhysMemory>(phys_mem: &M, phys: PhysAddr) -> Result<(), FrameError> {
    let ptr = phys_mem
        .phys_to_mut_ptr(phys, PAGE_SIZE as usize)
        .ok_or(FrameError::TranslationFailed)?;
    // SAFETY: `phys_to_mut_ptr` guarantees `PAGE_SIZE` writable bytes at `ptr`.
    unsafe {
        ptr::write_bytes(ptr, 0, PAGE_SIZE as usize);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::UnsafeCell;

    struct MockPhysMem {
        ram: UnsafeCell<Vec<u8>>,
    }

    impl MockPhysMem {
        fn new(size: usize, fill: u8) -> Self {
            Self {
                ram: UnsafeCell::new(vec![fill; size]),
            }
        }

        fn read_slice(&self, phys: PhysAddr, len: usize) -> Vec<u8> {
            let start = phys.as_u64() as usize;
            unsafe { (&*self.ram.get())[start..start + len].to_vec() }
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

    #[test]
    fn skips_frame_zero_and_allocates_zeroed_frames() {
        let mem = MockPhysMem::new(64 * 4096, 0xAA);
        let regions = [
            MemoryRegion {
                base: PhysAddr::new(0x0),
                length: 4 * 4096,
                kind: MemoryKind::Usable,
            },
            MemoryRegion {
                base: PhysAddr::new(0x10_000),
                length: 8 * 4096,
                kind: MemoryKind::Usable,
            },
        ];

        let mut alloc = FrameAllocator::init(mem, &regions).expect("init succeeds");
        let stats = alloc.stats();
        // Region 0 gives 3 usable frames (skips 0x0), Region 1 gives 8 -> 11 total, 1 metadata frame.
        assert_eq!(stats.regions, 2);
        assert_eq!(stats.total_frames, 11);
        assert_eq!(stats.allocated_frames, 1);
        assert_eq!(stats.free_frames, 10);

        let mut frames = Vec::new();
        for _ in 0..10 {
            let f = alloc.alloc_frame().expect("frame available");
            assert_ne!(f.start_address(), PhysAddr::new(0));
            assert_eq!(
                alloc.phys_memory().read_slice(f.start_address(), 4096),
                vec![0u8; 4096]
            );
            frames.push(f);
        }

        assert_eq!(alloc.alloc_frame(), Err(FrameError::OutOfMemory));
        assert_eq!(alloc.stats().free_frames, 0);

        // Write secret pattern, free, verify frame is scrubbed before reuse.
        let target = frames[3];
        let ptr = alloc
            .phys_memory()
            .phys_to_mut_ptr(target.start_address(), 4096)
            .unwrap();
        unsafe { ptr::write_bytes(ptr, 0x5A, 4096) };

        alloc.dealloc_frame(target).expect("dealloc succeeds");
        assert_eq!(
            alloc.phys_memory().read_slice(target.start_address(), 4096),
            vec![0u8; 4096]
        );
        assert_eq!(alloc.dealloc_frame(target), Err(FrameError::DoubleFree));
    }

    #[test]
    fn rejects_metadata_and_unowned_dealloc() {
        let mem = MockPhysMem::new(16 * 4096, 0);
        let regions = [MemoryRegion {
            base: PhysAddr::new(0x1000),
            length: 4 * 4096,
            kind: MemoryKind::Usable,
        }];
        let mut alloc = FrameAllocator::init(mem, &regions).expect("init");

        let meta_frame = PhysFrame::from_start_address(PhysAddr::new(0x1000)).unwrap();
        assert_eq!(alloc.dealloc_frame(meta_frame), Err(FrameError::NotOwned));

        let unowned = PhysFrame::from_start_address(PhysAddr::new(0x9000)).unwrap();
        assert_eq!(alloc.dealloc_frame(unowned), Err(FrameError::NotOwned));
    }

    #[test]
    fn allocates_contiguous_zeroed_frames() {
        let mem = MockPhysMem::new(16 * 4096, 0xCC);
        let regions = [MemoryRegion {
            base: PhysAddr::new(0x1000),
            length: 8 * 4096,
            kind: MemoryKind::Usable,
        }];
        let mut alloc = FrameAllocator::init(mem, &regions).expect("init");
        // Occupy first frame, then request 3 contiguous frames.
        let _single = alloc.alloc_frame().unwrap();
        let base = alloc.alloc_contiguous_frames(3).expect("contiguous 3");
        for idx in 0..3u64 {
            let p = PhysAddr::new(base.start_address().as_u64() + idx * 4096);
            assert_eq!(alloc.phys_memory().read_slice(p, 4096), vec![0u8; 4096]);
        }
    }
}
