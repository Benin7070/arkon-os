# arkon-os

A hobby operating system written in Rust with a focus on **privacy**, **ease of use**, and **memory efficiency**.

## Workspace Structure

The workspace separates architecture-independent logic from platform code so components can be built concurrently and tested on both bare-metal targets and the host:

- `crates/hal`: Hardware Abstraction Layer traits and architecture-neutral types (`no_std`, host-testable).
- `crates/arch_x86_64`: `x86_64` implementation of `hal` (GDT/TSS, IDT exception stubs, COM1 serial, CPU primitives).
- `kernel`: Thin Limine boot wiring, memory-map/HHDM reporting, and interactive serial monitor (`arkon>`).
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
