#![cfg_attr(not(test), no_std)]

//! Architecture-independent preemptive thread scheduler and capability isolation model.
//!
//! Built strictly on [`hal`] primitives with `O(1)` priority-bitmask dispatch and
//! zero heap allocations inside interrupt/scheduling paths.

pub mod isolation;
pub mod scheduler;

pub use isolation::{DomainInfo, DomainTable, MAX_DOMAINS};
pub use scheduler::{
    MAX_THREADS, SchedError, SchedStats, ScheduleSwitch, Scheduler, ThreadControlBlock,
};
