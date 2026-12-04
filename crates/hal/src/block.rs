//! Architecture-neutral block storage device contract.

/// Standard 512-byte sector size for block devices.
pub const SECTOR_SIZE: usize = 512;

/// Errors returned by [`BlockDevice`] operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    /// Logical block address exceeds device capacity.
    OutOfRange,
    /// Write attempted on a read-only device.
    ReadOnly,
    /// Underlying controller reported an I/O error.
    IoError,
    /// Hardware did not acknowledge completion within timeout.
    Timeout,
    /// Device is not initialized or missing.
    NotReady,
}

/// Synchronous 512-byte sector storage interface.
pub trait BlockDevice {
    /// Total capacity in 512-byte sectors.
    fn sector_count(&self) -> u64;

    /// Returns `true` if the medium rejects writes.
    fn is_read_only(&self) -> bool;

    /// Read a single 512-byte sector at `lba` into `buf`.
    fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), BlockError>;

    /// Write a single 512-byte sector from `buf` to `lba`.
    fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_SIZE]) -> Result<(), BlockError>;
}
