//! Demand-paged coalescing user-space heap backed by `SYS_MMAP`.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::{PROT_READ, PROT_WRITE, mmap, yield_now};

const CHUNK_BYTES: usize = 64 * 1024;
const PAGE_BYTES: usize = 4096;
const MIN_ALIGN: usize = 16;

#[repr(C)]
struct FreeNode {
    size: usize,
    next: *mut FreeNode,
}

#[repr(C)]
struct AllocHeader {
    block_start: usize,
    block_size: usize,
}

struct HeapInner {
    head: *mut FreeNode,
}

impl HeapInner {
    const fn empty() -> Self {
        Self { head: null_mut() }
    }

    unsafe fn insert_free(&mut self, addr: usize, size: usize) {
        if size < core::mem::size_of::<FreeNode>() {
            return;
        }
        let mut prev: *mut FreeNode = null_mut();
        let mut curr = self.head;
        while !curr.is_null() && (curr as usize) < addr {
            prev = curr;
            curr = unsafe { (*curr).next };
        }

        let node = addr as *mut FreeNode;
        unsafe {
            (*node).size = size;
            (*node).next = curr;
        }
        if prev.is_null() {
            self.head = node;
        } else {
            unsafe { (*prev).next = node };
            let prev_end = (prev as usize) + unsafe { (*prev).size };
            if prev_end == addr {
                unsafe {
                    (*prev).size += (*node).size;
                    (*prev).next = (*node).next;
                }
                unsafe { self.coalesce_next(prev) };
                return;
            }
        }
        unsafe { self.coalesce_next(node) };
    }

    unsafe fn coalesce_next(&mut self, node: *mut FreeNode) {
        let next = unsafe { (*node).next };
        if !next.is_null() && (node as usize) + unsafe { (*node).size } == (next as usize) {
            unsafe {
                (*node).size += (*next).size;
                (*node).next = (*next).next;
            }
        }
    }

    unsafe fn try_alloc(&mut self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(MIN_ALIGN);
        let hdr_sz = core::mem::size_of::<AllocHeader>();
        let min_free = core::mem::size_of::<FreeNode>();
        let req = layout.size().max(1);

        let mut prev: *mut FreeNode = null_mut();
        let mut curr = self.head;
        while !curr.is_null() {
            let start = curr as usize;
            let total = unsafe { (*curr).size };
            let ret = align_up(start + hdr_sz, align);
            let end = align_up(ret.saturating_add(req), MIN_ALIGN);
            if end <= start + total {
                let next = unsafe { (*curr).next };
                if prev.is_null() {
                    self.head = next;
                } else {
                    unsafe { (*prev).next = next };
                }

                let slack = (start + total) - end;
                let block_size = if slack >= min_free {
                    unsafe { self.insert_free(end, slack) };
                    end - start
                } else {
                    total
                };
                let hdr = (ret - hdr_sz) as *mut AllocHeader;
                unsafe {
                    hdr.write(AllocHeader {
                        block_start: start,
                        block_size,
                    });
                }
                return ret as *mut u8;
            }
            prev = curr;
            curr = unsafe { (*curr).next };
        }
        null_mut()
    }

    unsafe fn alloc_or_grow(&mut self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { self.try_alloc(layout) };
        if !ptr.is_null() {
            return ptr;
        }
        let align = layout.align().max(MIN_ALIGN);
        let need = align_up(layout.size().saturating_add(align + 32), PAGE_BYTES).max(CHUNK_BYTES);
        let mapped = mmap(0, need, PROT_READ | PROT_WRITE);
        if mapped <= 0 {
            return null_mut();
        }
        unsafe {
            self.insert_free(mapped as usize, need);
            self.try_alloc(layout)
        }
    }

    unsafe fn free_and_scrub(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        let hdr = (ptr as usize - core::mem::size_of::<AllocHeader>()) as *const AllocHeader;
        let AllocHeader {
            block_start,
            block_size,
        } = unsafe { hdr.read() };
        // SAFETY: `[block_start, block_start + block_size)` belongs exclusively to this allocation.
        unsafe {
            core::ptr::write_bytes(block_start as *mut u8, 0, block_size);
            self.insert_free(block_start, block_size);
        }
    }
}

/// Spinlocked Ring 3 global allocator backed by lazy `SYS_MMAP` chunks.
pub struct UserHeap {
    lock: AtomicBool,
    inner: core::cell::UnsafeCell<HeapInner>,
}

// SAFETY: `lock` serializes mutable access to `inner`.
unsafe impl Sync for UserHeap {}

impl UserHeap {
    const fn empty() -> Self {
        Self {
            lock: AtomicBool::new(false),
            inner: core::cell::UnsafeCell::new(HeapInner::empty()),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut HeapInner) -> R) -> R {
        while self
            .lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            let _ = yield_now();
        }
        // SAFETY: `lock == true` grants exclusive access.
        let res = f(unsafe { &mut *self.inner.get() });
        self.lock.store(false, Ordering::Release);
        res
    }
}

unsafe impl GlobalAlloc for UserHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.with(|h| unsafe { h.alloc_or_grow(layout) })
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        self.with(|h| unsafe { h.free_and_scrub(ptr) });
    }
}

const fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

#[global_allocator]
static USER_HEAP: UserHeap = UserHeap::empty();
