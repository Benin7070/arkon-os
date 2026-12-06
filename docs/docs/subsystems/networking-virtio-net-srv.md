---
title: VirtIO-Net, Core Net Stack & Ring 3 net_srv
sidebar_position: 8
description: Legacy VirtIO-Net PCI driver, zero-allocation ARP/IPv4/ICMP/UDP/DNS stack, and capability-gated Ring 3 net_srv service.
tags: [networking, virtio-net, arp, ipv4, icmp, udp, dns, net_srv]
---

# VirtIO-Net, Core Net Stack & Ring 3 `net_srv`

## Overview & Motivation

Phase 12 introduces hardware networking using **Model C (Kernel Mechanism, Ring 3 Policy)** so packet parsing, routing, ARP state, and socket buffers never run with kernel privileges:

- **Privacy & Isolation:** Raw NIC access requires `Cap::NetIo` (`NetInfo (23)`, `NetSend (24)`, `NetRecv (25)`), granted exclusively to `user/services/net_srv` by `init`. Unprivileged apps receive only an attenuated IPC capability and `Cap::Net`, and all TX/RX DMA buffers, UDP receive packets, and temporary scratch frames are zero-scrubbed after use.
- **Zero-Allocation Protocol Core (`crates/core/net`):** Bounded fixed arrays (`ARP_CACHE_SIZE = 8`, `MAX_NET_SOCKETS = 8`, `SOCKET_QUEUE_CAP = 4`, `UDP_MAX_PAYLOAD = 512`) process `Ethernet II`, `ARP` (including pending-TX queuing until ARP reply resolves), `IPv4`, `ICMP` Echo, `UDP`, and `DNS` `TYPE A` lookups (with `0xC0` pointer decompression) cleanly in `#![no_std]`.
- **IRQ-Driven RX Wakeup:** `kernel/src/drivers/net.rs` binds the `virtio-net-pci` (`0x1AF4:0x1000`) IOAPIC line to `virtio_net_irq_handler`, waking blocked `NetRecv` waiters via `WaitReason::Io` + SMP `wake_thread_and_nudge` without spin polling.

## Network Data Plane & Capability Flow

```mermaid
flowchart LR
    Client["Unprivileged App / ash / nettest (Cap::Net)"] <-->|"4 KiB Shm + IpcSend/Recv"| NetSrv["Ring 3 net_srv (crates/core/net, Cap::NetIo)"]
    NetSrv <-->|"SYS_NET_INFO / SEND / RECV"| KernelNet["kernel/src/drivers/net.rs"]
    KernelNet <-->|"HAL PortIo + PhysMemory"| Driver["crates/drivers/virtio_net (0x1AF4:0x1000)"]
    Driver <-->|"Queue 0 RX (IRQ) / Queue 1 TX"| NIC["QEMU SLIRP (10.0.2.15/24 -> 10.0.2.2)"]
```

## Key Components & Invariants

- **HAL Network Traits & IPC Protocol (`crates/hal/src/{net.rs,net_ipc.rs}`):**
  - `NetworkDevice` trait abstracts `mac_address`, `is_link_up`, `transmit_frame`, and `receive_frame` over `MAX_ETH_FRAME = 1536`, decoupled from PCI or x86 I/O ports.
  - `Cap::NetIo (1 << 7)` gates raw kernel NIC syscalls; `Cap::Net (1 << 8)` represents client network service access.
  - `net_ipc.rs` defines `NetStackInfo` and fixed-size `IpcMessage` encoders/decoders (`NET_TAG_ATTACH_SHM`, `DETACH`, `INFO`, `PING`, `DNS`, `UDP_BIND`, `UDP_SEND`, `UDP_RECV`, `UDP_CLOSE`, `SHUTDOWN`) paired with one `4096 B` `Shm` page per client domain.
- **VirtIO-Net Legacy Driver (`crates/drivers/virtio_net/src/{lib.rs,regs.rs}`):**
  - Configures RX virtqueue `0` (`RX_SLOT_COUNT = 4` x `2048 B` slots across `2` contiguous DMA pages) and TX virtqueue `1` with `10 B` legacy `virtio_net_hdr` (no `MRG_RXBUF`).
  - Scrubs `tx_buf_frame` on every transmit completion and clears RX DMA slots immediately after copying frames into caller buffers.
- **Ring 3 Network Service (`user/services/net_srv/src/{main.rs,handlers.rs}`):**
  - Holds `NetState` (`NetStack::empty()` initialized in-place via `.configure()`) in zero-initialized `.bss` so stack usage stays well inside the `16 KiB` user stack.
  - Enforces per-domain socket ownership on every UDP send/recv/close and calls `stack.revoke_domain(dom)` + `shm_unmap` cleanly on client detach.
- **Interactive Shell & Verification (`user/apps/nettest`, `user/apps/ash/src/net_cmds.rs`, `tests/tests/net_tests.rs`):**
  - `nettest` confirms raw `net_info()` fails for unprivileged domains (`raw_denied=true`), queries `NetStackInfo`, pings gateway `10.0.2.2`, and exercises UDP bind/sendto/close.
  - `ash` exposes `netstat`, `ping <ip|host>`, `dns <hostname>`, and `udp <ip> <port> <message>` over inherited `HandleId(1)` (`net_ep`) alongside `HandleId(0)` (`fs_ep`).
