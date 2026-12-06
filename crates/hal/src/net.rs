//! Architecture-neutral network adapter traits and wire value types (`no_std`).

/// Maximum Ethernet II frame size transferred across HAL network buffers (MTU 1500 + headers).
pub const MAX_ETH_FRAME: usize = 1536;

/// IEEE 802 6-byte MAC address.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct MacAddress(pub [u8; 6]);

/// Errors returned by [`NetworkDevice`] implementations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetError {
    NotReady,
    LinkDown,
    FrameTooLarge,
    BufferTooSmall,
    WouldBlock,
    IoError,
}

/// Hardware identity and link status returned by [`crate::syscall::SyscallNumber::NetInfo`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct NetDeviceInfo {
    pub mac: [u8; 6],
    pub link_up: u8,
    pub _pad: u8,
}

/// Architecture-independent raw Ethernet frame device contract.
pub trait NetworkDevice {
    /// Device MAC address read from NIC hardware configuration.
    fn mac_address(&self) -> MacAddress;

    /// Returns `true` when physical/virtual link carrier is active.
    fn is_link_up(&self) -> bool;

    /// Transmit one complete raw Ethernet frame (`14..=MAX_ETH_FRAME` bytes).
    fn transmit_frame(&mut self, frame: &[u8]) -> Result<(), NetError>;

    /// Pop one received raw Ethernet frame into `out` (`Err(NetError::WouldBlock)` if empty).
    fn receive_frame(&mut self, out: &mut [u8]) -> Result<usize, NetError>;
}
