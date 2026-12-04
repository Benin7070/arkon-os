//! Capability-gated VFS unifying persistent `/disk` storage and read-only `/initrd`.

use hal::block::BlockDevice;
use hal::fs_ipc::{FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE, FsDirEntryInfo};
use hal::isolation::DomainId;

use crate::FsError;
use crate::arkfs::{ArkonFs, FsStats, MAX_FILENAME, MAX_FILES};

pub const MAX_DOMAINS: usize = 32;
pub const MAX_FDS_PER_DOMAIN: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountKind {
    Disk,
    Initrd,
}

/// Read-only archive lookup adapter (e.g. boot USTAR initrd).
pub trait ReadOnlyTree {
    fn find(&self, name: &str) -> Option<&[u8]>;
    fn entry_at(&self, index: usize) -> Option<(&str, usize)>;
}

#[derive(Clone, Copy)]
struct OpenFile {
    mount: MountKind,
    disk_idx: usize,
    initrd_name: [u8; MAX_FILENAME],
    initrd_len: u8,
    cursor: usize,
    can_read: bool,
    can_write: bool,
}

impl OpenFile {
    fn initrd_name_str(&self) -> &str {
        core::str::from_utf8(&self.initrd_name[..self.initrd_len as usize]).unwrap_or("")
    }
}

