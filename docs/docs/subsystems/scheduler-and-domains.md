---
title: O(1) SMP Scheduler & Isolation Domains
sidebar_position: 2
description: Fixed-capacity 4-band O(1) bitmask scheduler, per-domain capabilities/quotas, MLFQ aging, and SMP safety invariants.
tags: [scheduler, smp, isolation, capabilities, security]
---

# O(1) SMP Scheduler & Isolation Domains

## Overview & Motivation

`crates/core/sched` separates **execution scheduling** (`ThreadControlBlock` in `scheduler/`) from **security ownership** (`DomainInfo` in `isolation.rs`), enforcing least privilege and predictable `O(1)` dispatch without heap allocation on timer or syscall paths.

- **Constant-Time Bitmask Scheduling:** Uses a 4-element `u64` ready bitmask (`Interactive=0`, `Normal=1`, `Background=2`, `Idle=3`) sized to `MAX_THREADS = 64` and per-band round-robin cursors (`rotate_right().trailing_zeros()`).
- **Zero Ambient Authority:** Each `DomainId` owns an explicit `CapSet`, monotonic `generation` counter, and physical frame `quota_frames`. Child spawns intersect caller capabilities (`caller_caps.intersect(requested)`), preventing privilege escalation.
- **Safe SMP Stack Hand-Off:** Deferred re-enqueue (`pending_ready[cpu]`) and `switching_out[cpu]` tracking ensure an outgoing stack is never resumed on a second core until `finish_switch_on` runs after hardware `RSP` switches.

## Thread & Domain Model

```mermaid
flowchart LR
    Dom["DomainInfo (DomainId, generation, CapSet, quota_frames, cr3)"] -->|"owns >= 1"| Th["ThreadControlBlock (ThreadId, Priority, WaitReason, saved_sp)"]
    Th -->|"Ready bitmask"| Bands["4 Priority Bands (u64 bitmask each)"]
    Bands -->|"pick next on trap/IPI"| CPUs["Online CPUs (0..MAX_CPUS)"]
```

## Key Components & Invariants

### 1. Protection Domains & Quotas (`crates/core/sched/src/isolation.rs`, `kernel/src/runtime/domains.rs`)
- `CapSet` governs explicit authorities (`ConsoleIo`, `MemAlloc`, `TaskControl`, `TelemetryRead`, `SysAdmin`, `Ipc`, `BlockIo`).
- `DomainTable` maintains up to `MAX_DOMAINS = 32` domains with fixed metadata, charging/releasing pages synchronously against `quota_frames` and invalidating stale references via monotonic `generation` counters (`release_frames_for_gen`).

### 2. Multi-Level Feedback & Blocking (`crates/core/sched/src/scheduler/{mod.rs,maintenance.rs}`)
- **Quantum Demotion & Anti-Gaming:** Threads consuming their full quantum demote one band (`Interactive -> Normal -> Background`), while voluntary `yield_now` retains remaining quantum; waking from `Blocked` restores `base_priority`.
- **Starvation Prevention:** Periodic aging scans (`AGING_SCAN_INTERVAL = 25` ticks) boost `Ready` threads starved for `>= AGING_INTERVAL_TICKS` (`100` ticks).
- **Idle & Sleep States:** `WaitReason::{Timer, Io, Ipc, Event}` removes blocked threads from ready bitmasks so per-CPU idle threads (`0..MAX_CPUS`) halt cleanly (`hlt`) with zero polling waste.
- **Shutdown:** `Platform::shutdown` (gated behind `Cap::SysAdmin`) cleanly powers off QEMU (`0x604` / `0xB004` / `0x4004`).

## Verification

- Host tests (`cargo xtask check`): `sched::isolation::tests::enforces_capabilities_and_quotas` and external integration suite `tests/tests/sched_tests.rs` (3 tests: `priority_preemption_sleep_and_idle_fallback`, `quantum_exhaustion_demotes_cpu_hog_and_aging_recovers`, `smp_runs_concurrent_threads_across_cpus_and_defers_requeue`).
- Live monitor commands `threads`, `cpus`, `isotest`, `spawn`, and `shutdown` verify quota denials, multi-core preemption, and clean reaping (`switches`, `idle_ticks`, zero leaked slots).
