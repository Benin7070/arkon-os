---
title: PS/2 Keyboard Input & Interactive Terminal
sidebar_position: 7
description: HAL-bounded Set-1 PS/2 keyboard IRQ driver, unified WaitReason::Io input ring, and ANSI/cursor framebuffer console.
tags: [drivers, ps2, ioapic, fb_console, terminal]
---

# PS/2 Keyboard Input & Interactive Terminal

## Overview & Motivation

Phase 11 eliminates blocking console poll loops and enables native keyboard input inside the QEMU graphical display alongside COM1 serial:

- **Privacy & Hardware Isolation:** `crates/drivers/ps2` depends strictly on `crates/hal::io::PortIo` (zero inline `asm!`) and zeroes copied keystroke buffers (`kbuf`) inside `sys_read_console` before returning to Ring 3.
- **Zero Busy Polling:** Replaced the `sleep_ticks(1)` poll loop in `sys_read_console` with an interrupt-driven `128 B` `INPUT` ring buffer waking blocked readers via `WaitReason::Io` + SMP `wake_thread_and_nudge`.
- **Unified Graphical Terminal:** `crates/drivers/fb_console` draws a visible 2 px underline software cursor and handles ANSI CSI editing/screen sequences (`ESC[2J`, `ESC[H`, `ESC[K`, `ESC[C`, `ESC[D`), keeping COM1 serial and graphical output synchronized.

## Interrupt & Console Data Flow

```mermaid
flowchart LR
    PS2["PS/2 Keyboard (Ports 0x60/0x64)"] -->|"ISA GSI 1 (Edge-High)"| IOAPIC["IOAPIC + LAPIC"]
    COM1["COM1 UART (0x3F8)"] -->|"ISA GSI 4 (Edge-High)"| IOAPIC
    IOAPIC -->|"ps2_irq_handler / com1_irq_handler"| Input["kernel/src/runtime/input.rs (128 B Ring)"]
    Input -->|"wake_thread_and_nudge(WaitReason::Io)"| Syscall["sys_read_console -> Ring 3 ash"]
```

## Key Components & Invariants

- **PS/2 Driver (`crates/drivers/ps2/src/lib.rs`):**
  - `Ps2Keyboard` enables controller IRQ1 and Set-1 translation during init and drains up to 16 pending scancodes per IRQ without touching AUX/mouse frames (`STATUS_AUX_DATA`).
  - Decodes `Shift`, `Ctrl` (`Ctrl+A..Z`), `CapsLock`, `Backspace`, `Enter`, and extended `0xE0` keys (`Up`/`Down`/`Left`/`Right`, `Home`, `End`, `Delete`) to standard ASCII and ANSI `ESC[` sequences.
- **ISA IRQ Polarity (`crates/arch/x86_64/src/{apic.rs,lib.rs}`):**
  - Records `isa_gsi[0..16]` from ACPI MADT; `Platform::unmask_irq` routes `irq < 16` as edge-triggered active-high ISA interrupts while PCI devices (`>= 16`) remain level-triggered active-low.
- **Framebuffer Cursor & CSI (`crates/drivers/fb_console/src/lib.rs`):**
  - Tracks escape state (`Normal`, `Esc`, `Csi`), updates the underline cursor cleanly around each glyph/CSI step, and clears cleanly to background slate on `clear()`.

## Verification

- `cargo xtask check`: verifies `ps2::tests::decodes_printable_shift_caps_ctrl_and_arrows` and `fb_console::tests::renders_characters_scrolls_and_clears_buffer`.
- Live dual-core QEMU (`cargo xtask run`) injected hardware keystrokes through QEMU monitor `sendkey` while `ash` blocked on `read_console`, firing real PS/2 IRQ1 interrupts (`ps2_irqs=18`) and executing `heaptest` cleanly.
