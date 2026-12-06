---
title: Syscall ABI, Capability IPC & Ring 3 Services
sidebar_position: 2
description: Architecture-neutral system call interface, shared-memory IPC pipes, ArkonFS service, and interactive ash shell.
tags: [userspace, syscalls, ipc, shm, arkonfs, ash]
---

# Syscall ABI, Capability IPC & Ring 3 Services

## Overview & Motivation

`arkon-os` minimizes kernel privilege by pushing filesystem (`user/services/fs_srv`) and network protocol (`user/services/net_srv`) logic into Ring 3 while enforcing capability-based access control, memory quotas, and `W^X` mappings in kernel space (`kernel/src/syscall.rs`, `kernel/src/sys_io.rs`).

## System Call Surface (`crates/hal/src/syscall.rs`)

User applications invoke the kernel via `SyscallNumber` (`1..=25`), shared cleanly between `crates/hal`, `kernel/`, and `user/sdk`:

| Category | Syscalls |
| :--- | :--- |
| **Console & Lifecycle** | `Write (1)`, `Yield (2)`, `SleepMs (3)`, `Exit (4)`, `GetTid (5)`, `Spawn (11)`, `GetDom (12)`, `WaitDomain (13)`, `ReadConsole (17)` |
| **Capability IPC** | `IpcSend (6)`, `IpcRecv (7)`, `IpcCreate (8)`, `IpcClose (9)`, `IpcGrant (10)` |
| **Block Device (`Cap::BlockIo`)** | `BlockInfo (14)`, `BlockRead (15)`, `BlockWrite (16)` |
| **Virtual & Shared Memory (`W^X`)** | `Mmap (18)`, `Munmap (19)`, `ShmCreate (20)`, `ShmMap (21)`, `ShmUnmap (22)` |
| **Network Device (`Cap::NetIo`)** | `NetInfo (23)`, `NetSend (24)`, `NetRecv (25)` |

## Userspace Architecture & Pipelines

```mermaid
flowchart LR
    Ash["ash Interactive Shell (LineEditor + History)"] -->|"pipe-out / pipe-in IPC (SpawnArgs)"| Stages["Left | Right Ring 3 Stages (text)"]
    Ash <-->|"HandleId(0): 4 KiB Shm + IPC"| FsSrv["Ring 3 fs_srv (ArkonFs + Vfs)"]
    Ash <-->|"HandleId(1): 4 KiB Shm + IPC"| NetSrv["Ring 3 net_srv (crates/core/net)"]
    FsSrv <-->|"SYS_BLOCK_READ/WRITE (Cap::BlockIo)"| KernelBlk["Kernel IOAPIC VirtIO-Blk"]
    NetSrv <-->|"SYS_NET_SEND/RECV (Cap::NetIo)"| KernelNet["Kernel IOAPIC VirtIO-Net"]
```

- **Capability Attenuation & Multi-Handle Spawn:** `SpawnArgs` atomically grants up to `2` caller IPC handles (`HandleId(0)`, `HandleId(1)`) with explicit rights masks, enabling `ash` to wire attenuated `fs_srv` access or `SEND`/`RECV` IPC byte-stream pipes (`user/sdk/src/pipe.rs`) cleanly between child domains.
- **Shared Memory & Scrubbing:** `Mmap` and `ShmCreate` allocate zeroed frames, reject `PROT_WRITE | PROT_EXEC`, release SHM frames only once both handle references and active mappings reach zero, and trigger cross-CPU TLB shootdowns + zero-scrubbing on `Munmap` / `ShmUnmap`.
- **Interactive Shell & Services (`user/`):**
  - `user/services/fs_srv`: Mounts or formats `ArkonFS` (`crates/core/fs`), scrubs sectors on unlink, and serves VFS operations over capability IPC + SHM.
  - `user/services/net_srv`: Runs `crates/core/net` (`ARP`/`IPv4`/`ICMP`/`UDP`/`DNS`) over `Cap::NetIo` raw frame syscalls and serves isolated per-domain client sessions (`NetClient`).
  - `user/apps/ash`: `LineEditor` (`Left`/`Right`/`Home`/`End`/`Backspace`/`Delete`, `16`-entry `Up`/`Down` history, `Ctrl+L` screen clear), `mkbin` / `run /disk/<prog>` ELF execution, `heaptest`, `mmaptest`, `netstat`, `ping`, `dns`, `udp`, `status` (`$?`), and `left | right` IPC pipelines (`user/apps/text`).
