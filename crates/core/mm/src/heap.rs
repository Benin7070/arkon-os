//! Compact, privacy-scrubbing coalescing free-list kernel heap (`GlobalAlloc`).
//!
//! All block starts and sizes are multiples of `MIN_BLOCK` (16 bytes), which
//! eliminates per-allocation headers while supporting arbitrary power-of-two
//! alignments and full address-ordered block coalescing. Freed blocks are
//! zeroed before returning to the free list so stale data does not linger.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, Ordering};

use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::mem::PhysMemory;
use hal::paging::{MapError, PageFlags, PageMapper};

use crate::FrameAllocator;

const MIN_BLOCK: usize = 16;

#[repr(C)]
struct FreeNode {
    size: usize,
    next: Option<NonNull<FreeNode>>,
}

const _: () = assert!(size_of::<FreeNode>() <= MIN_BLOCK);
const _: () = assert!(align_of::<FreeNode>() <= MIN_BLOCK);

/// Live heap usage snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeapStats {
    /// Total bytes managed by the heap.
    pub total_bytes: usize,
    /// Bytes currently allocated to callers.
    pub used_bytes: usize,
    /// Bytes currently free.
    pub free_bytes: usize,
    /// Number of active (unfreed) allocations.
    pub active_allocs: usize,
    /// Number of coalesced free regions in the free list.
    pub free_blocks: usize,
}

struct HeapInner {
    head: Option<NonNull<FreeNode>>,
    total_bytes: usize,
    used_bytes: usize,
    active_allocs: usize,
}

impl HeapInner {
    const fn empty() -> Self {
        Self {
            head: None,
            total_bytes: 0,
            used_bytes: 0,
            active_allocs: 0,
        }
    }

    unsafe fn init(&mut self, start: *mut u8, size: usize) {
        let start_addr = start as usize;
        let end_addr = start_addr.saturating_add(size);
        let aligned_start = align_up(start_addr, MIN_BLOCK);
        let aligned_end = align_down(end_addr, MIN_BLOCK);

        if aligned_end <= aligned_start || (aligned_end - aligned_start) < MIN_BLOCK {
            return;
        }

        let usable = aligned_end - aligned_start;
        // SAFETY: caller guarantees `[start, start + size)` is mapped, writable, and unused.
        unsafe {
            ptr::write_bytes(aligned_start as *mut u8, 0, usable);
        }
        let node_ptr = aligned_start as *mut FreeNode;
        // SAFETY: `aligned_start` is `MIN_BLOCK`-aligned and spans at least `MIN_BLOCK` bytes.
        unsafe {
            node_ptr.write(FreeNode {
                size: usable,
                next: None,
            });
        }
        self.head = NonNull::new(node_ptr);
        self.total_bytes = usable;
        self.used_bytes = 0;
        self.active_allocs = 0;
    }

    unsafe fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if layout.size() == 0 {
            return layout.align() as *mut u8;
        }

        let alloc_size = align_up(layout.size().max(MIN_BLOCK), MIN_BLOCK);
        let req_align = layout.align().max(MIN_BLOCK);

        let mut prev: Option<NonNull<FreeNode>> = None;
        let mut curr = self.head;

        while let Some(node_nn) = curr {
            // SAFETY: free list nodes are valid, aligned, and exclusively owned by `HeapInner`.
            let node = unsafe { node_nn.as_ref() };
            let node_addr = node_nn.as_ptr() as usize;
            let node_end = node_addr + node.size;
            let node_next = node.next;

            let user_addr = align_up(node_addr, req_align);
            let Some(alloc_end) = user_addr.checked_add(alloc_size) else {
                prev = curr;
                curr = node_next;
                continue;
            };

            if alloc_end <= node_end {
                let front_pad = user_addr - node_addr;
                let back_pad = node_end - alloc_end;

                // Link replacement nodes (front_pad and/or back_pad) into the sorted free list.
                let mut tail_next = node_next;
                if back_pad >= MIN_BLOCK {
                    let back_ptr = alloc_end as *mut FreeNode;
                    // SAFETY: `alloc_end` is `MIN_BLOCK`-aligned and spans `back_pad >= MIN_BLOCK`.
                    unsafe {
                        back_ptr.write(FreeNode {
                            size: back_pad,
                            next: tail_next,
                        });
                    }
                    tail_next = NonNull::new(back_ptr);
                }

                if front_pad >= MIN_BLOCK {
                    // SAFETY: `node_nn` remains at `node_addr` with shrunk `size = front_pad`.
                    unsafe {
                        (*node_nn.as_ptr()).size = front_pad;
                        (*node_nn.as_ptr()).next = tail_next;
                    }
                } else {
                    match prev {
                        Some(p) => unsafe { (*p.as_ptr()).next = tail_next },
                        None => self.head = tail_next,
                    }
                }

                self.used_bytes += alloc_size;
                self.active_allocs += 1;
                return user_addr as *mut u8;
            }

            prev = curr;
            curr = node_next;
        }

