//! Kernel VFS runtime bridging persistent VirtIO-Blk `ArkonFS` and read-only `/initrd`.

use fs::{FsError, FsStats, ReadOnlyTree, Vfs};
use hal::block::{BlockDevice, BlockError, SECTOR_SIZE};
use hal::isolation::DomainId;
use hal::syscall::FsDirEntryInfo;

use crate::runtime::IrqLock;
use crate::{drivers, initrd, kprintln};

static VFS: IrqLock<Vfs> = IrqLock::new(Vfs::new());

struct KernelBlock;

impl BlockDevice for KernelBlock {
    fn sector_count(&self) -> u64 {
        drivers::with_block_device(|d| d.sector_count()).unwrap_or(0)
    }

    fn is_read_only(&self) -> bool {
        drivers::with_block_device(|d| d.is_read_only()).unwrap_or(true)
    }

    fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        drivers::with_block_device(|d| d.read_sector(lba, buf)).unwrap_or(Err(BlockError::NotReady))
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        drivers::with_block_device(|d| d.write_sector(lba, buf))
            .unwrap_or(Err(BlockError::NotReady))
    }
}

struct InitrdTree;

impl ReadOnlyTree for InitrdTree {
    fn find(&self, name: &str) -> Option<&[u8]> {
        initrd::find_entry(name).map(|(_, data)| data)
    }

    fn entry_at(&self, index: usize) -> Option<(&str, usize)> {
        initrd::entry_at(index)
    }
}

/// Mount an existing `ArkonFS` volume on the primary block device, or format if fresh.
pub fn init() {
    if drivers::with_block_device(|_| ()).is_none() {
        return;
    }
    let res = VFS.with(|vfs| {
        let mut blk = KernelBlock;
        vfs.mount_or_format(&mut blk)
            .map(|formatted| (formatted, vfs.disk_stats()))
    });
    match res {
        Ok((formatted, Some(stats))) => {
            let mode = if formatted { "formatted" } else { "mounted" };
            kprintln!(
                "[fs]   ArkonFS {mode} ({} sectors, data_lba={}, files={})",
                stats.total_sectors,
                stats.data_start_lba,
                stats.used_files
            );
        }
        Ok(_) => {}
        Err(err) => kprintln!("[err]  ArkonFS init failed: {err:?}"),
    }
}

pub fn format() -> Result<FsStats, FsError> {
    if drivers::with_block_device(|_| ()).is_none() {
        return Err(FsError::NotMounted);
    }
    VFS.with(|vfs| {
        let mut blk = KernelBlock;
        vfs.format_disk(&mut blk)?;
        vfs.disk_stats().ok_or(FsError::NotMounted)
    })
}

pub fn stats() -> Option<FsStats> {
    VFS.with(|vfs| vfs.disk_stats())
}

pub fn open(domain: DomainId, path: &str, flags: u64) -> Result<usize, FsError> {
    let has_blk = drivers::with_block_device(|_| ()).is_some();
    let has_initrd = initrd::get().is_some();
    VFS.with(|vfs| {
        let mut blk = KernelBlock;
        let tree = InitrdTree;
        vfs.open(
            has_blk.then_some(&mut blk),
            has_initrd.then_some(&tree),
            domain,
            path,
            flags,
        )
    })
}

pub fn read(domain: DomainId, fd: usize, out: &mut [u8]) -> Result<usize, FsError> {
    let has_blk = drivers::with_block_device(|_| ()).is_some();
    let has_initrd = initrd::get().is_some();
    VFS.with(|vfs| {
        let mut blk = KernelBlock;
        let tree = InitrdTree;
        vfs.read(
            has_blk.then_some(&mut blk),
            has_initrd.then_some(&tree),
            domain,
            fd,
            out,
        )
    })
}

pub fn write(domain: DomainId, fd: usize, data: &[u8]) -> Result<usize, FsError> {
    let has_blk = drivers::with_block_device(|_| ()).is_some();
    VFS.with(|vfs| {
        let mut blk = KernelBlock;
        vfs.write(has_blk.then_some(&mut blk), domain, fd, data)
    })
}

pub fn close(domain: DomainId, fd: usize) -> Result<(), FsError> {
    VFS.with(|vfs| vfs.close(domain, fd))
}

pub fn unlink(path: &str) -> Result<(), FsError> {
    let has_blk = drivers::with_block_device(|_| ()).is_some();
    VFS.with(|vfs| {
        let mut blk = KernelBlock;
        vfs.unlink(has_blk.then_some(&mut blk), path)
    })
}

pub fn list_entry(index: usize, from_initrd: bool) -> Option<FsDirEntryInfo> {
    let has_initrd = initrd::get().is_some();
    let tree = InitrdTree;
    VFS.with(|vfs| vfs.list_entry(has_initrd.then_some(&tree), index, from_initrd))
}

pub fn revoke_domain(domain: DomainId) {
    VFS.with(|vfs| vfs.revoke_domain(domain));
}
