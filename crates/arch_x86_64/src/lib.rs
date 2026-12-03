#![no_std]

//! `x86_64` implementation of the [`hal`] platform contract.

pub mod cpu;
pub mod gdt;
pub mod idt;
pub mod serial;

use hal::Platform;
use hal::trap::FaultHandler;
use serial::Com1;

/// `x86_64` PC platform backed by COM1 serial output.
pub struct X86_64;

impl Platform for X86_64 {
    type Console = Com1;

    fn arch_name() -> &'static str {
        "x86_64"
    }

    fn console() -> Self::Console {
        Com1::new()
    }

    fn init_cpu(fault_handler: FaultHandler) {
        gdt::init();
        idt::init(fault_handler);
    }

    fn trigger_breakpoint() {
        cpu::breakpoint();
    }

    fn trigger_invalid_opcode() -> ! {
        cpu::invalid_opcode()
    }

    fn halt_forever() -> ! {
        cpu::halt_forever()
    }
}
