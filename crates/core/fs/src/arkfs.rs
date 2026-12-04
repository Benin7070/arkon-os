//! Compact zero-allocation persistent filesystem (`ArkonFS`) over 512-byte sectors.

use hal::block::{BlockDevice, SECTOR_SIZE};
use hal::isolation::DomainId;

use crate::FsError;
use crate::bitmap::{BITMAP_START_LBA, SectorBitmap};

pub const MAX_FILENAME: usize = 32;
pub const MAX_FILES: usize = 32;

const MAGIC: [u8; 8] = *b"ARKONFS1";
const VERSION: u32 = 1;
const DIR_START_LBA: u64 = 1;
const DIR_SECTORS: u64 = 4; // 4 * 8 = 32 entries of 64 B
const ENTRY_SIZE: usize = 64;
const ENTRIES_PER_SECTOR: usize = SECTOR_SIZE / ENTRY_SIZE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirEntry {
    pub used: bool,
    pub flags: u8,
    pub name_len: u8,
    pub size: u32,
    pub start_lba: u64,
    pub sector_cap: u32,
    pub owner_domain: u16,
    pub name: [u8; MAX_FILENAME],
}

impl DirEntry {
    pub const fn empty() -> Self {
        Self {
            used: false,
            flags: 0,
            name_len: 0,
            size: 0,
            start_lba: 0,
            sector_cap: 0,
            owner_domain: 0,
            name: [0; MAX_FILENAME],
        }
    }

    pub fn name_str(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("")
    }

    fn encode(&self, dst: &mut [u8]) {
        dst[..ENTRY_SIZE].fill(0);
        dst[0] = u8::from(self.used);
        dst[1] = self.flags;
        dst[2] = self.name_len;
        dst[4..8].copy_from_slice(&self.size.to_le_bytes());
        dst[8..16].copy_from_slice(&self.start_lba.to_le_bytes());
        dst[16..20].copy_from_slice(&self.sector_cap.to_le_bytes());
        dst[20..22].copy_from_slice(&self.owner_domain.to_le_bytes());
        dst[32..64].copy_from_slice(&self.name);
    }

