//! On-disk sector bitmap allocator and zero-scrub cleanup for `ArkonFS`.

use hal::block::{BlockDevice, SECTOR_SIZE};

use crate::FsError;

pub(crate) const BITMAP_START_LBA: u64 = 5;

#[derive(Clone, Copy)]
pub(crate) struct SectorBitmap {
    pub total_sectors: u64,
    pub bitmap_sectors: u64,
    pub data_start_lba: u64,
}

impl SectorBitmap {
    pub fn scrub_and_free<B: BlockDevice>(
        &self,
        dev: &mut B,
        start_lba: u64,
        count: usize,
    ) -> Result<(), FsError> {
        if count == 0 || start_lba < self.data_start_lba {
            return Ok(());
        }
        let zero = [0u8; SECTOR_SIZE];
        for s in 0..count {
            dev.write_sector(start_lba + s as u64, &zero)
                .map_err(|_| FsError::IoError)?;
        }
        self.set_range(dev, start_lba, count, false)
    }

    pub fn alloc_contiguous<B: BlockDevice>(
        &self,
        dev: &mut B,
        count: usize,
    ) -> Result<u64, FsError> {
        let mut cache = BitmapCache::new();
        let mut run = 0usize;
        let mut run_start = self.data_start_lba;

        for lba in self.data_start_lba..self.total_sectors {
            if cache.is_used(dev, lba)? {
                run = 0;
                run_start = lba + 1;
                continue;
            }
            run += 1;
            if run == count {
                self.set_range(dev, run_start, count, true)?;
                return Ok(run_start);
            }
        }
        Err(FsError::NoSpace)
    }

    pub fn try_claim_contiguous<B: BlockDevice>(
        &self,
        dev: &mut B,
        start_lba: u64,
        count: usize,
    ) -> Result<bool, FsError> {
        if start_lba.saturating_add(count as u64) > self.total_sectors {
            return Ok(false);
        }
        let mut cache = BitmapCache::new();
        for s in 0..count {
            if cache.is_used(dev, start_lba + s as u64)? {
                return Ok(false);
            }
        }
        self.set_range(dev, start_lba, count, true)?;
        Ok(true)
    }

    pub fn set_range<B: BlockDevice>(
        &self,
        dev: &mut B,
        start_lba: u64,
        count: usize,
        used: bool,
    ) -> Result<(), FsError> {
        let mut sec = [0u8; SECTOR_SIZE];
        let mut cached_bm = u64::MAX;
        for s in 0..count {
            let bit_idx = (start_lba + s as u64) as usize;
            let bm_lba = BITMAP_START_LBA + (bit_idx / (SECTOR_SIZE * 8)) as u64;
            if bm_lba >= BITMAP_START_LBA + self.bitmap_sectors {
                return Err(FsError::NoSpace);
            }
            if bm_lba != cached_bm {
                if cached_bm != u64::MAX {
                    dev.write_sector(cached_bm, &sec)
                        .map_err(|_| FsError::IoError)?;
                }
                dev.read_sector(bm_lba, &mut sec)
                    .map_err(|_| FsError::IoError)?;
                cached_bm = bm_lba;
            }
            let local = bit_idx % (SECTOR_SIZE * 8);
            if used {
                sec[local / 8] |= 1 << (local % 8);
            } else {
                sec[local / 8] &= !(1 << (local % 8));
            }
        }
        if cached_bm != u64::MAX {
            dev.write_sector(cached_bm, &sec)
                .map_err(|_| FsError::IoError)?;
        }
        Ok(())
    }
}

struct BitmapCache {
    sec: [u8; SECTOR_SIZE],
    cached_bm_lba: u64,
}

impl BitmapCache {
    const fn new() -> Self {
        Self {
            sec: [0u8; SECTOR_SIZE],
            cached_bm_lba: u64::MAX,
        }
    }

    fn is_used<B: BlockDevice>(&mut self, dev: &mut B, lba: u64) -> Result<bool, FsError> {
        let bit_idx = lba as usize;
        let bm_lba = BITMAP_START_LBA + (bit_idx / (SECTOR_SIZE * 8)) as u64;
        if bm_lba != self.cached_bm_lba {
            dev.read_sector(bm_lba, &mut self.sec)
                .map_err(|_| FsError::IoError)?;
            self.cached_bm_lba = bm_lba;
        }
        let local = bit_idx % (SECTOR_SIZE * 8);
        Ok((self.sec[local / 8] & (1 << (local % 8))) != 0)
    }
}
