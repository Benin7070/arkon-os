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

/// Synchronous 512-byte sector storage interface with optional multi-sector batching.
pub trait BlockDevice {
    /// Total capacity in 512-byte sectors.
    fn sector_count(&self) -> u64;

    /// Returns `true` if the medium rejects writes.
    fn is_read_only(&self) -> bool;

    /// Read a single 512-byte sector at `lba` into `buf`.
    fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), BlockError>;

    /// Write a single 512-byte sector from `buf` to `lba`.
    fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_SIZE]) -> Result<(), BlockError>;

    /// Read `buf.len() / SECTOR_SIZE` contiguous sectors starting at `start_lba`.
    fn read_sectors(&mut self, start_lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let (chunks, rem) = buf.as_chunks_mut::<SECTOR_SIZE>();
        if !rem.is_empty() {
            return Err(BlockError::IoError);
        }
        for (idx, sec) in chunks.iter_mut().enumerate() {
            self.read_sector(start_lba + idx as u64, sec)?;
        }
        Ok(())
    }

    /// Write `buf.len() / SECTOR_SIZE` contiguous sectors starting at `start_lba`.
    fn write_sectors(&mut self, start_lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        let (chunks, rem) = buf.as_chunks::<SECTOR_SIZE>();
        if !rem.is_empty() {
            return Err(BlockError::IoError);
        }
        for (idx, sec) in chunks.iter().enumerate() {
            self.write_sector(start_lba + idx as u64, sec)?;
        }
        Ok(())
    }
}
