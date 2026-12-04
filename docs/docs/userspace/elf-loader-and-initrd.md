---
title: ELF64 Loader, Initrd & Userspace SDK
sidebar_position: 1
description: Zero-allocation W^X ELF64 validator, USTAR boot initrd archive, and standalone user/ workspace.
tags: [userspace, elf, initrd, wx, sdk]
---

# ELF64 Loader, Initrd & Userspace SDK

## Overview & Motivation

`arkon-os` compiles real `no_std` Rust Ring 3 binaries in a standalone [user/](file:///home/benin/Programming/test_os/user) workspace (`user/Cargo.toml`), bundles them into a USTAR `initrd.tar` module loaded by Limine, and validates/maps them in Ring 0 via a zero-allocation `W^X` ELF64 loader (`crates/core/elf`).

- **Strict `W^X` Image Validation (`crates/core/elf/src/lib.rs`):**
  - Verifies ELF64 header magic, little-endian `ET_EXEC`, target architecture (`X86_64` / `Aarch64`), canonical lower-half bounds (`>= 0x1000` and `< 0x0000_8000_0000_0000`), non-overlapping `PT_LOAD` 4 KiB pages, executable `e_entry`, and rejects any `PF_W | PF_X` segment.
  - Zeroed physical frames back `.bss` and partial segments automatically so stale kernel data never enters Ring 3.
- **Isolated `user/` Workspace (`user/sdk`, `user/apps/*`, `user/services/*`):**
  - Builds static small-code-model binaries (`-C code-model=small -C relocation-model=static` with `user/sdk/linker/x86_64.ld`), preventing `user/apps/*` from ever importing `crates/core/*`, `arch/*`, `drivers/*`, or `kernel/`.
  - User applications link `arkon_sdk` (`user/sdk/src/{lib.rs,fs_client.rs}`), exposing ergonomic syscall wrappers, `FsClient`, `entry!` trampoline, and panic/exit handling.
- **Lock-Free Boot Initrd (`xtask/src/initrd.rs`, `kernel/src/initrd.rs`):**
  - `xtask` packs compiled Ring 3 binaries into `target/esp/<arch>/boot/initrd.tar` via pure-Rust USTAR headers.
  - `kernel` publishes the immutable Limine module slice once at boot (`AtomicUsize` base/len) so both monitor `exec <app>` and Ring 3 `SYS_SPAWN` load binaries via `runtime::spawn_elf_app` without heap allocation.

## Verification

- `cargo xtask check`: verifies `elf::tests::{parses_valid_rx_segment, rejects_wx_kernel_addr_and_non_exec_entry}` and runs `clippy` across all crates in `user/Cargo.toml`.
- Live QEMU `initrd` loads 8 binaries (`252416 B` across `hello`, `sysprobe`, `init`, `echo_srv`, `echo_cli`, `fs_srv`, `fstest`, `ash`), executing both direct `hello` tests and orchestrated multi-domain `exec init` flows.
