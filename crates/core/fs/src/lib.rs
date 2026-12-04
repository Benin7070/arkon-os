//! Persistent block-backed filesystem (`ArkonFS`) and capability-gated VFS.

#![cfg_attr(not(test), no_std)]

pub mod arkfs;
mod bitmap;
pub mod vfs;

#[cfg(test)]
mod tests;

pub use arkfs::{ArkonFs, DirEntry, FsStats, MAX_FILENAME, MAX_FILES};
pub use vfs::{MAX_FDS_PER_DOMAIN, MountKind, ReadOnlyTree, Vfs};

/// Unified errors returned by filesystem and VFS operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsError {
    NotFormatted,
    CorruptSuperblock,
    IoError,
    NoSpace,
    TooManyFiles,
    NotFound,
    AlreadyExists,
    InvalidPath,
    InvalidFd,
    TooManyOpenFiles,
    PermissionDenied,
    ReadOnlyFs,
    NotMounted,
    IsBusy,
}
