---
title: ELF64 Loader, Initrd & Userspace SDK
sidebar_position: 1
description: Zero-allocation W^X ELF64 validator, USTAR boot initrd archive, UserHeap alloc, and disk/initrd process launch.
tags: [userspace, elf, initrd, wx, sdk, heap]
---

# ELF64 Loader, Initrd & Userspace SDK

## Overview & Motivation

`arkon-os` compiles real `no_std` Rust Ring 3 binaries in a standalone [user/](file:///home/benin/Programming/test_os/user) workspace (`user/Cargo.toml`), bundles them into a USTAR `initrd.tar` archive loaded by Limine, and validates every binary cleanly in Ring 0 with `crates/core/elf`.

- **Strict `W^X` Image Validation (`crates/core/elf/src/lib.rs`):**
  - Verifies ELF64 header magic, little-endian `ET_EXEC`, machine architecture (`X86_64` / `Aarch64`), canonical lower-half bounds (`>= 0x1000` and `< 0x0000_8000_0000_0000`), non-overlapping `PT_LOAD` 4 KiB pages, executable `e_entry`, and rejects any `PF_W | PF_X` segment.
- **Disk & Initrd Launching Without Ring 0 FS Coupling:**
  - `SpawnArgs` accepts either an `initrd` name (`elf_len == 0`) or a user-space ELF64 buffer `(elf_ptr, elf_len <= 512 KiB)` read by `ash` over `fs_srv` (`Shm`) into `UserHeap`. Kernel validates the buffer with `Elf64Image::parse` (`W^X`), zeroes the temporary copy, and maps isolated lower-half pages without pulling `ArkonFS` into Ring 0.
- **Process Arguments (`argv`) & Real Exit Status (`WaitDomain`):**
  - `kernel/src/runtime/domains.rs` places validated command-line bytes (`<= SPAWN_MAX_ARGS = 256`) at the 16-byte-aligned top of the child's stack frame and passes `(args_ptr, args_len)` header pointer via `rdi` into `entry!`.
  - `SYS_EXIT(code)` stores the domain's exit status and `SYS_WAIT_DOMAIN(dom)` returns it cleanly after domain teardown (`UserHeap`-backed `ash` tracks `$?` status).
- **Demand-Paged `UserHeap` (`user/sdk/src/heap.rs`):**
  - Spinlocked coalescing `#[global_allocator]` growing lazily in `64 KiB` `SYS_MMAP(PROT_READ | PROT_WRITE)` chunks and zero-scrubbing blocks on `dealloc`, enabling `alloc` (`Vec`, `String`, `Box`) across Ring 3 tools.

## Verification

- `cargo xtask check`: verifies `elf::tests::{parses_valid_rx_segment, rejects_wx_kernel_addr_and_non_exec_entry}` and builds all `11` crates in `user/Cargo.toml`.
- Live dual-core QEMU `initrd` loads `9` apps (`hello`, `sysprobe`, `init`, `echo_srv`, `echo_cli`, `fs_srv`, `fstest`, `ash`, `text`); `ash` tests `UserHeap` (`heaptest`), writes an `ELF64` binary (`/disk/diskprog`, `175 B`), runs it across boots (`exit=7`), and verifies exit status propagation (`text exit 42` -> `status` `42`).
