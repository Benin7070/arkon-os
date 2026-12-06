//! Capability-based protection domains and resource quotas.

/// Individual privileges checked at kernel subsystem boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Cap {
    /// Read/write output to the system console.
    ConsoleIo = 1 << 0,
    /// Allocate physical memory frames or heap objects within domain quota.
    MemAlloc = 1 << 1,
    /// Spawn or manage tasks within the system.
    TaskControl = 1 << 2,
    /// Read system-wide telemetry (memory map, task table, uptime).
    TelemetryRead = 1 << 3,
    /// Perform privileged system-wide actions (trigger faults, halt/reboot).
    SysAdmin = 1 << 4,
    /// Send/receive capability-scoped IPC messages.
    Ipc = 1 << 5,
    /// Perform raw 512-byte sector I/O on attached block devices (reserved for storage servers).
    BlockIo = 1 << 6,
    /// Perform raw Ethernet frame TX/RX on attached network devices (reserved for net servers).
    NetIo = 1 << 7,
    /// Access capability-gated network sockets through `net_srv`.
    Net = 1 << 8,
}

/// Bitmask of capabilities granted to an isolation domain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct CapSet(u32);

impl CapSet {
    /// No capabilities granted (strictest sandbox).
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Minimal worker capability set (console output, bounded memory allocation, and IPC).
    pub const fn worker_default() -> Self {
        Self((Cap::ConsoleIo as u32) | (Cap::MemAlloc as u32) | (Cap::Ipc as u32))
    }

    /// Full kernel-monitor capabilities.
    pub const fn kernel_full() -> Self {
        Self(
            (Cap::ConsoleIo as u32)
                | (Cap::MemAlloc as u32)
                | (Cap::TaskControl as u32)
                | (Cap::TelemetryRead as u32)
                | (Cap::SysAdmin as u32)
                | (Cap::Ipc as u32)
                | (Cap::BlockIo as u32)
                | (Cap::NetIo as u32)
                | (Cap::Net as u32),
        )
    }

    /// Construct a [`CapSet`] from a single capability.
    pub const fn of(cap: Cap) -> Self {
        Self(cap as u32)
    }

    /// Add capability `cap` to this set.
    pub const fn with(self, cap: Cap) -> Self {
        Self(self.0 | (cap as u32))
    }

    /// Remove capability `cap` from this set.
    pub const fn without(self, cap: Cap) -> Self {
        Self(self.0 & !(cap as u32))
    }

    /// Construct a [`CapSet`] from raw bits, masking unknown bits.
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::kernel_full().bits())
    }

    /// Return the intersection (attenuation) of two capability sets.
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Return `true` if `cap` is present in this set.
    pub const fn has(self, cap: Cap) -> bool {
        (self.0 & (cap as u32)) != 0
    }

    /// Return the raw capability bitmask.
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Numeric identifier for an isolation domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct DomainId(pub u16);

/// Reason an isolation or capability check denied an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolationError {
    /// The caller's domain lacks the required capability.
    MissingCapability {
        /// Domain that attempted the operation.
        domain: DomainId,
        /// Required capability that was missing.
        required: Cap,
    },
    /// The domain exceeded its physical frame quota.
    QuotaExceeded {
        /// Domain that exceeded its quota.
        domain: DomainId,
        /// Configured limit in 4 KiB frames.
        limit_frames: usize,
    },
    /// Domain slot table is full or unknown domain ID.
    InvalidDomain,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capset_operations() {
        let sandbox = CapSet::empty();
        assert!(!sandbox.has(Cap::ConsoleIo));
        assert!(!sandbox.has(Cap::SysAdmin));

        let worker = CapSet::worker_default();
        assert!(worker.has(Cap::ConsoleIo));
        assert!(worker.has(Cap::MemAlloc));
        assert!(!worker.has(Cap::SysAdmin));

        let narrowed = CapSet::kernel_full().without(Cap::SysAdmin);
        assert!(narrowed.has(Cap::TaskControl));
        assert!(!narrowed.has(Cap::SysAdmin));
    }
}
