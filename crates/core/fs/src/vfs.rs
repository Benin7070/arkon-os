//! Session-isolated VFS over persistent `ArkonFs` (`/disk`) with `seek` and `stat`.

use hal::block::BlockDevice;
use hal::fs_ipc::{
    FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FS_SEEK_CUR, FS_SEEK_END,
    FS_SEEK_SET, FsDirEntryInfo, FsStatInfo,
};
use hal::isolation::DomainId;

use crate::FsError;
use crate::arkfs::{ArkonFs, FsStats, MAX_FILENAME, MAX_FILES};

pub const MAX_DOMAINS: usize = 32;
pub const MAX_FDS_PER_DOMAIN: usize = 8;

#[derive(Clone, Copy)]
struct OpenFile {
    disk_idx: usize,
    cursor: usize,
    can_read: bool,
    can_write: bool,
}

/// Virtual filesystem managing persistent `/disk` storage with per-domain descriptor isolation.
pub struct Vfs {
    disk: Option<ArkonFs>,
    fds: [[Option<OpenFile>; MAX_FDS_PER_DOMAIN]; MAX_DOMAINS],
}

impl Default for Vfs {
    fn default() -> Self {
        Self::new()
    }
}

impl Vfs {
    pub const fn new() -> Self {
        Self {
            disk: None,
            fds: [[None; MAX_FDS_PER_DOMAIN]; MAX_DOMAINS],
        }
    }

    pub fn is_mounted(&self) -> bool {
        self.disk.is_some()
    }

    pub fn disk_stats(&self) -> Option<FsStats> {
        self.disk.as_ref().map(ArkonFs::stats)
    }

    pub fn mount_or_format<B: BlockDevice>(&mut self, dev: &mut B) -> Result<bool, FsError> {
        let fs = self.disk.insert(ArkonFs::empty());
        match fs.mount_in_place(dev) {
            Ok(()) => Ok(false),
            Err(FsError::NotFormatted) => match fs.format_in_place(dev) {
                Ok(()) => Ok(true),
                Err(err) => {
                    self.disk = None;
                    Err(err)
                }
            },
            Err(err) => {
                self.disk = None;
                Err(err)
            }
        }
    }

    pub fn open<B: BlockDevice>(
        &mut self,
        dev: &mut B,
        domain: DomainId,
        raw_path: &str,
        flags: u64,
    ) -> Result<usize, FsError> {
        let name = normalize_path(raw_path)?;
        let can_read = (flags & FS_OPEN_READ) != 0;
        let can_write = (flags & FS_OPEN_WRITE) != 0;
        if !can_read && !can_write {
            return Err(FsError::InvalidPath);
        }

        let fs = self.disk.as_mut().ok_or(FsError::NotMounted)?;
        let idx = match fs.find(name) {
            Some(i) => {
                if (flags & FS_OPEN_TRUNC) != 0 && can_write {
                    fs.truncate(dev, i)?;
                }
                i
            }
            None if (flags & FS_OPEN_CREATE) != 0 && can_write => fs.create(dev, domain, name)?,
            None => return Err(FsError::NotFound),
        };

        self.insert_fd(
            domain,
            OpenFile {
                disk_idx: idx,
                cursor: 0,
                can_read,
                can_write,
            },
        )
    }

    pub fn read<B: BlockDevice>(
        &mut self,
        dev: &mut B,
        domain: DomainId,
        fd: usize,
        out: &mut [u8],
    ) -> Result<usize, FsError> {
        let entry = self.get_fd(domain, fd)?;
        if !entry.can_read {
            return Err(FsError::PermissionDenied);
        }
        let fs = self.disk.as_ref().ok_or(FsError::NotMounted)?;
        let n = fs.read_at(dev, entry.disk_idx, entry.cursor, out)?;
        if let Some(Some(slot)) = self
            .fds
            .get_mut(domain.0 as usize)
            .and_then(|t| t.get_mut(fd))
        {
            slot.cursor += n;
        }
        Ok(n)
    }

    pub fn write<B: BlockDevice>(
        &mut self,
        dev: &mut B,
        domain: DomainId,
        fd: usize,
        data: &[u8],
    ) -> Result<usize, FsError> {
        let entry = self.get_fd(domain, fd)?;
        if !entry.can_write {
            return Err(FsError::PermissionDenied);
        }
        let fs = self.disk.as_mut().ok_or(FsError::NotMounted)?;
        let n = fs.write_at(dev, entry.disk_idx, entry.cursor, data)?;
        if let Some(Some(slot)) = self
            .fds
            .get_mut(domain.0 as usize)
            .and_then(|t| t.get_mut(fd))
        {
            slot.cursor += n;
        }
        Ok(n)
    }

