# arkon-os

A hobby operating system written in Rust with a focus on **privacy**, **ease of use**, and **memory efficiency**.

## Workspace Structure

The workspace separates architecture-independent logic from platform code so components can be built concurrently and tested on both bare-metal targets and the host:

- `crates/hal`: Hardware Abstraction Layer traits, syscall ABI, isolation, IPC, and architecture-neutral types (`no_std`, host-testable).
- `crates/arch/<arch>`: Architecture implementations of `hal` (`x86_64` GDT/TSS, IDT, paging, SYSCALL/SYSRET, PIT/PIC, COM1 serial).
- `crates/core/mm`: Bitmap physical frame allocator (auto zero-scrub on alloc & free) and coalescing linked-list kernel heap allocator.
- `crates/core/sched`: 4-band O(1) priority scheduler, isolation domains, capabilities, and memory quotas.
- `crates/core/ipc`: Bounded, zero-allocation capability IPC endpoints and handle transfer tables.
- `crates/core/elf`: Zero-allocation `ELF64` parser and strict `W^X` validator for Ring 3 binaries.
- `crates/core/fs`: Zero-allocation persistent filesystem (`ArkonFS`) with secure scrub-on-unlink and per-domain VFS (compiled into Ring 3 `fs_srv`).
- `crates/drivers/{pci,fb_console,virtio_blk}`: Hardware drivers depending only on `hal` (PCI bus enumeration, linear RGB framebuffer console, and VirtIO block storage).
- `kernel`: Thin microkernel wiring (`runtime/`, `monitor/`, `drivers`, `initrd`, `syscall.rs` + `sys_io.rs` for `BlockIo`/`Mmap`/`ConsoleRead`).
- `user/`: Standalone Ring 3 SDK (`arkon_sdk`), microkernel services (`services/fs_srv`), and ELF64 apps (`ash`, `init`, `fstest`, `hello`, `sysprobe`, `echo_srv`, `echo_cli`).
- `boot`: Limine bootloader configuration (`limine.conf`).
- `xtask`: Pure-Rust build, check, QEMU runner, and live-reload orchestrator.

## Prerequisites

- Rust `stable` toolchain (managed via `rust-toolchain.toml` with `x86_64-unknown-none`, `aarch64-unknown-none`, `rust-src`, `clippy`, `rustfmt`, and `llvm-tools`)
- `qemu-system-x86_64` and `ovmf` (`/usr/share/ovmf/OVMF.fd`)
- `git` (for `xtask` to auto-fetch `third_party/limine` on first build)

## Common Commands

```bash
# Format check, host unit tests, cross-arch clippy (x86_64 + aarch64), and kernel build
cargo xtask check

# Build kernel and stage target/esp/x86_64/
cargo xtask build

# Boot in QEMU (serial + QEMU monitor via Ctrl-A c)
cargo xtask run

# Live development loop: boot in QEMU and auto-rebuild/reboot on file changes
cargo xtask dev
```