        ptr::null_mut()
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
        if layout.size() == 0 || ptr.is_null() {
            return;
        }

        let alloc_size = align_up(layout.size().max(MIN_BLOCK), MIN_BLOCK);
        // Privacy by default: scrub freed heap memory before returning it to the free list.
        // SAFETY: caller guarantees `ptr` was allocated with `layout` and is valid for `alloc_size`.
        unsafe {
            ptr::write_bytes(ptr, 0, alloc_size);
        }

        let freed_addr = ptr as usize;
        let freed_end = freed_addr + alloc_size;

        let mut prev: Option<NonNull<FreeNode>> = None;
        let mut curr = self.head;
        while let Some(node_nn) = curr {
            if (node_nn.as_ptr() as usize) > freed_addr {
                break;
            }
            prev = curr;
            // SAFETY: valid free list node.
            curr = unsafe { node_nn.as_ref().next };
        }

        let new_node_ptr = freed_addr as *mut FreeNode;
        // SAFETY: `freed_addr` is `MIN_BLOCK`-aligned and spans `alloc_size >= MIN_BLOCK`.
        unsafe {
            new_node_ptr.write(FreeNode {
                size: alloc_size,
                next: curr,
            });
        }
        let mut inserted = NonNull::new(new_node_ptr).expect("non-null heap pointer");

        // Coalesce with the next node if contiguous.
        if let Some(next_nn) = curr {
            let next_addr = next_nn.as_ptr() as usize;
            if freed_end == next_addr {
                // SAFETY: both `inserted` and `next_nn` are valid contiguous free blocks.
                unsafe {
                    let next_ref = next_nn.as_ref();
                    (*inserted.as_ptr()).size += next_ref.size;
                    (*inserted.as_ptr()).next = next_ref.next;
                }
            }
        }

        // Link (and coalesce) with the previous node if contiguous.
        match prev {
            Some(prev_nn) => {
                let prev_addr = prev_nn.as_ptr() as usize;
                // SAFETY: `prev_nn` is a valid free node preceding `inserted`.
                let prev_size = unsafe { prev_nn.as_ref().size };
                if prev_addr + prev_size == freed_addr {
                    unsafe {
                        let ins_ref = inserted.as_ref();
                        (*prev_nn.as_ptr()).size += ins_ref.size;
                        (*prev_nn.as_ptr()).next = ins_ref.next;
                    }
                    inserted = prev_nn;
                } else {
                    unsafe {
                        (*prev_nn.as_ptr()).next = Some(inserted);
                    }
                }
            }
            None => {
                self.head = Some(inserted);
            }
        }
        let _ = inserted;

        self.used_bytes = self.used_bytes.saturating_sub(alloc_size);
        self.active_allocs = self.active_allocs.saturating_sub(1);
    }

    fn stats(&self) -> HeapStats {
        let mut free_blocks = 0usize;
        let mut curr = self.head;
        while let Some(node_nn) = curr {
            free_blocks += 1;
            // SAFETY: valid free list node.
            curr = unsafe { node_nn.as_ref().next };
        }
        HeapStats {
            total_bytes: self.total_bytes,
            used_bytes: self.used_bytes,
            free_bytes: self.total_bytes.saturating_sub(self.used_bytes),
            active_allocs: self.active_allocs,
            free_blocks,
        }
    }
}

/// Thread-safe global kernel heap allocator backed by [`HeapInner`].
pub struct LockedHeap {
    locked: AtomicBool,
    inner: UnsafeCell<HeapInner>,
}

// SAFETY: `locked` serializes all mutable access to `inner`.
unsafe impl Sync for LockedHeap {}

impl LockedHeap {
    /// Construct an empty, uninitialized heap suitable for a `static` `#[global_allocator]`.
    pub const fn empty() -> Self {
        Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(HeapInner::empty()),
        }
    }

    /// Initialize the heap over `[start, start + size)`.
    ///
    /// # Safety
    /// The caller must ensure the memory range is mapped, writable, exclusively owned
    /// by this allocator, and remains valid for the lifetime of the heap.
    pub unsafe fn init(&self, start: *mut u8, size: usize) {
        self.with_lock(|inner| unsafe { inner.init(start, size) });
    }

    /// Return live heap usage statistics.
    pub fn stats(&self) -> HeapStats {
        self.with_lock(|inner| inner.stats())
    }

    fn with_lock<R>(&self, f: impl FnOnce(&mut HeapInner) -> R) -> R {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        // SAFETY: `locked` is held exclusively by this caller.
        let res = f(unsafe { &mut *self.inner.get() });
        self.locked.store(false, Ordering::Release);
        res
    }
}

unsafe impl GlobalAlloc for LockedHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.with_lock(|inner| unsafe { inner.alloc(layout) })
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.with_lock(|inner| unsafe { inner.dealloc(ptr, layout) });
    }
}

