---
title: Hardware Drivers (PCI, Framebuffer, VirtIO-Blk)
sidebar_position: 4
description: Architecture-neutral driver crates using HAL port, PCI config, and block DMA abstractions.
tags: [drivers, pci, framebuffer, virtio-blk]
---

# Hardware Drivers (PCI, Framebuffer, VirtIO-Blk)

## Overview & Motivation

Every driver crate under `crates/drivers/*` depends exclusively on `crates/hal` (`core` only, zero inline `asm!`), allowing drivers to compile for both `x86_64` and `aarch64` and run host unit tests against mock hardware implementations.

## Driver Architecture

```mermaid
flowchart LR
    Arch["crates/arch/x86_64 (X86PortIo, X86PciConfigIo)"] --> HAL["crates/hal Traits (PortIo, PciConfigIo, BlockDevice)"]
    PCI["crates/drivers/pci"] --> HAL
    FB["crates/drivers/fb_console"] --> HAL
    BLK["crates/drivers/virtio_blk"] --> HAL
    Kernel["kernel/src/{drivers.rs,runtime/mod.rs}"] --> PCI
    Kernel --> FB
    Kernel --> BLK
```

## Subsystems

### 1. PCI Bus Enumerator (`crates/drivers/pci`)
- `pci::enumerate` scans PCI buses/devices/functions over `hal::io::PciConfigIo` (backed by Mechanism #1 `0xCF8`/`0xCFC` on `x86_64`), recording `irq_line` and `irq_pin`.
- `pci::enable_bus_master_and_io` sets PCI Command Bus Master / I/O Space bits and clears INTx Disable (`!(1 << 10)`) so legacy/IOAPIC interrupts fire cleanly.

### 2. Linear RGB Framebuffer Console (`crates/drivers/fb_console`)
- Wraps Limine's `FramebufferRequest` into a zero-allocation text renderer using a compact 8×8 bitmap font scaled to `8×16` cells (`160×50` text on `1280×800x32` in QEMU).
- Combined with COM1 serial inside a single `ConsoleSink` lock (`kernel/src/runtime/mod.rs`) so `kprint!`, monitor echo, and Ring 3 `SYS_WRITE` share one lock domain without contention races.

### 3. Batched VirtIO Block Driver (`crates/drivers/virtio_blk`)
- `VirtioBlk::queue_pages_for(qsize)` dynamically sizes contiguous zeroed frames (`FrameAllocator::alloc_contiguous_frames`) for hardware virtqueue sizes (`256` entries -> `3` pages on QEMU `q35`).
- Supports both synchronous fallback and split IRQ execution (`submit_batch`, `ack_interrupt`, `is_request_done`, `finish_batch`) using a dedicated 4 KiB DMA `data_frame` (`MAX_DMA_SECTORS = 8`, up to 4 KiB per transaction).
- **Scrubbing & Safety:** `scrub_dma` zero-clears the bounce page after I/O, and `kernel/src/drivers.rs::run_blktest` saves and restores the last disk sector (`sectors - 1`) so self-testing never corrupts `ArkonFS`.

## Verification

- Host tests (`cargo xtask check`): `pci::tests::enumerates_and_enables_virtio_pci_device`, `fb_console::tests::renders_characters_scrolls_and_clears_buffer`, and `tests/tests/virtio_blk_tests.rs` (`batched_rw_uses_single_notify_and_scrubs_dma_buffer`).
- Live QEMU verification: `lspci` enumerates 7 PCI devices and `blktest` reports `sectors=1024 lba0[0]=0x41 rw_verify=true irqs=5`.
