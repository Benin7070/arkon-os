use hal::block::{BlockDevice, BlockError, SECTOR_SIZE};
use hal::isolation::DomainId;
use hal::syscall::{FS_OPEN_CREATE, FS_OPEN_READ, FS_OPEN_TRUNC, FS_OPEN_WRITE};

use crate::FsError;
use crate::arkfs::ArkonFs;
use crate::vfs::{ReadOnlyTree, Vfs};

struct MemBlock {
    sectors: Vec<[u8; SECTOR_SIZE]>,
}

impl MemBlock {
    fn new(count: usize) -> Self {
        Self {
            sectors: vec![[0u8; SECTOR_SIZE]; count],
        }
    }
}

impl BlockDevice for MemBlock {
    fn sector_count(&self) -> u64 {
        self.sectors.len() as u64
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        let s = self
            .sectors
            .get(lba as usize)
            .ok_or(BlockError::OutOfRange)?;
        buf.copy_from_slice(s);
        Ok(())
    }

    fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_SIZE]) -> Result<(), BlockError> {
        let s = self
            .sectors
            .get_mut(lba as usize)
            .ok_or(BlockError::OutOfRange)?;
        s.copy_from_slice(buf);
        Ok(())
    }
}

struct MockInitrd;

impl ReadOnlyTree for MockInitrd {
    fn find(&self, name: &str) -> Option<&[u8]> {
        (name == "hello").then_some(b"ELF-HELLO")
    }

    fn entry_at(&self, index: usize) -> Option<(&str, usize)> {
        (index == 0).then_some(("hello", 9))
    }
}

#[test]
fn persists_across_remount_grows_relocates_and_scrubs_on_unlink() {
    let mut disk = MemBlock::new(64);
    let mut vfs = Vfs::new();
    assert!(vfs.mount_or_format(&mut disk).unwrap());

    let d1 = DomainId(1);
    let fd = vfs
        .open::<_, MockInitrd>(
            Some(&mut disk),
            None,
            d1,
            "/disk/secret.txt",
            FS_OPEN_READ | FS_OPEN_WRITE | FS_OPEN_CREATE,
        )
        .unwrap();

    // Write > 1 sector across boundary and verify persistence on remount.
    let payload = [0x42u8; 700];
    assert_eq!(vfs.write(Some(&mut disk), d1, fd, &payload).unwrap(), 700);
    vfs.close(d1, fd).unwrap();

    let mut vfs2 = Vfs::new();
    assert!(!vfs2.mount_or_format(&mut disk).unwrap());
    let fd2 = vfs2
        .open::<_, MockInitrd>(Some(&mut disk), None, d1, "secret.txt", FS_OPEN_READ)
        .unwrap();
    let mut back = [0u8; 700];
    assert_eq!(
        vfs2.read::<_, MockInitrd>(Some(&mut disk), None, d1, fd2, &mut back)
            .unwrap(),
        700
    );
    assert_eq!(back, payload);
    vfs2.close(d1, fd2).unwrap();

    // Unlink must scrub all data sectors on disk.
    vfs2.unlink(Some(&mut disk), "/disk/secret.txt").unwrap();
    let mut fs_only = ArkonFs::mount(&mut disk).unwrap();
    assert_eq!(fs_only.stats().used_files, 0);
    let data_start = fs_only.stats().data_start_lba as usize;
    assert!(
        disk.sectors[data_start..]
            .iter()
            .all(|s| s.iter().all(|&b| b == 0))
    );
    let _ = fs_only.create(&mut disk, d1, "fresh");
}

#[test]
fn routes_initrd_readonly_and_isolates_domain_fds() {
    let mut disk = MemBlock::new(32);
    let mut vfs = Vfs::new();
    vfs.mount_or_format(&mut disk).unwrap();

    // Reject path traversal and initrd writes.
    assert_eq!(
        vfs.open(
            Some(&mut disk),
            Some(&MockInitrd),
            DomainId(1),
            "../bad",
            FS_OPEN_READ
        ),
        Err(FsError::InvalidPath)
    );
    assert_eq!(
        vfs.open(
            Some(&mut disk),
            Some(&MockInitrd),
            DomainId(1),
            "/initrd/hello",
            FS_OPEN_READ | FS_OPEN_WRITE | FS_OPEN_TRUNC
        ),
        Err(FsError::ReadOnlyFs)
    );

    let fd_ro = vfs
        .open(
            Some(&mut disk),
            Some(&MockInitrd),
            DomainId(1),
            "/initrd/hello",
            FS_OPEN_READ,
        )
        .unwrap();
    // Domain 2 cannot read Domain 1's FD.
    let mut buf = [0u8; 16];
    assert_eq!(
        vfs.read(
            Some(&mut disk),
            Some(&MockInitrd),
            DomainId(2),
            fd_ro,
            &mut buf
        ),
        Err(FsError::InvalidFd)
    );
    let n = vfs
        .read(
            Some(&mut disk),
            Some(&MockInitrd),
            DomainId(1),
            fd_ro,
            &mut buf,
        )
        .unwrap();
    assert_eq!(&buf[..n], b"ELF-HELLO");
    vfs.revoke_domain(DomainId(1));
    assert_eq!(vfs.close(DomainId(1), fd_ro), Err(FsError::InvalidFd));
}
