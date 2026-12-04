//! Shared types and constants for the SMP O(1) priority scheduler.

use hal::isolation::DomainId;
use hal::task::{MAX_CPUS, Priority, ThreadId, ThreadState, WaitReason};

/// Maximum concurrent threads system-wide (matches `u64` per-band ready bitmasks).
pub const MAX_THREADS: usize = 64;
/// Slot reserved for the primary `kernel-monitor` thread (slots `0..MAX_CPUS` are per-CPU `idle`).
pub const MONITOR_SLOT: usize = MAX_CPUS;
/// First thread slot allocated to spawned worker / user threads.
pub const WORKLOAD_START: usize = MAX_CPUS + 1;

/// Number of ticks before a starved ready thread is aged up by one priority band.
pub const AGING_INTERVAL_TICKS: u64 = 100;
/// Cadence for scanning ready threads for aging.
pub const AGING_SCAN_INTERVAL: u64 = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedError {
    ThreadTableFull,
    ProtectedThread,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedStats {
    pub total_ticks: u64,
    pub context_switches: u64,
    pub runnable_threads: usize,
    pub blocked_threads: usize,
    pub exited_threads: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleSwitch {
    pub next_sp: usize,
    pub next_domain: DomainId,
    pub next_kernel_stack_top: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadControlBlock {
    pub id: ThreadId,
    pub name: &'static str,
    pub domain: DomainId,
    pub owner_domain: DomainId,
    pub is_user: bool,
    pub base_priority: Priority,
    pub priority: Priority,
    pub state: ThreadState,
    pub wake_tick: Option<u64>,
    pub quantum_left: u8,
    pub saved_sp: usize,
    pub kernel_stack_top: u64,
    pub stack_virt_base: u64,
    pub stack_pages: usize,
    pub ticks: u64,
    pub switches: u64,
    pub last_run_tick: u64,
}

impl ThreadControlBlock {
    pub(crate) const fn idle_slot(cpu_id: usize) -> Self {
        Self {
            id: ThreadId(cpu_id as u16),
            name: "idle",
            domain: DomainId(0),
            owner_domain: DomainId(0),
            is_user: false,
            base_priority: Priority::Idle,
            priority: Priority::Idle,
            state: ThreadState::Blocked(WaitReason::Event),
            wake_tick: None,
            quantum_left: Priority::Idle.default_quantum(),
            saved_sp: 0,
            kernel_stack_top: 0,
            stack_virt_base: 0,
            stack_pages: 0,
            ticks: 0,
            switches: 0,
            last_run_tick: 0,
        }
    }

    pub(crate) const fn monitor_slot() -> Self {
        Self {
            id: ThreadId(MONITOR_SLOT as u16),
            name: "kernel-monitor",
            domain: DomainId(0),
            owner_domain: DomainId(0),
            is_user: false,
            base_priority: Priority::Interactive,
            priority: Priority::Interactive,
            state: ThreadState::Running,
            wake_tick: None,
            quantum_left: Priority::Interactive.default_quantum(),
            saved_sp: 0,
            kernel_stack_top: 0,
            stack_virt_base: 0,
            stack_pages: 0,
            ticks: 0,
            switches: 1,
            last_run_tick: 0,
        }
    }
}
