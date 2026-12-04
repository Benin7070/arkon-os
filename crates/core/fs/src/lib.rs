//! Persistent sector-backed `ArkonFS` and capability-isolated `Vfs`.

#![cfg_attr(not(test), no_std)]

mod arkfs;
mod bitmap;
mod extent;
mod vfs;

pub use arkfs::{ArkonFs, DirEntry, FsStats, MAX_FILENAME, MAX_FILES};
pub use vfs::{MAX_FDS_PER_DOMAIN, Vfs, normalize_path};

/// Errors returned by [`ArkonFs`] and [`Vfs`] operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsError {
    NotFormatted,
    CorruptSuperblock,
    NotFound,
    AlreadyExists,
    InvalidPath,
    TooManyFiles,
    TooManyOpenFiles,
    NoSpace,
    InvalidFd,
    PermissionDenied,
    ReadOnlyFs,
    NotMounted,
    IsBusy,
    IoError,
}
