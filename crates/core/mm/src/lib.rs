#![cfg_attr(not(test), no_std)]

//! Architecture-independent memory management for `arkon-os`.
//!
//! Built strictly on top of [`hal`] traits so it compiles across architectures
//! and can be tested directly on the host.

pub mod frame;
pub mod heap;

pub use frame::{FrameAllocator, FrameError, FrameStats};
pub use heap::{HeapStats, LockedHeap, map_heap_region};
