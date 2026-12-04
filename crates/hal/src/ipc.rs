//! Architecture-neutral bounded capability IPC message and rights types.

/// Maximum inline payload bytes per IPC message.
pub const IPC_MAX_DATA: usize = 64;

/// Maximum 4 KiB pages backed by a single shared memory (`Shm`) capability object (64 KiB).
pub const IPC_MAX_SHM_PAGES: usize = 16;

/// Sentinel value indicating no transferred capability handle in a message.
pub const NO_HANDLE: i32 = -1;

/// Per-handle capability rights on an IPC endpoint or shared memory object.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct EndpointRights(u8);

impl EndpointRights {
    /// No rights.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Permission to send messages into the endpoint (or write a shared memory mapping).
    pub const SEND: Self = Self(1 << 0);
    /// Permission to receive messages from the endpoint (or read a shared memory mapping).
    pub const RECV: Self = Self(1 << 1);
    /// Permission to transfer/delegate handles over IPC or `IpcGrant`.
    pub const GRANT: Self = Self(1 << 2);
    /// Alias for [`Self::RECV`] when granting read mapping rights on a shared memory object.
    pub const READ: Self = Self::RECV;
    /// Alias for [`Self::SEND`] when granting write mapping rights on a shared memory object.
    pub const WRITE: Self = Self::SEND;

    /// Full endpoint rights (`SEND | RECV | GRANT`).
    pub const fn all() -> Self {
        Self(Self::SEND.0 | Self::RECV.0 | Self::GRANT.0)
    }

    /// Combine two right sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Intersect two right sets (used for capability attenuation).
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Return `true` if all bits in `required` are present.
    pub const fn has(self, required: Self) -> bool {
        (self.0 & required.0) == required.0
    }

    /// Raw bitmask.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Construct [`EndpointRights`] from raw bits, masking unknown bits.
    pub const fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & Self::all().0)
    }
}

/// Fixed-layout IPC message exchanged between user domains and the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct IpcMessage {
    /// Application-defined message tag / opcode.
    pub tag: u64,
    /// Number of valid bytes in `data` (`0..=IPC_MAX_DATA`).
    pub len: u32,
    /// Optional capability handle to pass (`>= 0` on send/recv, `NO_HANDLE` if none).
    pub transferred_handle: i32,
    /// Kernel-authenticated sender `DomainId` (populated on receive; cannot be forged).
    pub sender_domain: u16,
    /// Reserved alignment padding (zeroed).
    pub _pad: [u8; 6],
    /// Inline message payload bytes.
    pub data: [u8; IPC_MAX_DATA],
}

impl IpcMessage {
    /// Construct a zeroed empty message.
    pub const fn zeroed() -> Self {
        Self {
            tag: 0,
            len: 0,
            transferred_handle: NO_HANDLE,
            sender_domain: 0,
            _pad: [0; 6],
            data: [0; IPC_MAX_DATA],
        }
    }
}

const _: () = {
    assert!(core::mem::size_of::<IpcMessage>() == 88);
    assert!(core::mem::offset_of!(IpcMessage, tag) == 0);
    assert!(core::mem::offset_of!(IpcMessage, len) == 8);
    assert!(core::mem::offset_of!(IpcMessage, transferred_handle) == 12);
    assert!(core::mem::offset_of!(IpcMessage, data) == 24);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_rights_attenuate_never_escalate() {
        let send_only = EndpointRights::SEND;
        assert!(send_only.has(EndpointRights::SEND));
        assert!(!send_only.has(EndpointRights::RECV));

        let attenuated = send_only.intersect(EndpointRights::all());
        assert_eq!(attenuated, EndpointRights::SEND);
    }
}