/// Virtual filesystem routing `/disk` and `/initrd` with per-domain descriptor isolation.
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

    pub fn format_disk<B: BlockDevice>(&mut self, dev: &mut B) -> Result<(), FsError> {
        let fs = self.disk.insert(ArkonFs::empty());
        if let Err(err) = fs.format_in_place(dev) {
            self.disk = None;
            return Err(err);
        }
        self.fds = [[None; MAX_FDS_PER_DOMAIN]; MAX_DOMAINS];
        Ok(())
    }

    pub fn open<B: BlockDevice, R: ReadOnlyTree>(
        &mut self,
        dev: Option<&mut B>,
        initrd: Option<&R>,
        domain: DomainId,
        raw_path: &str,
        flags: u64,
    ) -> Result<usize, FsError> {
        let (mount, name) = normalize_path(raw_path)?;
        let can_read = (flags & FS_OPEN_READ) != 0;
        let can_write = (flags & FS_OPEN_WRITE) != 0;
        if !can_read && !can_write {
            return Err(FsError::InvalidPath);
        }

        let open_file = match mount {
            MountKind::Initrd => {
                if can_write || (flags & (FS_OPEN_CREATE | FS_OPEN_TRUNC)) != 0 {
                    return Err(FsError::ReadOnlyFs);
                }
                let tree = initrd.ok_or(FsError::NotMounted)?;
                if tree.find(name).is_none() {
                    return Err(FsError::NotFound);
                }
                let mut initrd_name = [0u8; MAX_FILENAME];
                initrd_name[..name.len()].copy_from_slice(name.as_bytes());
                OpenFile {
                    mount: MountKind::Initrd,
                    disk_idx: 0,
                    initrd_name,
                    initrd_len: name.len() as u8,
                    cursor: 0,
                    can_read: true,
                    can_write: false,
                }
            }
            MountKind::Disk => {
                let bdev = dev.ok_or(FsError::NotMounted)?;
                let fs = self.disk.as_mut().ok_or(FsError::NotMounted)?;
                let idx = match fs.find(name) {
                    Some(i) => {
                        if (flags & FS_OPEN_TRUNC) != 0 && can_write {
                            fs.truncate(bdev, i)?;
                        }
                        i
                    }
                    None if (flags & FS_OPEN_CREATE) != 0 && can_write => {
                        fs.create(bdev, domain, name)?
                    }
                    None => return Err(FsError::NotFound),
                };
                OpenFile {
                    mount: MountKind::Disk,
                    disk_idx: idx,
                    initrd_name: [0; MAX_FILENAME],
                    initrd_len: 0,
                    cursor: 0,
                    can_read,
                    can_write,
                }
            }
        };

        self.insert_fd(domain, open_file)
    }

    pub fn read<B: BlockDevice, R: ReadOnlyTree>(
        &mut self,
        dev: Option<&mut B>,
        initrd: Option<&R>,
        domain: DomainId,
        fd: usize,
        out: &mut [u8],
    ) -> Result<usize, FsError> {
        let entry = self.get_fd(domain, fd)?;
        if !entry.can_read {
            return Err(FsError::PermissionDenied);
        }
        let n = match entry.mount {
            MountKind::Initrd => {
                let tree = initrd.ok_or(FsError::NotMounted)?;
                let data = tree
                    .find(entry.initrd_name_str())
                    .ok_or(FsError::NotFound)?;
                if entry.cursor >= data.len() {
                    0
                } else {
                    let count = out.len().min(data.len() - entry.cursor);
                    out[..count].copy_from_slice(&data[entry.cursor..entry.cursor + count]);
                    count
                }
            }
            MountKind::Disk => {
                let bdev = dev.ok_or(FsError::NotMounted)?;
                let fs = self.disk.as_ref().ok_or(FsError::NotMounted)?;
                fs.read_at(bdev, entry.disk_idx, entry.cursor, out)?
            }
        };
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
        dev: Option<&mut B>,
        domain: DomainId,
        fd: usize,
        data: &[u8],
    ) -> Result<usize, FsError> {
        let entry = self.get_fd(domain, fd)?;
        if !entry.can_write || entry.mount != MountKind::Disk {
            return Err(FsError::PermissionDenied);
        }
        let bdev = dev.ok_or(FsError::NotMounted)?;
        let fs = self.disk.as_mut().ok_or(FsError::NotMounted)?;
        let n = fs.write_at(bdev, entry.disk_idx, entry.cursor, data)?;
        if let Some(Some(slot)) = self
            .fds
            .get_mut(domain.0 as usize)
            .and_then(|t| t.get_mut(fd))
        {
            slot.cursor += n;
        }
        Ok(n)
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

    pub fn unlink<B: BlockDevice>(
        &mut self,
        dev: Option<&mut B>,
        raw_path: &str,
    ) -> Result<(), FsError> {
        let (mount, name) = normalize_path(raw_path)?;
        if mount != MountKind::Disk {
            return Err(FsError::ReadOnlyFs);
        }
        let bdev = dev.ok_or(FsError::NotMounted)?;
        let fs = self.disk.as_mut().ok_or(FsError::NotMounted)?;
        let idx = fs.find(name).ok_or(FsError::NotFound)?;
        let in_use = self
            .fds
            .iter()
            .flatten()
            .flatten()
            .any(|f| f.mount == MountKind::Disk && f.disk_idx == idx);
        if in_use {
            return Err(FsError::IsBusy);
        }
        fs.unlink(bdev, idx)
    }

    pub fn list_entry<R: ReadOnlyTree>(
        &self,
        initrd: Option<&R>,
        index: usize,
        from_initrd: bool,
    ) -> Option<FsDirEntryInfo> {
        if from_initrd {
            let (name, size) = initrd?.entry_at(index)?;
            let mut info = FsDirEntryInfo::zeroed();
            let len = name.len().min(MAX_FILENAME);
            info.name[..len].copy_from_slice(&name.as_bytes()[..len]);
            info.name_len = len as u32;
            info.size = size as u32;
            return Some(info);
        }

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

pub fn normalize_path(raw: &str) -> Result<(MountKind, &str), FsError> {
    let trimmed = raw.trim().trim_start_matches('/');
    let (mount, name) = if let Some(rest) = trimmed.strip_prefix("initrd/") {
        (MountKind::Initrd, rest)
    } else if let Some(rest) = trimmed.strip_prefix("disk/") {
        (MountKind::Disk, rest)
    } else {
        (MountKind::Disk, trimmed)
    };
    if name.is_empty()
        || name.len() > MAX_FILENAME
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(FsError::InvalidPath);
    }
    Ok((mount, name))
}
