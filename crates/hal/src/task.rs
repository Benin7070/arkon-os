//! Architecture-neutral thread identifiers, priorities, and lifecycle states.

/// Maximum logical CPUs supported by the kernel runtime and scheduler.
pub const MAX_CPUS: usize = 8;

/// Unique identifier for a scheduled thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct ThreadId(pub u16);

/// Scheduling priority band (lower discriminant = higher urgency).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Priority {
    /// Interactive UI, input, and latency-sensitive IPC threads.
    Interactive = 0,
    /// Standard user and kernel worker threads.
    Normal = 1,
    /// CPU-bound or batch background tasks.
    Background = 2,
    /// Lowest-priority fallback (idle loop).
    Idle = 3,
}

impl Priority {
    /// Total number of priority bands.
    pub const COUNT: usize = 4;

    /// Default time-slice quantum in timer ticks for this band.
    pub const fn default_quantum(self) -> u8 {
        match self {
            Self::Interactive => 2,
            Self::Normal => 4,
            Self::Background => 8,
            Self::Idle => 1,
        }
    }

    /// Lower priority by one band (never demoting into `Idle`).
    pub const fn demote(self) -> Self {
        match self {
            Self::Interactive => Self::Normal,
            Self::Normal | Self::Background => Self::Background,
            Self::Idle => Self::Idle,
        }
    }

    /// Short human-readable label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "inter",
            Self::Normal => "normal",
            Self::Background => "bg",
            Self::Idle => "idle",
        }
    }
}

/// Reason a thread is currently blocked off the ready queues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    /// Waiting until a kernel tick deadline expires.
    Timer,
    /// Waiting for device or serial I/O readiness.
    Io,
    /// Waiting for an IPC message or capability endpoint.
    Ipc,
    /// Waiting for an explicit wakeup signal.
    Event,
}

/// Lifecycle state of a thread inside the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadState {
    /// Ready to be scheduled onto a CPU.
    Ready,
    /// Currently executing on the CPU.
    Running,
    /// Suspended awaiting an event or timer deadline (consumes 0 CPU ticks).
    Blocked(WaitReason),
    /// Finished execution and awaiting stack/resource reclamation.
    Exited,
}

impl ThreadState {
    /// Short human-readable label for thread tables.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Blocked(WaitReason::Timer) => "sleep",
            Self::Blocked(WaitReason::Io) => "wait-io",
            Self::Blocked(WaitReason::Ipc) => "wait-ipc",
            Self::Blocked(WaitReason::Event) => "blocked",
            Self::Exited => "exited",
        }
    }
}

/// Preemptive timer/yield callback signature: takes `(current_saved_sp, from_timer)`
/// and returns the stack pointer of the next thread to resume.
pub type ScheduleTickHandler = fn(usize, bool) -> usize;

/// Hook invoked after switching hardware `SP` onto the next thread's stack,
/// safely releasing any outgoing preempted thread back onto shared runqueues.
pub type PostSwitchHandler = fn();

/// Entry-point signature for newly spawned threads (`arg` passed in first argument register).
pub type TaskEntry = extern "C" fn(usize) -> !;
