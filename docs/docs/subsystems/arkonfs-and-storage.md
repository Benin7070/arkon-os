---
title: ArkonFS Persistent Storage & Model C Stack
sidebar_position: 5
description: Zero-allocation persistent extent filesystem, scrub-on-unlink privacy, Ring 3 fs_srv, and Model C Shm I/O.
tags: [storage, arkonfs, vfs, shm, ring3]
---

# ArkonFS Persistent Storage & Model C Stack

## Overview & Motivation

`arkon-os` keeps filesystem parsing and directory/extent logic **out of Ring 0** in a dedicated Ring 3 service (`user/services/fs_srv`) using `crates/core/fs`. Normal applications have zero raw disk capability (`Cap::BlockIo` denied) and exchange bulk payloads with `fs_srv` over shared-memory (`Shm`) capability channels.

- **Privacy & Integrity:** `unlink` and `truncate` zero-scrub freed disk sectors on media before clearing bitmap bits and directory slots, preventing deleted file recovery from raw VirtIO sectors. Superblock headers (`ARKONFS1`) are checksummed with FNV-1a.
- **Model C Storage Architecture:** Instead of inserting an extra Ring 3 `blk_srv` process (which doubles IPC context switches without IOMMU isolation on single-disk QEMU), clients talk over 4 KiB `Shm` sessions to `fs_srv`, and `fs_srv` issues batched multi-sector `BlockRead`/`BlockWrite` calls (`up to 8 sectors = 4 KiB`) directly to the kernel's IRQ-driven `VirtioBlk` driver.

## Model C End-to-End Flow

```mermaid
flowchart LR
    Client["Ring 3 Client (ash / fstest)"] <-->|"4 KiB Shm + IpcSend/Recv (no Cap::BlockIo)"| FsSrv["Ring 3 fs_srv (ArkonFs + Vfs)"]
    FsSrv <-->|"SYS_BLOCK_READ/WRITE (up to 4 KiB, Cap::BlockIo)"| Blk["Ring 0 VirtioBlk (4 KiB data_frame + IOAPIC IRQ)"]
```

## On-Disk Format & VFS Design (`crates/core/fs`)

1. **Superblock & Directory (`crates/core/fs/src/arkfs.rs`):**
   - LBA `0`: Superblock (`MAGIC = "ARKONFS1"`, `VERSION = 1`, sector count, checksum).
   - LBAs `1..=4`: `4` directory sectors holding `MAX_FILES = 32` entries (`64 B` per `DirEntry`, `MAX_FILENAME = 32`).
   - LBA `5+`: Free-space bitmap (`crates/core/fs/src/bitmap.rs`).
2. **Contiguous Extents (`crates/core/fs/src/extent.rs`):**
   - Files occupy contiguous sector runs extended in place when adjacent sectors are free, or relocated automatically into a larger contiguous run (zero-scrubbing old sectors afterward).
   - Unaligned spans, sparse gaps, `read_sectors`/`write_sectors` multi-sector runs, and trailing partial sectors execute without heap allocation.
3. **Per-Domain VFS (`crates/core/fs/src/vfs.rs`):**
   - `MAX_FDS_PER_DOMAIN = 8` open descriptors isolated per client `DomainId` (`IpcMessage.sender_domain`), supporting `open` (`CREATE`, `READ`, `WRITE`, `TRUNC`), `read`, `write`, `seek` (`SET`, `CUR`, `END`), `stat`, `unlink`, and `list`.
   - `normalize_path` rejects `.`, `..`, nested slashes, and invalid characters.

## Verification

- External host suite (`cargo xtask check` -> `tests/tests/fs_tests.rs`, 3 tests): verifies isolated VFS descriptors, `seek`/`stat`, unaligned/sparse/relocation I/O, multi-boot remount persistence, and scrub-on-unlink.
- Live dual-core two-boot QEMU verification: Boot 1 formats disk, passes `fstest` (6000 B multi-round `Shm` writes, patch, `seek`, `stat`, `unlink`), and writes `smp_note.txt` via `ash`; Boot 2 remounts persisted disk cleanly (`files=2`), verifies data, and unlinks cleanly.