/// Map `page_count` zeroed 4 KiB physical frames at `virt_start` with `W^X`-safe RW flags.
///
/// Rolls back partial mappings if allocation or mapping fails.
pub fn map_heap_region<M: PhysMemory, P: PageMapper>(
    mapper: &mut P,
    alloc: &mut FrameAllocator<M>,
    phys_mem: &M,
    virt_start: VirtAddr,
    page_count: usize,
) -> Result<usize, MapError> {
    if !virt_start.is_aligned(PAGE_SIZE) {
        return Err(MapError::UnalignedAddress);
    }

    let mut mapped = 0usize;
    while mapped < page_count {
        let Some(virt) = virt_start
            .as_u64()
            .checked_add((mapped as u64) * PAGE_SIZE)
            .map(VirtAddr::new)
        else {
            rollback_heap(mapper, alloc, phys_mem, virt_start, mapped);
            return Err(MapError::UnalignedAddress);
        };

        let Ok(frame) = alloc.alloc_frame() else {
            rollback_heap(mapper, alloc, phys_mem, virt_start, mapped);
            return Err(MapError::FrameAllocFailed);
        };

        if let Err(err) = mapper.map_4k(virt, frame, PageFlags::kernel_rw(), alloc, phys_mem) {
            let _ = alloc.dealloc_frame(frame);
            rollback_heap(mapper, alloc, phys_mem, virt_start, mapped);
            return Err(err);
        }

        mapped += 1;
    }

    Ok(page_count * PAGE_SIZE as usize)
}

fn rollback_heap<M: PhysMemory, P: PageMapper>(
    mapper: &mut P,
    alloc: &mut FrameAllocator<M>,
    phys_mem: &M,
    virt_start: VirtAddr,
    mapped_pages: usize,
) {
    for i in 0..mapped_pages {
        let virt = VirtAddr::new(virt_start.as_u64() + (i as u64) * PAGE_SIZE);
        if let Ok(frame) = mapper.unmap_4k(virt, phys_mem) {
            let _ = alloc.dealloc_frame(frame);
        }
    }
}

const fn align_up(value: usize, align: usize) -> usize {
    debug_assert!(align.is_power_of_two());
    let mask = align - 1;
    (value + mask) & !mask
}

const fn align_down(value: usize, align: usize) -> usize {
    debug_assert!(align.is_power_of_two());
    value & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C, align(4096))]
    struct Backing([u8; 64 * 1024]);

    #[test]
    fn alloc_align_coalesce_and_scrub() {
        let mut backing = Backing([0xAA; 64 * 1024]);
        let heap = LockedHeap::empty();
        unsafe { heap.init(backing.0.as_mut_ptr(), backing.0.len()) };

        let init_stats = heap.stats();
        assert_eq!(init_stats.total_bytes, 64 * 1024);
        assert_eq!(init_stats.used_bytes, 0);
        assert_eq!(init_stats.free_blocks, 1);

        let l1 = Layout::from_size_align(24, 8).unwrap();
        let l2 = Layout::from_size_align(128, 256).unwrap();
        let l3 = Layout::from_size_align(32, 16).unwrap();

        let p1 = unsafe { heap.alloc(l1) };
        let p2 = unsafe { heap.alloc(l2) };
        let p3 = unsafe { heap.alloc(l3) };
        assert!(!p1.is_null() && !p2.is_null() && !p3.is_null());
        assert_eq!((p2 as usize) % 256, 0);
        assert_eq!(heap.stats().active_allocs, 3);

        // Fill p2 with sensitive bytes, free it, and verify immediate scrub.
        unsafe { ptr::write_bytes(p2, 0x5C, 128) };
        unsafe { heap.dealloc(p2, l2) };
        let p2_slice = unsafe { core::slice::from_raw_parts(p2, 128) };
        // Note: first 16 bytes hold FreeNode; remaining bytes are zeroed, and
        // after coalescing the entire heap back to 1 block, let's check full scrub!
        assert!(p2_slice[16..].iter().all(|&b| b == 0));

        unsafe {
            heap.dealloc(p1, l1);
            heap.dealloc(p3, l3);
        }

        let end_stats = heap.stats();
        assert_eq!(end_stats.used_bytes, 0);
        assert_eq!(end_stats.active_allocs, 0);
        assert_eq!(end_stats.free_blocks, 1);
    }

    #[test]
    fn oom_returns_null_and_allows_reuse_after_free() {
        let mut backing = Backing([0; 64 * 1024]);
        let heap = LockedHeap::empty();
        unsafe { heap.init(backing.0.as_mut_ptr(), 4096) };

        let big = Layout::from_size_align(2048, 16).unwrap();
        let a = unsafe { heap.alloc(big) };
        let b = unsafe { heap.alloc(big) };
        let c = unsafe { heap.alloc(big) };
        assert!(!a.is_null());
        assert!(!b.is_null());
        assert!(c.is_null());

        unsafe { heap.dealloc(a, big) };
        let d = unsafe { heap.alloc(big) };
        assert!(!d.is_null());
    }
}
