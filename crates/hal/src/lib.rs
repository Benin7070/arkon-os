#![cfg_attr(not(test), no_std)]

//! Hardware Abstraction Layer (HAL) boundary.
//!
//! Defines architecture-neutral traits and value types. Core OS crates must
//! depend only on this crate (and `core`/`alloc`), never on `arch_*` crates.

pub mod addr;
pub mod mem;
pub mod paging;
pub mod trap;

use core::fmt;
use paging::PageMapper;
use trap::FaultHandler;

/// Basic early serial/text output and input interface implemented per architecture.
pub trait EarlyConsole: fmt::Write {
    /// Initialize the underlying console hardware.
    fn init(&mut self);

    /// Write a single raw byte to the console.
    fn write_byte(&mut self, byte: u8);

    /// Non-blocking read of a single byte from the console, if available.
    fn try_read_byte(&mut self) -> Option<u8>;
}

/// Top-level platform contract implemented by each architecture crate.
pub trait Platform {
    /// Early console implementation for this platform.
    type Console: EarlyConsole;
    /// Virtual page-table mapper implementation for this platform.
    type Mapper: PageMapper;

    /// Human-readable architecture identifier (e.g. `"x86_64"`).
    fn arch_name() -> &'static str;

    /// Construct an uninitialized early console handle.
    fn console() -> Self::Console;

    /// Return a mapper bound to the currently active page-table root.
    fn active_page_mapper() -> Self::Mapper;

    /// Initialize CPU descriptors and exception/fault handlers.
    fn init_cpu(fault_handler: FaultHandler);

    /// Trigger a recoverable debug/breakpoint trap for verifying trap handling.
    fn trigger_breakpoint();

    /// Trigger a fatal invalid-instruction fault for verifying fault reporting.
    fn trigger_invalid_opcode() -> !;

    /// Hint to the CPU that we are inside a busy-wait/polling loop.
    fn cpu_relax() {
        core::hint::spin_loop();
    }

    /// Halt the current CPU permanently.
    fn halt_forever() -> !;
}
