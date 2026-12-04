---
title: Workspace & Architectural Boundaries
sidebar_position: 1
description: Enforced crate dependency rules, privacy invariants, and multi-ABI portability in arkon-os.
tags: [architecture, hal, security]
---

# Workspace & Architectural Boundaries

## Overview & Motivation

`arkon-os` separates hardware-specific mechanisms from portable kernel policy so core memory, scheduling, IPC, ELF, and filesystem components compile and pass unit tests on both the host and bare-metal targets (`x86_64-unknown-none`, `aarch64-unknown-none`).

## Crate Organization & Allowed Dependencies

| Layer | Paths | Allowed Dependencies |
| :--- | :--- | :--- |
| **HAL** | `crates/hal` | `core` only (zero inline `asm!`, zero hardware I/O) |
| **Arch** | `crates/arch/*` | `crates/hal` only (paging hardware, `asm!`, GDT/IDT, APIC/IOAPIC) |
| **Core** | `crates/core/{mm,sched,ipc,elf,fs}` | `crates/hal` (`+ core`/`alloc`) only; never depends on `arch/*`, `drivers/*`, or `kernel/` |
| **Drivers** | `crates/drivers/{pci,fb_console,virtio_blk}` | `crates/hal` only (MMIO/port/DMA/IRQ abstractions) |
| **Kernel** | `kernel/` | Thin wiring connecting `limine`, `crates/arch/*`, `crates/core/*`, `crates/drivers/*` |
| **Userspace** | `user/sdk`, `user/services/*`, `user/apps/*` | `user/sdk` + `crates/hal` ABI types (`services/fs_srv` also imports `crates/core/fs`) |
| **Build & Tests** | `xtask/`, `tests/` | Workspace build orchestration & isolated host integration tests (`tests/` gitignored) |
| **Documentation** | `docs/`, `changelogs/` | Standalone Docusaurus site (`docs/`) and local phase changelogs (`changelogs/`, gitignored) |

## Core Invariants

1. **`W^X` Enforcement:** Kernel and Ring 3 page tables (`crates/core/elf`, `crates/arch/x86_64`, `SyscallNumber::Mmap` / `ShmMap`) reject any page mapping that sets writable and executable permissions simultaneously (`PROT_WRITE | PROT_EXEC`).
2. **Scrub-by-Default Privacy:**
   - Physical frame allocator and heap (`crates/core/mm`) zero-scrub freed frames and heap blocks.
   - VirtIO DMA buffers (`scrub_dma` in `crates/drivers/virtio_blk`) and deleted `ArkonFS` sectors (`crates/core/fs`) are scrubbed when freed or unlinked.
3. **Personality-Neutral Core:** `crates/hal` and `crates/core/*` avoid hardcoded POSIX `errno`, Linux paths, or Win32 `HANDLE`/UTF-16 assumptions so future Linux/Windows translation shims stay cleanly isolated in `user/` or adapter layers.
4. **Source Size Discipline:** Modules target `<= 350` lines per source file and split cleanly when subsystems expand.
