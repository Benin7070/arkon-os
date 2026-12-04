---
title: Syscall ABI, Capability IPC & Ring 3 Services
sidebar_position: 2
description: Architecture-neutral system call interface, shared-memory IPC, ArkonFS service, and ash shell.
tags: [userspace, syscalls, ipc, shm, arkonfs]
---

# Syscall ABI, Capability IPC & Ring 3 Services

## Overview & Motivation

`arkon-os` minimizes kernel privilege by pushing filesystem logic into Ring 3 (`user/services/fs_srv`) while enforcing capability-based access control, memory quotas, and `W^X` mappings in kernel space (`kernel/src/syscall.rs`, `kernel/src/sys_io.rs`).

## System Call Surface (`crates/hal/src/syscall.rs`)

User applications invoke the kernel via `SyscallNumber` (`1..=22`), shared cleanly between `crates/hal`, `kernel/`, and `user/sdk`:

| Category | Syscalls |
| :--- | :--- |
| **Console & Lifecycle** | `Write (1)`, `Yield (2)`, `SleepMs (3)`, `Exit (4)`, `GetTid (5)`, `Spawn (11)`, `GetDom (12)`, `WaitDomain (13)`, `ReadConsole (17)` |
| **Capability IPC** | `IpcSend (6)`, `IpcRecv (7)`, `IpcCreate (8)`, `IpcClose (9)`, `IpcGrant (10)` |
| **Block Device (`Cap::BlockIo`)** | `BlockInfo (14)`, `BlockRead (15)`, `BlockWrite (16)` |
| **Virtual & Shared Memory (`W^X`)** | `Mmap (18)`, `Munmap (19)`, `ShmCreate (20)`, `ShmMap (21)`, `ShmUnmap (22)` |

## Userspace Architecture

```mermaid
flowchart LR
    App["Ring 3 Client (ash / fstest)"] -->|"IpcSend / IpcRecv + ShmMap"| IPC["Kernel Capability IPC + SHM"]
    IPC -->|"Bulk payload via zero-copy SHM"| FsSrv["Ring 3 fs_srv (ArkonFS + VFS)"]
    FsSrv -->|"BlockRead / BlockWrite (Cap::BlockIo)"| KernelBlk["Kernel IOAPIC VirtIO-Blk"]
```

- **Capability Attenuation:** `IpcGrant` transfers endpoint or shared-memory capabilities while strictly attenuating rights (never escalating). Unprivileged client domains such as `fstest` / `ash` have `Cap::BlockIo` denied directly by the kernel and must access storage through `fs_srv`.
- **Shared Memory & Scrubbing:** `Mmap` and `ShmCreate` allocate zeroed frames, reject `PROT_WRITE | PROT_EXEC`, release SHM frames only once both handle references and active mappings reach zero, and trigger cross-CPU TLB shootdowns + zero-scrubbing on `Munmap` / `ShmUnmap`.
- **Userspace Ecosystem (`user/`):**
  - `user/services/fs_srv`: Mounts or formats `ArkonFS` (`crates/core/fs`), scrubs sectors on unlink, and serves VFS operations over capability IPC + SHM.
  - `user/apps/init`: Orchestrates Ring 3 smoke tests (`echo_srv`, `echo_cli`, `fstest`) and launches the interactive Ring 3 `ash` shell (`ls`, `cat`, `write`, `rm`, `run <app>`, `exit`).
