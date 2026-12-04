---
title: SMP, APIC/IOAPIC & Interrupt-Driven Drivers
sidebar_position: 6
description: Multi-core x86_64 bring-up, SMP O(1) scheduling invariants, and IRQ-driven VirtIO block I/O.
tags: [smp, apic, ioapic, scheduler, virtio-blk]
---

# SMP, APIC/IOAPIC & Interrupt-Driven Drivers

## Overview & Motivation

Starting in Phase 10, `arkon-os` runs symmetrically across multiple cores (`MAX_CPUS = 8`, live-tested with QEMU `-smp 2`) using Local APIC timers, IOAPIC external interrupts, and cross-CPU IPIs, replacing legacy 8259 PIC polling and VirtIO busy-wait spins.

- **Privacy & Stability:** Each CPU core owns an isolated `GdtTable`, `Tss`, `16 KiB` Double-Fault `IstStack`, and `CpuLocal` (`IA32_KERNEL_GS_BASE`) scratch state. Cross-core TLB shootdowns invalidate unmapped user pages immediately on exit, reap, and `munmap` / `shm_unmap`.
- **Memory Efficiency:** ACPI MADT table parsing copies bytes via a single temporary scratch mapping (`ACPI_SCRATCH_VIRT`) with zero heap allocations, and `VirtioBlk` scrubs DMA buffers on completion (`scrub_dma`).
- **SMP Stack Safety:** Deferred scheduler re-enqueue and in-flight `switching_out[cpu]` guards ensure a newly woken thread can never be scheduled onto a second CPU while the outgoing CPU is still executing on its kernel stack.

## Architecture & Interrupt Path

```mermaid
flowchart LR
    VirtIO["VirtIO-Blk PCI Device (GSI 19)"] -->|"PCI INTx"| IOAPIC["IOAPIC Redir (Vec 48..71)"]
    IOAPIC -->|"Vector IRQ"| Stubs["x86_64 IDT + LAPIC EOI"]
    Stubs -->|"virtio_blk_irq_handler"| BlkWaiter["kernel/src/drivers.rs"]
    BlkWaiter -->|"wake_thread(WaitReason::Io)"| Sched["O(1) SMP Scheduler"]
    Sched -->|"Reschedule IPI (0xF0)"| AP["Idle Core (AP)"]
```

## Key Subsystems & Mechanisms

### 1. Per-CPU Interrupts, ACPI & APIC Bring-Up
- **ACPI Parsing (`crates/arch/x86_64/src/acpi.rs`):** Reads `RSDP`/`RSDT`/`XSDT` and parses the `MADT` (`APIC` signature) for LAPIC base address and IOAPIC descriptors. Because Limine may not keep `acpi-reclaimable` frames mapped in the HHDM, `copy_phys_bytes` falls back to temporarily mapping physical pages at `ACPI_SCRATCH_VIRT`.
- **LAPIC & IOAPIC (`crates/arch/x86_64/src/apic.rs`, `ioapic.rs`):** Maps LAPIC and IOAPIC MMIO uncached, calibrates the LAPIC periodic timer to `100 Hz` against PIT Channel 2, disables legacy 8259 PIC (`pic::disable`), routes PCI level-low and ISA GSIs to vectors `48..71`, and provides reschedule (`0xF0`) and TLB shootdown (`0xF1`) IPIs.
- **SMP Bring-Up (`kernel/src/smp.rs`):** Uses Limine `RsdpRequest` and `MpRequest` to initialize BSP interrupts before `drivers::init`, then switches secondary cores (`ap_entry`) to the shared kernel CR3 root, initializes per-CPU GDT/TSS/IST1/LAPIC/idle context, and releases cores synchronously.

### 2. SMP-Safe `O(1)` Priority Scheduler (`crates/core/sched`)
Split cleanly into `scheduler/mod.rs` and `scheduler/maintenance.rs`:
- Tracks `current[MAX_CPUS]`, `idle_ready[MAX_CPUS]`, `pending_ready[MAX_CPUS]`, and `switching_out[MAX_CPUS]`.
- `schedule_from_trap_on(..., defer_requeue = true)` keeps an outgoing `Ready` thread off `ready_mask` until `finish_switch_on(cpu_id)` runs via `post_switch_hook` after hardware `RSP` switches to the incoming thread.
- `wake_thread` checks `current` (unblocks in-place if the thread has not yielded yet) and `switching_out` (places into `pending_ready[cpu]` if still mid-switch) so a second CPU cannot steal an active stack, and `take_exited` similarly skips threads still in `switching_out`.

### 3. Interrupt-Driven `VirtioBlk` (`crates/drivers/virtio_blk`, `kernel/src/drivers.rs`)
- PCI enumeration (`crates/drivers/pci`) records `irq_line`/`irq_pin` and clears the PCI command INTx Disable bit (`!(1 << 10)`).
- `VirtioBlk` exposes `REG_ISR_STATUS` (`0x13`), `ack_interrupt`, `is_request_done`, `submit_batch`, `finish_batch`, and `scrub_dma`.
- Block I/O requests serialize on `BLK_BUSY`, block the caller via `WaitReason::Io`, and wake from `virtio_blk_irq_handler` upon IOAPIC GSI completion (`gsi=19` on QEMU `q35`).

## Verification

- `cargo xtask check`: **22** workspace unit tests passed, **12** `arkon-tests` external tests passed (including `smp_runs_concurrent_threads_across_cpus_and_defers_requeue`), cross-arch `x86_64`/`aarch64` checks, kernel build, and `user/` clippy passed cleanly.
- Live dual-core (`-smp 2`) QEMU boot (`cargo xtask run`) verified `2/2 CPU core(s) online`, `blktest` with real IOAPIC interrupts (`irqs=5` on probe, `blk_irqs=67` / `82` across boot suites), concurrent execution across `cpu#0` and `cpu#1`, persistent ArkonFS reboot verification, and `active_endpoints=0 active_shm=0 heap used=0 B` on shutdown.
