//! Bounded SMP-aware O(1) priority scheduler and capability isolation domains.

#![cfg_attr(not(test), no_std)]

pub mod isolation;
pub mod scheduler;
pub mod types;

pub use isolation::{DomainInfo, DomainTable, MAX_DOMAINS};
pub use scheduler::Scheduler;
pub use types::{
    AGING_INTERVAL_TICKS, AGING_SCAN_INTERVAL, MAX_THREADS, MONITOR_SLOT, SchedError, SchedStats,
    ScheduleSwitch, ThreadControlBlock, WORKLOAD_START,
};
