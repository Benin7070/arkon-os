//! `x86_64` CPU and port I/O primitives.

use core::arch::asm;

/// Write a byte to an x86 I/O port.
///
/// # Safety
/// Caller must ensure `port` is a valid I/O port for the current privilege level.
#[inline]
pub unsafe fn outb(port: u16, val: u8) {
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
    }
}

/// Read a byte from an x86 I/O port.
///
/// # Safety
/// Caller must ensure `port` is a valid I/O port for the current privilege level.
#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    unsafe {
        asm!("in al, dx", out("al") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Read the `CR2` page-fault linear address register.
#[inline]
pub fn read_cr2() -> u64 {
    let val: u64;
    unsafe {
        asm!("mov {val}, cr2", val = out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Trigger a recoverable `#BP` (`int3`) software breakpoint trap.
#[inline]
pub fn breakpoint() {
    unsafe {
        asm!("int3", options(nomem, nostack));
    }
}

/// Trigger a `#UD` (`ud2`) invalid-opcode fault.
#[inline]
pub fn invalid_opcode() -> ! {
    unsafe {
        asm!("ud2", options(noreturn, nomem, nostack));
    }
}

/// Disable interrupts and halt the CPU indefinitely.
pub fn halt_forever() -> ! {
    loop {
        unsafe {
            asm!("cli; hlt", options(nomem, nostack, preserves_flags));
        }
    }
}