    fn decode(src: &[u8]) -> Self {
        let used = src[0] != 0;
        let name_len = src[2].min(MAX_FILENAME as u8);
        let mut name = [0u8; MAX_FILENAME];
        name.copy_from_slice(&src[32..64]);
        Self {
            used,
            flags: src[1],
            name_len,
            size: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
            start_lba: u64::from_le_bytes(src[8..16].try_into().unwrap()),
            sector_cap: u32::from_le_bytes([src[16], src[17], src[18], src[19]]),
            owner_domain: u16::from_le_bytes([src[20], src[21]]),
            name,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FsStats {
    pub total_sectors: u64,
    pub data_start_lba: u64,
    pub used_files: usize,
    pub used_data_sectors: u64,
}

pub struct ArkonFs {
    bitmap: SectorBitmap,
    entries: [DirEntry; MAX_FILES],
}

impl ArkonFs {
    /// Construct an unmounted placeholder instance (`~2 KiB`).
    pub const fn empty() -> Self {
        Self {
            bitmap: SectorBitmap {
                total_sectors: 0,
                bitmap_sectors: 0,
                data_start_lba: 0,
            },
            entries: [DirEntry::empty(); MAX_FILES],
        }
    }

    /// Format `dev` cleanly in-place with zero `ArkonFs` stack copies.
    pub fn format_in_place<B: BlockDevice>(&mut self, dev: &mut B) -> Result<(), FsError> {
        if dev.is_read_only() {
            return Err(FsError::ReadOnlyFs);
        }
        let total_sectors = dev.sector_count();
        let bitmap_sectors = total_sectors.div_ceil((SECTOR_SIZE * 8) as u64).max(1);
        let data_start_lba = BITMAP_START_LBA + bitmap_sectors;
        if total_sectors <= data_start_lba + 2 {
            return Err(FsError::NoSpace);
        }

        let zero = [0u8; SECTOR_SIZE];
        for lba in DIR_START_LBA..data_start_lba {
            dev.write_sector(lba, &zero).map_err(|_| FsError::IoError)?;
        }

        self.bitmap = SectorBitmap {
            total_sectors,
            bitmap_sectors,
            data_start_lba,
        };
        for slot in &mut self.entries {
            *slot = DirEntry::empty();
        }
        self.bitmap
            .set_range(dev, 0, data_start_lba as usize, true)?;

        let mut sb = [0u8; SECTOR_SIZE];
        sb[0..8].copy_from_slice(&MAGIC);
        sb[8..12].copy_from_slice(&VERSION.to_le_bytes());
        sb[16..24].copy_from_slice(&total_sectors.to_le_bytes());
        sb[24..32].copy_from_slice(&DIR_START_LBA.to_le_bytes());
        sb[32..40].copy_from_slice(&DIR_SECTORS.to_le_bytes());
        sb[40..48].copy_from_slice(&BITMAP_START_LBA.to_le_bytes());
        sb[48..56].copy_from_slice(&bitmap_sectors.to_le_bytes());
        sb[56..64].copy_from_slice(&data_start_lba.to_le_bytes());
        let sum = fnv1a_32(&sb[16..64]);
        sb[12..16].copy_from_slice(&sum.to_le_bytes());
        dev.write_sector(0, &sb).map_err(|_| FsError::IoError)
    }

    /// Format `dev` with a clean `ArkonFS` volume, zeroing directory and bitmap metadata.
    pub fn format<B: BlockDevice>(dev: &mut B) -> Result<Self, FsError> {
        let mut fs = Self::empty();
        fs.format_in_place(dev)?;
        Ok(fs)
    }

    /// Mount an existing `ArkonFS` volume directly into `self` with minimal stack usage.
    pub fn mount_in_place<B: BlockDevice>(&mut self, dev: &mut B) -> Result<(), FsError> {
        let mut sb = [0u8; SECTOR_SIZE];
        dev.read_sector(0, &mut sb).map_err(|_| FsError::IoError)?;
        if sb[0..8] != MAGIC {
            return Err(FsError::NotFormatted);
        }
        if u32::from_le_bytes(sb[8..12].try_into().unwrap()) != VERSION {
            return Err(FsError::CorruptSuperblock);
        }
        let stored_sum = u32::from_le_bytes(sb[12..16].try_into().unwrap());
        if stored_sum != fnv1a_32(&sb[16..64]) {
            return Err(FsError::CorruptSuperblock);
        }

        let total_sectors = u64::from_le_bytes(sb[16..24].try_into().unwrap());
        let bitmap_sectors = u64::from_le_bytes(sb[48..56].try_into().unwrap());
        let data_start_lba = u64::from_le_bytes(sb[56..64].try_into().unwrap());
        if total_sectors > dev.sector_count() || data_start_lba >= total_sectors {
            return Err(FsError::CorruptSuperblock);
        }

        let mut sec = [0u8; SECTOR_SIZE];
        for s in 0..DIR_SECTORS {
            dev.read_sector(DIR_START_LBA + s, &mut sec)
                .map_err(|_| FsError::IoError)?;
            for i in 0..ENTRIES_PER_SECTOR {
                let idx = (s as usize) * ENTRIES_PER_SECTOR + i;
                self.entries[idx] = DirEntry::decode(&sec[i * ENTRY_SIZE..(i + 1) * ENTRY_SIZE]);
            }
        }
        self.bitmap = SectorBitmap {
            total_sectors,
            bitmap_sectors,
            data_start_lba,
        };
        Ok(())
    }

    /// Mount an existing `ArkonFS` volume from `dev`.
    pub fn mount<B: BlockDevice>(dev: &mut B) -> Result<Self, FsError> {
        let mut fs = Self::empty();
        fs.mount_in_place(dev)?;
        Ok(fs)
    }

    pub fn stats(&self) -> FsStats {
        let used_files = self.entries.iter().filter(|e| e.used).count();
        let used_data_sectors = self
            .entries
            .iter()
            .filter(|e| e.used)
            .map(|e| e.sector_cap as u64)
            .sum();
        FsStats {
            total_sectors: self.bitmap.total_sectors,
            data_start_lba: self.bitmap.data_start_lba,
            used_files,
            used_data_sectors,
        }
    }

    pub fn entry(&self, idx: usize) -> Option<&DirEntry> {
        self.entries.get(idx).filter(|e| e.used)
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.used && e.name_str() == name)
    }

    pub fn create<B: BlockDevice>(
        &mut self,
        dev: &mut B,
        owner: DomainId,
        name: &str,
    ) -> Result<usize, FsError> {
        if dev.is_read_only() {
            return Err(FsError::ReadOnlyFs);
        }
        if name.is_empty() || name.len() > MAX_FILENAME {
            return Err(FsError::InvalidPath);
        }
        if self.find(name).is_some() {
            return Err(FsError::AlreadyExists);
        }
        let idx = self
            .entries
            .iter()
            .position(|e| !e.used)
            .ok_or(FsError::TooManyFiles)?;

        let mut e = DirEntry::empty();
        e.used = true;
        e.name_len = name.len() as u8;
        e.owner_domain = owner.0;
        e.name[..name.len()].copy_from_slice(name.as_bytes());
        self.entries[idx] = e;
        self.flush_entry(dev, idx)?;
        Ok(idx)
    }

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
        while copied < to_read {
            let pos = offset + copied;
            let lba = entry.start_lba + (pos / SECTOR_SIZE) as u64;
            let in_sec = pos % SECTOR_SIZE;
            let chunk = (SECTOR_SIZE - in_sec).min(to_read - copied);
            dev.read_sector(lba, &mut sec)
                .map_err(|_| FsError::IoError)?;
            out[copied..copied + chunk].copy_from_slice(&sec[in_sec..in_sec + chunk]);
            copied += chunk;
        }
        Ok(copied)
    }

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

        // Zero-fill any sparse gap between old_size and offset.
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
        while written < data.len() {
            let pos = offset + written;
            let lba = start_lba + (pos / SECTOR_SIZE) as u64;
            let in_sec = pos % SECTOR_SIZE;
            let chunk = (SECTOR_SIZE - in_sec).min(data.len() - written);
            if in_sec != 0 || chunk < SECTOR_SIZE {
                dev.read_sector(lba, &mut sec)
                    .map_err(|_| FsError::IoError)?;
            }
            sec[in_sec..in_sec + chunk].copy_from_slice(&data[written..written + chunk]);
            dev.write_sector(lba, &sec).map_err(|_| FsError::IoError)?;
            written += chunk;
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

    fn flush_entry<B: BlockDevice>(&self, dev: &mut B, idx: usize) -> Result<(), FsError> {
        let lba = DIR_START_LBA + (idx / ENTRIES_PER_SECTOR) as u64;
        let mut sec = [0u8; SECTOR_SIZE];
        dev.read_sector(lba, &mut sec)
            .map_err(|_| FsError::IoError)?;
        let slot = idx % ENTRIES_PER_SECTOR;
        self.entries[idx].encode(&mut sec[slot * ENTRY_SIZE..(slot + 1) * ENTRY_SIZE]);
        dev.write_sector(lba, &sec).map_err(|_| FsError::IoError)
    }
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for &b in bytes {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}
