---
title: Boot Sequence & CPU Exception Handling
sidebar_position: 2
description: Limine UEFI boot flow, HHDM setup, xtask runner, x86_64 GDT/TSS/IST1, and 256-entry IDT fault isolation.
tags: [boot, limine, cpu, exceptions, x86_64]
---

# Boot Sequence & CPU Exception Handling

## Overview & Motivation

`arkon-os` boots on UEFI `x86_64` via the **Limine v11** protocol (`limine = "0.5.0"` on stable Rust) and installs full descriptor tables and exception gates early in boot so CPU faults are captured, decoded, and isolated rather than causing silent triple-fault resets.

- **Privacy & Isolation:** Fatal Ring 3 faults (`from_user = true`) terminate only the offending user thread and reclaim its domain without crashing the kernel. Double faults (`#DF`) execute on a dedicated `16 KiB` `IST1` stack.
- **Portability:** Hardware descriptors, inline assembly (`#[unsafe(naked)]` + `naked_asm!`), port I/O, and `CR2` capture stay isolated inside `crates/arch/x86_64`, reporting architecture-neutral `hal::trap::FaultInfo` values to `kernel/`.
- **Zero-Allocation Boot:** Serial output (`EarlyConsole` on COM1 `0x3F8`) and boot region collection run in fixed buffers before the kernel heap is mapped.

## Boot & Trap Flow

```mermaid
flowchart LR
    UEFI["OVMF UEFI Firmware"] --> Limine["Limine v11 (BOOTX64.EFI)"]
    Limine -->|"HHDM, MemMap, Initrd, RSDP, MP"| Start["kernel::_start"]
    Start --> CPU["X86_64::init_cpu (GDT/TSS/IDT/NXE)"]
    CPU --> Mem["FrameAllocator -> ActivePageMapper -> LockedHeap"]
    Mem --> SMP["LAPIC / IOAPIC -> Drivers -> AP Bring-up"]
    SMP --> Monitor["arkon> Interactive Monitor"]
```

## Key Components & Interfaces

- **Limine Requests (`kernel/src/main.rs`, `kernel/src/boot_info.rs`, `boot/limine.conf`):**
  - Collects `HhdmRequest`, `ExecutableAddressRequest`, `MemoryMapRequest`, `ModuleRequest` (`initrd.tar`), `FramebufferRequest`, `RsdpRequest`, and `MpRequest`.
  - Converts Limine entries into `hal::mem::MemoryRegion` slices via `boot_info::collect_memory_regions`.
- **x86_64 Descriptors & Exceptions (`crates/arch/x86_64/src/{gdt.rs,idt/mod.rs,idt/stubs.rs,cpu.rs}`):**
  - Per-CPU 64-bit GDT segments (`0x08` kernel code, `0x10` kernel data, `0x18` user data, `0x20` user code, `0x28` 16-byte TSS descriptor) and TSS with `IST1` double-fault stack.
  - 256-entry IDT covering CPU exception vectors `0..=31`, APIC timer (`32`), masked PIC (`33..47`), IOAPIC GSIs (`48..71`), yield (`0x80`), syscall (`0x81`), and IPIs (`0xF0`, `0xF1`).
  - Recoverable traps (`#BP` `int3`) preserve registers and resume via `iretq`; unrecoverable Ring 3 faults call `terminate_faulting_user_thread`.
- **Pure-Rust Orchestration (`xtask/src/main.rs`):**
  - `cargo xtask check`: host formatting, workspace unit tests, external `arkon-tests`, cross-arch `x86_64-unknown-none` & `aarch64-unknown-none` clippy, kernel build, and `user/` workspace clippy.
  - `cargo xtask build` / `run` / `dev`: stages `target/esp/x86_64/`, packs `initrd.tar`, launches `qemu-system-x86_64` with `OVMF.fd`, and supports live rebuilds on save.

## Verification

- `cargo xtask check` verifies `arch_x86_64::idt::tests::prepares_sysv_aligned_task_trap_frame` and `hal::trap::tests::fault_info_preserves_fields`.
- Monitor commands `trap` (`#BP`), `fault` (`#UD`), and `usertest` (`#PF` from Ring 3 reading `0xffffffff80000000`) confirm recoverable trap resume and Ring 3 fault isolation.
