//! Batched extent-backed read/write, growth, truncate, and unlink operations for `ArkonFs`.

use hal::block::{BlockDevice, SECTOR_SIZE};

use crate::FsError;
use crate::arkfs::{ArkonFs, DIR_START_LBA, DirEntry, ENTRIES_PER_SECTOR, ENTRY_SIZE};

impl ArkonFs {
    /// Read up to `out.len()` bytes at `offset`, batching aligned whole-sector spans.
    pub fn read_at<B: BlockDevice>(
        &self,
        dev: &mut B,
        idx: usize,
        offset: usize,
        out: &mut [u8],
    ) -> Result<usize, FsError> {
        let entry = self.entry(idx).ok_or(FsError::NotFound)?;
        let size = entry.size as usize;
        if offset >= size || out.is_empty() {
            return Ok(0);
        }
        let to_read = out.len().min(size - offset);
        let mut sec = [0u8; SECTOR_SIZE];
        let mut copied = 0usize;

        // 1. Unaligned head or tiny sub-sector read.
        let head_in_sec = offset % SECTOR_SIZE;
        if head_in_sec != 0 || to_read < SECTOR_SIZE {
            let lba = entry.start_lba + (offset / SECTOR_SIZE) as u64;
            let chunk = (SECTOR_SIZE - head_in_sec).min(to_read);
            dev.read_sector(lba, &mut sec)
                .map_err(|_| FsError::IoError)?;
            out[..chunk].copy_from_slice(&sec[head_in_sec..head_in_sec + chunk]);
            copied += chunk;
        }

        // 2. Aligned whole sectors directly into `out`.
        let whole_sectors = (to_read - copied) / SECTOR_SIZE;
        if whole_sectors > 0 {
            let lba = entry.start_lba + ((offset + copied) / SECTOR_SIZE) as u64;
            let span = whole_sectors * SECTOR_SIZE;
            dev.read_sectors(lba, &mut out[copied..copied + span])
                .map_err(|_| FsError::IoError)?;
            copied += span;
        }

        // 3. Trailing partial sector (< SECTOR_SIZE).
        if copied < to_read {
            let lba = entry.start_lba + ((offset + copied) / SECTOR_SIZE) as u64;
            let rem = to_read - copied;
            dev.read_sector(lba, &mut sec)
                .map_err(|_| FsError::IoError)?;
            out[copied..to_read].copy_from_slice(&sec[..rem]);
            copied += rem;
        }
        sec.fill(0);
        Ok(copied)
    }

    /// Write `data` at `offset`, batching aligned whole-sector spans and growing contiguous extents.
    pub fn write_at<B: BlockDevice>(
        &mut self,
        dev: &mut B,
        idx: usize,
        offset: usize,
        data: &[u8],
    ) -> Result<usize, FsError> {
        if dev.is_read_only() {
            return Err(FsError::ReadOnlyFs);
        }
        if !self.entries.get(idx).is_some_and(|e| e.used) {
            return Err(FsError::NotFound);
        }
        let Some(end) = offset.checked_add(data.len()) else {
            return Err(FsError::NoSpace);
        };
        if end > u32::MAX as usize {
            return Err(FsError::NoSpace);
        }
        let needed_sectors = end.div_ceil(SECTOR_SIZE);
        if needed_sectors > self.entries[idx].sector_cap as usize {
            self.grow_entry(dev, idx, needed_sectors)?;
        }

        let start_lba = self.entries[idx].start_lba;
        let old_size = self.entries[idx].size as usize;
        let mut sec = [0u8; SECTOR_SIZE];

        // Zero-fill sparse gap between old_size and offset.
        if offset > old_size {
            let mut gap_pos = old_size;
            while gap_pos < offset {
                let lba = start_lba + (gap_pos / SECTOR_SIZE) as u64;
                let in_sec = gap_pos % SECTOR_SIZE;
                let chunk = (SECTOR_SIZE - in_sec).min(offset - gap_pos);
                dev.read_sector(lba, &mut sec)
                    .map_err(|_| FsError::IoError)?;
                sec[in_sec..in_sec + chunk].fill(0);
                dev.write_sector(lba, &sec).map_err(|_| FsError::IoError)?;
                gap_pos += chunk;
            }
        }

        let mut written = 0usize;
        if !data.is_empty() {
            let head_in_sec = offset % SECTOR_SIZE;
            if head_in_sec != 0 || data.len() < SECTOR_SIZE {
                let lba = start_lba + (offset / SECTOR_SIZE) as u64;
                let chunk = (SECTOR_SIZE - head_in_sec).min(data.len());
                dev.read_sector(lba, &mut sec)
                    .map_err(|_| FsError::IoError)?;
                sec[head_in_sec..head_in_sec + chunk].copy_from_slice(&data[..chunk]);
                dev.write_sector(lba, &sec).map_err(|_| FsError::IoError)?;
                written += chunk;
            }

            let whole_sectors = (data.len() - written) / SECTOR_SIZE;
            if whole_sectors > 0 {
                let lba = start_lba + ((offset + written) / SECTOR_SIZE) as u64;
                let span = whole_sectors * SECTOR_SIZE;
                dev.write_sectors(lba, &data[written..written + span])
                    .map_err(|_| FsError::IoError)?;
                written += span;
            }

            if written < data.len() {
                let lba = start_lba + ((offset + written) / SECTOR_SIZE) as u64;
                let rem = data.len() - written;
                dev.read_sector(lba, &mut sec)
                    .map_err(|_| FsError::IoError)?;
                sec[..rem].copy_from_slice(&data[written..]);
                dev.write_sector(lba, &sec).map_err(|_| FsError::IoError)?;
                written += rem;
            }
        }
        sec.fill(0);

        if end > old_size {
            self.entries[idx].size = end as u32;
            self.flush_entry(dev, idx)?;
        }
        Ok(written)
    }

