//! Architecture-neutral CPU exception and trap diagnostics.

/// Normalized CPU fault/trap context reported by architecture exception stubs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultInfo {
    /// Architecture exception or interrupt vector number.
    pub vector: u8,
    /// Short human-readable exception name (e.g. `"#PF Page Fault"`).
    pub name: &'static str,
    /// Whether execution can safely resume after this trap (e.g. breakpoint).
    pub recoverable: bool,
    /// Whether the fault originated in user privilege mode (Ring 3 / EL0).
    pub from_user: bool,
    /// Instruction pointer at the time of the fault.
    pub instruction_ptr: u64,
    /// Stack pointer at the time of the fault.
    pub stack_ptr: u64,
    /// Hardware error code, if provided by the CPU for this vector.
    pub error_code: Option<u64>,
    /// Faulting memory address (e.g. `CR2` for x86_64 `#PF`), if applicable.
    pub fault_addr: Option<u64>,
    /// CPU status flags (`RFLAGS` on x86_64, `SPSR_EL1` on aarch64).
    pub flags: u64,
}

/// Callback invoked when the CPU raises an exception or trap.
///
/// If `from_user` is true and `!recoverable`, the handler may terminate the
/// offending user thread and return the next thread's stack pointer (or `None`
/// to halt).
pub type FaultHandler = fn(&FaultInfo, usize) -> Option<usize>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_info_preserves_fields() {
        let info = FaultInfo {
            vector: 14,
            name: "#PF Page Fault",
            recoverable: false,
            from_user: true,
            instruction_ptr: 0x0000_0000_0040_1234,
            stack_ptr: 0x0000_0000_0080_1000,
            error_code: Some(0x2),
            fault_addr: Some(0xdead_beef),
            flags: 0x202,
        };
        assert_eq!(info.vector, 14);
        assert!(!info.recoverable);
        assert!(info.from_user);
        assert_eq!(info.error_code, Some(0x2));
        assert_eq!(info.fault_addr, Some(0xdead_beef));
    }
}