    pub fn seek(
        &mut self,
        domain: DomainId,
        fd: usize,
        offset: i32,
        whence: u32,
    ) -> Result<usize, FsError> {
        let entry = self.get_fd(domain, fd)?;
        let fs = self.disk.as_ref().ok_or(FsError::NotMounted)?;
        let size = fs.entry(entry.disk_idx).ok_or(FsError::NotFound)?.size as i64;
        let base = match whence {
            FS_SEEK_SET => 0i64,
            FS_SEEK_CUR => entry.cursor as i64,
            FS_SEEK_END => size,
            _ => return Err(FsError::InvalidPath),
        };
        let next = base
            .checked_add(offset as i64)
            .ok_or(FsError::InvalidPath)?;
        if next < 0 || next > u32::MAX as i64 {
            return Err(FsError::InvalidPath);
        }
        let next_u = next as usize;
        self.fds[domain.0 as usize][fd].as_mut().unwrap().cursor = next_u;
        Ok(next_u)
    }

    pub fn stat(&self, domain: DomainId, fd: usize) -> Result<FsStatInfo, FsError> {
        let entry = self.get_fd(domain, fd)?;
        let fs = self.disk.as_ref().ok_or(FsError::NotMounted)?;
        let meta = fs.entry(entry.disk_idx).ok_or(FsError::NotFound)?;
        Ok(FsStatInfo {
            size: meta.size,
            cursor: entry.cursor as u32,
        })
    }

    pub fn close(&mut self, domain: DomainId, fd: usize) -> Result<(), FsError> {
        let slot = self
            .fds
            .get_mut(domain.0 as usize)
            .and_then(|t| t.get_mut(fd))
            .ok_or(FsError::InvalidFd)?;
        if slot.take().is_none() {
            return Err(FsError::InvalidFd);
        }
        Ok(())
    }

    pub fn unlink<B: BlockDevice>(&mut self, dev: &mut B, raw_path: &str) -> Result<(), FsError> {
        let name = normalize_path(raw_path)?;
        let fs = self.disk.as_mut().ok_or(FsError::NotMounted)?;
        let idx = fs.find(name).ok_or(FsError::NotFound)?;
        let in_use = self
            .fds
            .iter()
            .flatten()
            .flatten()
            .any(|f| f.disk_idx == idx);
        if in_use {
            return Err(FsError::IsBusy);
        }
        fs.unlink(dev, idx)
    }

    pub fn list_entry(&self, index: usize) -> Option<FsDirEntryInfo> {
        let fs = self.disk.as_ref()?;
        let mut seen = 0usize;
        for slot in 0..MAX_FILES {
            let Some(e) = fs.entry(slot) else {
                continue;
            };
            if seen == index {
                let mut info = FsDirEntryInfo::zeroed();
                info.name = e.name;
                info.name_len = e.name_len as u32;
                info.size = e.size;
                return Some(info);
            }
            seen += 1;
        }
        None
    }

    pub fn revoke_domain(&mut self, domain: DomainId) {
        if let Some(table) = self.fds.get_mut(domain.0 as usize) {
            table.fill(None);
        }
    }

    fn insert_fd(&mut self, domain: DomainId, entry: OpenFile) -> Result<usize, FsError> {
        let table = self
            .fds
            .get_mut(domain.0 as usize)
            .ok_or(FsError::InvalidFd)?;
        for (idx, slot) in table.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(entry);
                return Ok(idx);
            }
        }
        Err(FsError::TooManyOpenFiles)
    }

    fn get_fd(&self, domain: DomainId, fd: usize) -> Result<OpenFile, FsError> {
        self.fds
            .get(domain.0 as usize)
            .and_then(|t| t.get(fd))
            .copied()
            .flatten()
            .ok_or(FsError::InvalidFd)
    }
}

/// Normalize a `/disk/<name>` or `<name>` path into a validated flat filename.
pub fn normalize_path(raw: &str) -> Result<&str, FsError> {
    let trimmed = raw.trim().trim_start_matches('/');
    let name = trimmed.strip_prefix("disk/").unwrap_or(trimmed);
    if name.is_empty()
        || name.len() > MAX_FILENAME
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(FsError::InvalidPath);
    }
    Ok(name)
}
