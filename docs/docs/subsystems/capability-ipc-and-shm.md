---
title: Capability IPC & Shared Memory (Shm)
sidebar_position: 3
description: Zero-allocation capability endpoints, handle attenuation, HandleTarget polymorphism, and refcounted Shm frames.
tags: [ipc, shm, capabilities, zero-copy]
---

# Capability IPC & Shared Memory (Shm)

## Overview & Motivation

`crates/core/ipc` provides bounded, capability-scoped communication channels (`Endpoint`) and refcounted shared physical page objects (`Shm`) unified under a single per-domain handle table.

- **Zero Heap Allocation on IPC Paths:** `IpcTable` statically sizes `MAX_ENDPOINTS = 32`, `MAX_SHM_OBJECTS = 32`, `QUEUE_CAP = 8` inline `IpcMessage` slots per endpoint, and `MAX_HANDLES_PER_DOMAIN = 16`.
- **Unforgeable Capabilities & Attenuation:** User threads never pass global object IDs—only domain-local handles with explicit `EndpointRights` (`SEND | RECV | GRANT` or `READ | WRITE`). `grant_handle` applies bitmask intersection so rights can only narrow, never escalate, and `try_send` stamps the authentic `sender_domain` in kernel space.
- **Scrub & Refcount Lifecycle:** Consumed message slots and released `Shm` frames are zero-scrubbed. Shared physical frames stay alive while either `handle_refs > 0` or `map_refs > 0`, and are scrubbed + freed (`ShmDrop`) only after both reach zero.

## Lock Hierarchy & Lifecycle

```mermaid
sequenceDiagram
    participant Client as Ring 3 Client
    participant Kernel as Kernel IPC/VMM
    participant Server as fs_srv
    Client->>Kernel: ShmCreate(4096, READ|WRITE) -> handle
    Client->>Kernel: ShmMap(handle, RW) -> USER_SHM_BASE VA
    Client->>Server: IpcSend(FS_TAG_ATTACH_SHM, transferred_handle)
    Server->>Kernel: ShmMap(received_handle, RW)
    Note over Kernel: Lock order strictly: IPC -> SCHED
```

## Key Components & Invariants

- **Polymorphic Handles (`crates/core/ipc/src/endpoint.rs`, `shm.rs`):**
  - Each slot in `handles[domain][0..16]` stores `HandleTarget::Endpoint(EndpointId)` or `HandleTarget::Shm(ShmId)` paired with attenuated `EndpointRights`.
  - Messages (`IpcMessage`) carry up to `64 B` inline payload plus an optional `transferred_handle` validated on send and atomically inserted into the receiver's handle table upon delivery (or rolled back cleanly on close/revocation).
- **Race-Free Blocking (`kernel/src/runtime/ipc_rt.rs`):**
  - Acquire `IPC` -> `SCHED` strictly in order using per-CPU helpers (`current_thread_on(cpu)` and `block_current_on(cpu)`), preventing lost wakeups across SMP cores.
- **Automatic Domain Cleanup (`reap_exited_threads`):**
  - Unmaps live `Shm` mappings via `cleanup_domain_shm` before tearing down lower-half page tables (`destroy_user_address_space`), calls `ipc.revoke_domain(domain)` to wake blocked peers and drop queued capabilities, and releases underlying frames cleanly.

## Verification

- External test suite (`cargo xtask check` -> `tests/tests/ipc_tests.rs`, 5 tests): covers capability transfer, rights attenuation, forged handle rejection, bounded-queue blocking/revocation, `W^X`/RO `Shm` guards, queued-drop cleanup, and deferred `ShmDrop` refcounting.
- Live QEMU verification: `arkon> ipctest` and `exec init` (`echo_srv`/`echo_cli`, `fstest`, `ash`) confirm `active_endpoints=0 active_shm=0` after domain teardown.
