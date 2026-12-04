---
title: Physical Memory, 4-Level Paging & Kernel Heap
sidebar_position: 1
description: Zero-scrub bitmap FrameAllocator, W^X 4-level page-table mapper, coalescing LockedHeap, and user VMM/SHM regions.
tags: [memory, paging, allocator, wx, shm]
---

# Physical Memory, 4-Level Paging & Kernel Heap

## Overview & Motivation

`arkon-os` organizes memory management behind `hal::mem` and `hal::paging` traits so `crates/core/mm` remains architecture-neutral while `crates/arch/x86_64/src/paging.rs` handles 4-level CR3 hardware page tables.

- **Privacy by Default:** Every 4 KiB frame is zero-scrubbed on both allocation and deallocation (`FrameAllocator`), every freed block in `LockedHeap` is zeroed before coalescing, and freed/unmapped user `Mmap`/`Shm` frames are zeroed before returning to the allocator.
- **W^X Enforcement:** `ActivePageMapper::map_4k` rejects any mapping specifying both `WRITE` and `EXECUTE` (`MapError::WxViolation`), and sets `NO_EXECUTE` (`IA32_EFER.NXE`) whenever `EXECUTE` is omitted.
- **Minimal Metadata Footprint:** The bitmap frame allocator uses 1 bit per 4 KiB frame (`8192 B` metadata for `~204 MiB` usable RAM in QEMU), and the `256 KiB` coalescing kernel heap starts at `0xffff_ff80_0000_0000` (`64` pages) with 0 bytes of per-allocation header overhead outside free nodes.

## Memory Layout

```mermaid
flowchart TB
    UserPrivate["0x0000_0000_0000_1000 .. USER_MMAP_BASE: Private ELF64 & Guard-Paged Stack"]
    UserMmap["USER_MMAP_BASE (0x10_0000_0000) .. USER_SHM_BASE: SYS_MMAP Anonymous Pages"]
    UserShm["USER_SHM_BASE (0x20_0000_0000) .. Canonical Limit: SYS_SHM_MAP Shared Pages"]
    UpperKernel["0xffff_8000_0000_0000+: Shared HHDM, Heap (0xffff_ff80_0000_0000), APIC/IOAPIC MMIO, Kernel ELF"]
```

## Subsystems

### 1. Bitmap Physical Frame Allocator (`crates/core/mm/src/frame.rs`)
- Tracks usable physical regions from Limine while reserving physical frame `0x0` and bitmap metadata frames (`NotOwned` / `DoubleFree` checks).
- Provides `alloc_contiguous_frames` for VirtIO virtqueues (`virtio_blk`).
- Implements `hal::mem::FrameSource` so page-table walk allocations stay decoupled from `mm` inside `crates/arch/*`.

### 2. 4-Level Virtual Memory & User Isolation (`crates/arch/x86_64/src/paging.rs`)
- Supports `map_4k`, `unmap_4k`, `translate` (including `1 GiB` and `2 MiB` huge pages), and `W^X` validation on host (`MockPhysMem`) and bare metal (`HhdmPhysMemory`).
- `create_user_root_from`: Allocates **1** 4 KiB frame for a per-domain `CR3`, copies kernel upper-half entries (`PML4[256..512]`), and keeps lower-half `0..256` zeroed and private per domain.
- `destroy_user_root`: Walks `0..256` to unmap, zero-scrub, and reclaim all domain-private lower-half user frames and intermediate page tables on domain exit or fault termination.

### 3. Coalescing Kernel Heap (`crates/core/mm/src/heap.rs`)
- 16-byte-aligned address-ordered free-list allocator backing `#[global_allocator] static KERNEL_HEAP: LockedHeap`.
- Coalesces adjacent freed blocks and reports live telemetry via `arkon> stats` (`used`, `free`, `allocs`, `free_blocks`).

### 4. Dynamic User VMM (`kernel/src/runtime/vmm_user.rs`)
- Separates anonymous mappings (`USER_MMAP_BASE = 0x0000_0010_0000_0000`) from shared memory mappings (`USER_SHM_BASE = 0x0000_0020_0000_0000`) while tracking domain frame quotas (`DomainTable`).
- On `Munmap`, `ShmUnmap`, and `cleanup_domain_shm`, invalidates local TLBs (`invlpg`) and invokes `Platform::broadcast_tlb_shootdown` across online SMP cores.

## Verification

- Host unit tests (`cargo xtask check`): `mm::frame` (3 tests), `mm::heap` (2 tests), and `arch_x86_64::paging` (2 tests).
- Monitor commands `memtest`, `vmemtest`, `heaptest`, and live Ring 3 `fstest` / `ash mmaptest` verify frame scrubbing, `W^X` rejection, coalescing (`heap: used=0 B`), and user address-space isolation.