    pub fn truncate<B: BlockDevice>(&mut self, dev: &mut B, idx: usize) -> Result<(), FsError> {
        if dev.is_read_only() {
            return Err(FsError::ReadOnlyFs);
        }
        let Some(entry) = self.entries.get(idx).copied().filter(|e| e.used) else {
            return Err(FsError::NotFound);
        };
        self.bitmap
            .scrub_and_free(dev, entry.start_lba, entry.sector_cap as usize)?;
        self.entries[idx].size = 0;
        self.entries[idx].start_lba = 0;
        self.entries[idx].sector_cap = 0;
        self.flush_entry(dev, idx)
    }

    pub fn unlink<B: BlockDevice>(&mut self, dev: &mut B, idx: usize) -> Result<(), FsError> {
        if dev.is_read_only() {
            return Err(FsError::ReadOnlyFs);
        }
        let Some(entry) = self.entries.get(idx).copied().filter(|e| e.used) else {
            return Err(FsError::NotFound);
        };
        self.bitmap
            .scrub_and_free(dev, entry.start_lba, entry.sector_cap as usize)?;
        self.entries[idx] = DirEntry::empty();
        self.flush_entry(dev, idx)
    }

    fn grow_entry<B: BlockDevice>(
        &mut self,
        dev: &mut B,
        idx: usize,
        needed_sectors: usize,
    ) -> Result<(), FsError> {
        let old = self.entries[idx];
        let old_cap = old.sector_cap as usize;
        if old_cap > 0 {
            let extra = needed_sectors - old_cap;
            if self
                .bitmap
                .try_claim_contiguous(dev, old.start_lba + old_cap as u64, extra)?
            {
                self.entries[idx].sector_cap = needed_sectors as u32;
                return self.flush_entry(dev, idx);
            }
        }

        let new_start = self.bitmap.alloc_contiguous(dev, needed_sectors)?;
        let mut buf = [0u8; SECTOR_SIZE];
        let used_secs = (old.size as usize).div_ceil(SECTOR_SIZE);
        for s in 0..used_secs {
            dev.read_sector(old.start_lba + s as u64, &mut buf)
                .map_err(|_| FsError::IoError)?;
            dev.write_sector(new_start + s as u64, &buf)
                .map_err(|_| FsError::IoError)?;
        }
        buf.fill(0);

        self.entries[idx].start_lba = new_start;
        self.entries[idx].sector_cap = needed_sectors as u32;
        self.flush_entry(dev, idx)?;
        self.bitmap.scrub_and_free(dev, old.start_lba, old_cap)
    }

    pub(crate) fn flush_entry<B: BlockDevice>(
        &self,
        dev: &mut B,
        idx: usize,
    ) -> Result<(), FsError> {
        let lba = DIR_START_LBA + (idx / ENTRIES_PER_SECTOR) as u64;
        let mut sec = [0u8; SECTOR_SIZE];
        dev.read_sector(lba, &mut sec)
            .map_err(|_| FsError::IoError)?;
        let slot = idx % ENTRIES_PER_SECTOR;
        self.entries[idx].encode(&mut sec[slot * ENTRY_SIZE..(slot + 1) * ENTRY_SIZE]);
        dev.write_sector(lba, &sec).map_err(|_| FsError::IoError)
    }
}
