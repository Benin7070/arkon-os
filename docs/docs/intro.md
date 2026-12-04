---
slug: /
title: Overview
sidebar_position: 1
description: Technical architecture and subsystem documentation for arkon-os.
tags: [overview, architecture]
---

# arkon-os Documentation

`arkon-os` is a hobby microkernel operating system written in **stable Rust** (`edition = "2024"`) guided by three primary goals:

- **Privacy:** Scrub freed/newly allocated memory frames and unlinked filesystem sectors by default, enforce strict `W^X` page protections, and confine user components to capability-isolated domains.
- **Memory Efficiency:** Fixed-capacity, zero-allocation structures in early kernel paths (`crates/core/mm`, `crates/core/sched`, `crates/core/ipc`, `crates/core/elf`, `crates/core/fs`).
- **Ease of Use & Portability:** Clean `crates/hal` trait boundaries between platform assembly (`crates/arch/*`), architecture-independent subsystems (`crates/core/*`), drivers (`crates/drivers/*`), kernel wiring (`kernel/`), and Ring 3 services (`user/`).

## Crate Layering

```mermaid
flowchart TB
    User["user/apps/* & user/services/fs_srv"] -->|"user/sdk + hal ABI"| HAL["crates/hal"]
    UserFs["user/services/fs_srv"] -->|"pure no_std lib"| FS["crates/core/fs"]
    Kernel["kernel/ (thin wiring)"] --> HAL
    Kernel --> Arch["crates/arch/x86_64"]
    Kernel --> Core["crates/core/{mm,sched,ipc,elf}"]
    Kernel --> Drivers["crates/drivers/{pci,fb_console,virtio_blk}"]
    Arch --> HAL
    Core --> HAL
    Drivers --> HAL
    FS --> HAL
```

## Quick Commands

```bash
# Host unit tests, integration tests, cross-arch clippy (x86_64 + aarch64), and kernel build
cargo xtask check

# Build kernel ELF, userspace initrd apps, and stage Limine UEFI image
cargo xtask build

# Boot in QEMU (2-core SMP with OVMF + VirtIO-Blk)
cargo xtask run

# Build static Docusaurus site locally (completely independent of Cargo)
npm --prefix docs run build
```

## Documentation Map

### Architecture
- **[Workspace & Architectural Boundaries](/architecture/workspace-and-boundaries):** Enforced crate layering, `W^X`, scrub-by-default privacy, and multi-ABI readiness.
- **[Boot Sequence & CPU Exception Handling](/architecture/boot-and-cpu-exceptions):** Limine v11 boot, GDT/TSS/`IST1`, 256-entry IDT, and Ring 3 fault isolation.

### Kernel Subsystems
- **[Physical Memory, 4-Level Paging & Kernel Heap](/subsystems/memory-and-virtual-address-spaces):** Bitmap `FrameAllocator`, `ActivePageMapper` (`W^X`), coalescing `LockedHeap`, and user `Mmap`/`Shm` regions.
- **[O(1) SMP Scheduler & Isolation Domains](/subsystems/scheduler-and-domains):** 4-band priority bitmask scheduler, `CapSet` + frame quotas, MLFQ aging, and SMP safety.
- **[Capability IPC & Shared Memory (Shm)](/subsystems/capability-ipc-and-shm):** Bounded endpoints, rights attenuation, `transferred_handle`, and refcounted `Shm` objects.
- **[Hardware Drivers (PCI, Framebuffer, VirtIO-Blk)](/subsystems/drivers-pci-fb-virtio):** HAL-bounded PCI enumeration, linear framebuffer console, and batched VirtIO DMA.
- **[ArkonFS Persistent Storage & Model C Stack](/subsystems/arkonfs-and-storage):** On-disk layout, scrub-on-unlink, Ring 3 `fs_srv`, and zero-copy `Shm` I/O.
- **[SMP, APIC/IOAPIC & Interrupt-Driven Drivers](/subsystems/smp-and-irq-drivers):** Multi-core bring-up, LAPIC timer, IOAPIC GSI routing, IPIs, and IRQ-driven block completions.
- **[PS/2 Keyboard Input & Interactive Terminal](/subsystems/ps2-and-interactive-terminal):** ISA IRQ1 PS/2 keyboard driver, interrupt-driven console input ring, and cursor/CSI framebuffer terminal.

### Userspace & Services
- **[ELF64 Loader, Initrd & Userspace SDK](/userspace/elf-loader-and-initrd):** `W^X` ELF64 parser, USTAR `initrd.tar`, and isolated `user/` workspace.
- **[Syscall ABI, Capability IPC & Ring 3 Services](/userspace/syscall-abi-and-services):** System calls `1..=22`, `init`, `fs_srv`, and interactive `ash` shell.
