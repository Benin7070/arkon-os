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

/// Write a 16-bit word to an x86 I/O port.
///
/// # Safety
/// Caller must ensure `port` is a valid I/O port for the current privilege level.
#[inline]
pub unsafe fn outw(port: u16, val: u16) {
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
    }
}

/// Write a 32-bit dword to an x86 I/O port.
///
/// # Safety
/// Caller must ensure `port` is a valid I/O port for the current privilege level.
#[inline]
pub unsafe fn outl(port: u16, val: u32) {
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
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

/// Read a 16-bit word from an x86 I/O port.
///
/// # Safety
/// Caller must ensure `port` is a valid I/O port for the current privilege level.
#[inline]
pub unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    unsafe {
        asm!("in ax, dx", out("ax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Read a 32-bit dword from an x86 I/O port.
///
/// # Safety
/// Caller must ensure `port` is a valid I/O port for the current privilege level.
#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    let val: u32;
    unsafe {
        asm!("in eax, dx", out("eax") val, in("dx") port, options(nomem, nostack, preserves_flags));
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

/// Read a Model-Specific Register (`MSR`).
///
/// # Safety
/// Caller must ensure `msr` is a valid architectural MSR on this CPU.
#[inline]
pub unsafe fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
    ((high as u64) << 32) | (low as u64)
}

/// Write a Model-Specific Register (`MSR`).
///
/// # Safety
/// Caller must ensure `msr` and `val` are valid for the current CPU state.
#[inline]
pub unsafe fn write_msr(msr: u32, val: u64) {
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") val as u32,
            in("edx") (val >> 32) as u32,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Read the `CR3` top-level page-table physical address register.
#[inline]
pub fn read_cr3() -> u64 {
    let val: u64;
    unsafe {
        asm!("mov {val}, cr3", val = out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Load a new physical PML4 root address into `CR3` (flushing non-global TLB entries).
///
/// # Safety
/// `cr3` must point to a valid 4-level page-table root mapping active kernel code/data.
#[inline]
pub unsafe fn write_cr3(cr3: u64) {
    unsafe {
        asm!("mov cr3, {val}", val = in(reg) cr3, options(nostack, preserves_flags));
    }
}

/// Invalidate the TLB entry for virtual address `virt`.
#[inline]
pub fn invlpg(virt: u64) {
    unsafe {
        asm!("invlpg [{virt}]", virt = in(reg) virt, options(nostack, preserves_flags));
    }
}

/// Ensure `IA32_EFER.NXE` (bit 11) is set so `NO_EXECUTE` page-table bits are valid.
pub fn ensure_nxe_enabled() {
    const IA32_EFER: u32 = 0xC000_0080;
    const NXE_BIT: u64 = 1 << 11;
    unsafe {
        let efer = read_msr(IA32_EFER);
        if (efer & NXE_BIT) == 0 {
            write_msr(IA32_EFER, efer | NXE_BIT);
        }
    }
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

/// Enable maskable hardware interrupts (`sti`).
#[inline]
pub fn enable_interrupts() {
    unsafe {
        asm!("sti", options(nomem, nostack));
    }
}

/// Disable maskable hardware interrupts (`cli`).
#[inline]
pub fn disable_interrupts() {
    unsafe {
        asm!("cli", options(nomem, nostack));
    }
}

/// Return `true` if `RFLAGS.IF` is currently set.
#[inline]
pub fn interrupts_enabled() -> bool {
    let rflags: u64;
    unsafe {
        asm!("pushfq; pop {rflags}", rflags = out(reg) rflags, options(nomem, preserves_flags));
    }
    (rflags & (1 << 9)) != 0
}

/// Trigger a cooperative yield software interrupt (`int 0x80`).
#[inline]
pub fn yield_now() {
    unsafe {
        asm!("int 0x80", options(nomem, nostack));
    }
}

/// Wait efficiently for the next interrupt (`hlt`).
#[inline]
pub fn wait_for_interrupt() {
    unsafe {
        asm!("hlt", options(nomem, nostack, preserves_flags));
    }
}

/// Attempt ACPI/QEMU poweroff (`q35`, `i440fx`, `bochs`), falling back to `halt_forever`.
pub fn shutdown() -> ! {
    disable_interrupts();
    unsafe {
        // QEMU Q35 (ICH9 PM1a_CNT)
        outw(0x604, 0x2000);
        // QEMU i440fx (PIIX4 PM1a_CNT)
        outw(0xB004, 0x2000);
        // Bochs / legacy QEMU ACPI shutdown
        outw(0x4004, 0x3400);
    }
    halt_forever()
}

/// Disable interrupts and halt the CPU indefinitely.
pub fn halt_forever() -> ! {
    loop {
        unsafe {
            asm!("cli; hlt", options(nomem, nostack, preserves_flags));
        }
    }
}
