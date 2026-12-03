//! O(1) 4-band priority-bitmask preemptive thread scheduler.
//!
//! Separates execution (`ThreadControlBlock`) from isolation (`DomainTable`).
//! Supports `Blocked` states (`Timer`, `Io`, `Ipc`, `Event`), quantum-based
//! demotion for CPU hogs, wakeup priority restoration, and anti-starvation aging.

use hal::isolation::DomainId;
use hal::task::{Priority, ThreadId, ThreadState, WaitReason};

/// Maximum number of concurrent threads (matches `u32` per-band ready bitmasks).
pub const MAX_THREADS: usize = 32;

/// Number of ticks before a starved ready thread is aged up by one priority band.
const AGING_INTERVAL_TICKS: u64 = 100;
/// Cadence for scanning ready threads for aging (keeps worst-case boost latency bounded).
const AGING_SCAN_INTERVAL: u64 = 25;

/// Errors returned by scheduler management operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedError {
    /// All [`MAX_THREADS`] thread slots are occupied.
    ThreadTableFull,
    /// Attempted to exit or block a protected system thread (`idle` or `kernel-monitor`).
    ProtectedThread,
}

/// Scheduler-wide counters for telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedStats {
    /// Total timer ticks observed.
    pub total_ticks: u64,
    /// Total context switches performed.
    pub context_switches: u64,
    /// Currently runnable or running threads (excluding `idle` and `Exited`).
    pub runnable_threads: usize,
    /// Threads currently blocked off ready queues.
    pub blocked_threads: usize,
    /// Exited threads awaiting stack/resource reclamation.
    pub exited_threads: usize,
}

/// Output of a scheduling decision returned to the platform trap handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleSwitch {
    /// Stack pointer of the next thread's trap frame to restore.
    pub next_sp: usize,
    /// Domain of the selected thread (used for `CR3` / address-space switching).
    pub next_domain: DomainId,
    /// Kernel stack top for Ring 3 -> Ring 0 transitions (`0` for boot/idle threads).
    pub next_kernel_stack_top: u64,
}

/// Per-thread execution and accounting record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadControlBlock {
    /// Unique thread identifier.
    pub id: ThreadId,
    /// Human-readable thread name.
    pub name: &'static str,
    /// Isolation domain this thread executes inside.
    pub domain: DomainId,
    /// Domain that paid for this thread's kernel stack frames (reimbursed on reap).
    pub owner_domain: DomainId,
    /// Whether this thread executes in unprivileged user mode (Ring 3 / EL0).
    pub is_user: bool,
    /// Configured base priority band restored when waking from a block.
    pub base_priority: Priority,
    /// Current effective priority band (may be demoted on CPU-bound quantum exhaustion).
    pub priority: Priority,
    /// Current lifecycle state.
    pub state: ThreadState,
    /// Tick deadline for `ThreadState::Blocked(WaitReason::Timer)`.
    pub wake_tick: Option<u64>,
    /// Remaining ticks in the current time slice.
    pub quantum_left: u8,
    /// Saved architecture trap-frame stack pointer when not running.
    pub saved_sp: usize,
    /// Top virtual address of this thread's kernel stack (`0` for static/boot stack).
    pub kernel_stack_top: u64,
    /// Base virtual address of mapped guard + stack region (`0` for static/boot stack).
    pub stack_virt_base: u64,
    /// Number of mapped writable stack frames (excluding guard page).
    pub stack_pages: usize,
    /// Total timer ticks consumed by this thread.
    pub ticks: u64,
    /// Number of times this thread was scheduled onto the CPU.
    pub switches: u64,
    /// `total_ticks` snapshot when this thread last ran.
    pub last_run_tick: u64,
}

/// Fixed-capacity `O(1)` 4-band priority preemptive scheduler.
pub struct Scheduler {
    threads: [Option<ThreadControlBlock>; MAX_THREADS],
    ready_mask: [u32; Priority::COUNT],
    band_cursor: [u8; Priority::COUNT],
    current: usize,
    idle_ready: bool,
    total_ticks: u64,
    context_switches: u64,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    /// Create a scheduler with slot `0` reserved for `idle` and slot `1` running `kernel-monitor`.
    pub const fn new() -> Self {
        let mut threads = [None; MAX_THREADS];
        threads[0] = Some(ThreadControlBlock {
            id: ThreadId(0),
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
        });
        threads[1] = Some(ThreadControlBlock {
            id: ThreadId(1),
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
        });
        Self {
            threads,
            ready_mask: [0; Priority::COUNT],
            band_cursor: [31; Priority::COUNT],
            current: 1,
            idle_ready: false,
            total_ticks: 0,
            context_switches: 0,
        }
    }

    /// Initialize slot `0` (`idle`) with a prepared trap-frame stack pointer and mark it `Ready`.
    pub fn init_idle(&mut self, saved_sp: usize) {
        if let Some(idle) = self.threads[0].as_mut() {
            idle.saved_sp = saved_sp;
            idle.state = ThreadState::Ready;
            self.ready_mask[Priority::Idle as usize] |= 1 << 0;
            self.idle_ready = true;
        }
    }

    /// Find the first free thread slot index (`2..MAX_THREADS`).
    pub fn first_free_slot(&self) -> Option<usize> {
        self.threads
            .iter()
            .enumerate()
            .skip(2)
            .find_map(|(idx, slot)| slot.is_none().then_some(idx))
    }

    /// Insert a prepared `Ready` thread at `slot_idx` and enqueue it in its priority bitmask.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_at_slot(
        &mut self,
        slot_idx: usize,
        name: &'static str,
        domain: DomainId,
        owner_domain: DomainId,
        is_user: bool,
        priority: Priority,
        saved_sp: usize,
        kernel_stack_top: u64,
        stack_virt_base: u64,
        stack_pages: usize,
    ) -> Result<ThreadId, SchedError> {
        let Some(slot) = self.threads.get_mut(slot_idx) else {
            return Err(SchedError::ThreadTableFull);
        };
        if slot.is_some() || !(2..MAX_THREADS).contains(&slot_idx) {
            return Err(SchedError::ThreadTableFull);
        }

        let id = ThreadId(slot_idx as u16);
        *slot = Some(ThreadControlBlock {
            id,
            name,
            domain,
            owner_domain,
            is_user,
            base_priority: priority,
            priority,
            state: ThreadState::Ready,
            wake_tick: None,
            quantum_left: priority.default_quantum(),
            saved_sp,
            kernel_stack_top,
            stack_virt_base,
            stack_pages,
            ticks: 0,
            switches: 0,
            last_run_tick: self.total_ticks,
        });
        self.enqueue_ready(slot_idx, priority);
        Ok(id)
    }

    /// Return metadata for the currently executing thread.
    pub fn current_thread(&self) -> &ThreadControlBlock {
        self.threads[self.current]
            .as_ref()
            .expect("current thread slot must exist")
    }

    /// Current monotonic timer tick count.
    pub fn total_ticks(&self) -> u64 {
        self.total_ticks
    }

    /// Return `true` if any active or exited thread still references `domain`.
    pub fn has_domain(&self, domain: DomainId) -> bool {
        self.threads.iter().flatten().any(|t| t.domain == domain)
    }

    /// Block the currently executing thread for `reason` (with optional timer deadline).
    pub fn block_current(
        &mut self,
        reason: WaitReason,
        sleep_ticks: Option<u64>,
    ) -> Result<(), SchedError> {
        if self.current == 0 {
            return Err(SchedError::ProtectedThread);
        }
        let wake_tick = sleep_ticks.map(|dt| self.total_ticks.saturating_add(dt.max(1)));
        if let Some(cur) = self.threads[self.current].as_mut() {
            cur.state = ThreadState::Blocked(reason);
            cur.wake_tick = wake_tick;
        }
        Ok(())
    }

    /// Wake a `Blocked` thread `id`, restoring its base priority for fast response.
    pub fn wake_thread(&mut self, id: ThreadId) -> bool {
        let idx = id.0 as usize;
        if idx >= MAX_THREADS {
            return false;
        }
        let Some(t) = self.threads[idx].as_mut() else {
            return false;
        };
        if !matches!(t.state, ThreadState::Blocked(_)) {
            return false;
        }
        t.state = ThreadState::Ready;
        t.wake_tick = None;
        t.priority = t.base_priority;
        t.quantum_left = t.priority.default_quantum();
        let prio = t.priority;
        self.enqueue_ready(idx, prio);
        true
    }

    /// Mark the current non-system thread as `Exited`.
    pub fn mark_current_exited(&mut self) -> Result<(), SchedError> {
        if self.current < 2 {
            return Err(SchedError::ProtectedThread);
        }
        if let Some(t) = self.threads[self.current].as_mut() {
            t.state = ThreadState::Exited;
            t.wake_tick = None;
        }
        Ok(())
    }

    /// Pop one `Exited` thread record so its stack and domain quota can be reclaimed.
    pub fn take_exited(&mut self) -> Option<ThreadControlBlock> {
        for (idx, slot) in self.threads.iter_mut().enumerate().skip(2) {
            if slot
                .as_ref()
                .is_some_and(|t| t.state == ThreadState::Exited)
                && idx != self.current
            {
                return slot.take();
            }
        }
        None
    }

    /// Preemptive / cooperative trap scheduling step.
    ///
    /// Saves `current_sp` into the outgoing thread and returns the [`ScheduleSwitch`]
    /// metadata for the next thread to resume.
    pub fn schedule_from_trap(&mut self, current_sp: usize, from_timer: bool) -> ScheduleSwitch {
        if from_timer {
            self.total_ticks = self.total_ticks.wrapping_add(1);
            self.wake_expired_timers();
            if self.total_ticks.is_multiple_of(AGING_SCAN_INTERVAL) {
                self.age_starved_threads();
            }
        }

        let cur_idx = self.current;
        let highest_ready = self.highest_ready_band();

        let keep_running = if let Some(cur) = self.threads[cur_idx].as_mut() {
            cur.saved_sp = current_sp;
            if from_timer {
                cur.ticks = cur.ticks.wrapping_add(1);
                cur.last_run_tick = self.total_ticks;
            }

            if cur.state == ThreadState::Running {
                let preempted_by_higher =
                    highest_ready.is_some_and(|band| band < cur.priority as usize);

                if from_timer && cur.quantum_left > 1 && !preempted_by_higher {
                    cur.quantum_left -= 1;
                    true
                } else {
                    if from_timer && cur.quantum_left <= 1 && !preempted_by_higher {
                        // CPU-bound thread burned its quantum without blocking -> demote one band.
                        cur.priority = cur.priority.demote();
                        cur.quantum_left = cur.priority.default_quantum();
                    } else if cur.quantum_left == 0 {
                        cur.quantum_left = cur.priority.default_quantum();
                    }
                    cur.state = ThreadState::Ready;
                    let prio = cur.priority;
                    self.enqueue_ready(cur_idx, prio);
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        if keep_running {
            let cur = self.threads[cur_idx]
                .as_ref()
                .expect("current thread exists");
            return ScheduleSwitch {
                next_sp: current_sp,
                next_domain: cur.domain,
                next_kernel_stack_top: cur.kernel_stack_top,
            };
        }

        let chosen = self
            .pop_next_ready()
            .unwrap_or(if self.idle_ready { 0 } else { cur_idx });
        let next = self.threads[chosen].as_mut().expect("chosen thread exists");
        next.state = ThreadState::Running;
        next.last_run_tick = self.total_ticks;
        if chosen != cur_idx {
            next.switches = next.switches.wrapping_add(1);
            self.context_switches = self.context_switches.wrapping_add(1);
            self.current = chosen;
        }
        ScheduleSwitch {
            next_sp: next.saved_sp,
            next_domain: next.domain,
            next_kernel_stack_top: next.kernel_stack_top,
        }
    }

    /// Copy active thread records into `out` and return populated count.
    pub fn snapshot(&self, out: &mut [Option<ThreadControlBlock>; MAX_THREADS]) -> usize {
        *out = self.threads;
        self.threads.iter().filter(|s| s.is_some()).count()
    }

    /// Return scheduler summary statistics.
    pub fn stats(&self) -> SchedStats {
        let mut runnable_threads = 0usize;
        let mut blocked_threads = 0usize;
        let mut exited_threads = 0usize;
        for (idx, slot) in self.threads.iter().enumerate() {
            let Some(t) = slot.as_ref() else {
                continue;
            };
            if idx == 0 {
                continue; // Don't count synthetic `idle` thread as active workload.
            }
            match t.state {
                ThreadState::Ready | ThreadState::Running => runnable_threads += 1,
                ThreadState::Blocked(_) => blocked_threads += 1,
                ThreadState::Exited => exited_threads += 1,
            }
        }
        SchedStats {
            total_ticks: self.total_ticks,
            context_switches: self.context_switches,
            runnable_threads,
            blocked_threads,
            exited_threads,
        }
    }

    fn enqueue_ready(&mut self, idx: usize, prio: Priority) {
        self.ready_mask[prio as usize] |= 1u32 << idx;
    }

    fn remove_ready(&mut self, idx: usize, prio: Priority) {
        self.ready_mask[prio as usize] &= !(1u32 << idx);
    }

    fn highest_ready_band(&self) -> Option<usize> {
        self.ready_mask.iter().position(|&m| m != 0)
    }

    fn pop_next_ready(&mut self) -> Option<usize> {
        for band in 0..Priority::COUNT {
            let mask = self.ready_mask[band];
            if mask == 0 {
                continue;
            }
            let start = (self.band_cursor[band] as u32 + 1) & 31;
            let rotated = mask.rotate_right(start);
            let idx = ((rotated.trailing_zeros() + start) & 31) as usize;
            self.band_cursor[band] = idx as u8;
            self.ready_mask[band] &= !(1u32 << idx);
            return Some(idx);
        }
        None
    }

    fn wake_expired_timers(&mut self) {
        let now = self.total_ticks;
        for idx in 1..MAX_THREADS {
            let Some(t) = self.threads[idx].as_mut() else {
                continue;
            };
            if t.state == ThreadState::Blocked(WaitReason::Timer)
                && t.wake_tick.is_some_and(|deadline| now >= deadline)
            {
                t.state = ThreadState::Ready;
                t.wake_tick = None;
                t.priority = t.base_priority;
                t.quantum_left = t.priority.default_quantum();
                let prio = t.priority;
                self.enqueue_ready(idx, prio);
            }
        }
    }

    fn age_starved_threads(&mut self) {
        let now = self.total_ticks;
        for idx in 1..MAX_THREADS {
            let Some(t) = self.threads[idx].as_mut() else {
                continue;
            };
            if t.state == ThreadState::Ready
                && (t.priority as u8) > (t.base_priority as u8)
                && now.saturating_sub(t.last_run_tick) >= AGING_INTERVAL_TICKS
            {
                let old_prio = t.priority;
                let new_prio = match old_prio {
                    Priority::Background => Priority::Normal,
                    Priority::Normal => Priority::Interactive,
                    other => other,
                };
                if new_prio != old_prio {
                    t.priority = new_prio;
                    t.quantum_left = new_prio.default_quantum();
                    self.remove_ready(idx, old_prio);
                    self.enqueue_ready(idx, new_prio);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_preemption_sleep_and_idle_fallback() {
        let mut sched = Scheduler::new();
        sched.init_idle(0x0100);
        assert_eq!(sched.current_thread().id, ThreadId(1));

        // Spawn a Background worker.
        let slot_bg = sched.first_free_slot().unwrap();
        let bg = sched
            .insert_at_slot(
                slot_bg,
                "bg-worker",
                DomainId(1),
                DomainId(0),
                false,
                Priority::Background,
                0x2000,
                0xE000,
                0xA000,
                4,
            )
            .unwrap();

        // Kernel monitor (`Interactive`) sleeps for 2 ticks -> switches to `bg-worker` (not idle!).
        sched.block_current(WaitReason::Timer, Some(2)).unwrap();
        let sw = sched.schedule_from_trap(0x1111, false);
        assert_eq!(sw.next_sp, 0x2000);
        assert_eq!(sw.next_kernel_stack_top, 0xE000);
        assert_eq!(sched.current_thread().id, bg);

        // Tick 1: `bg-worker` stays running (Background quantum = 8 ticks).
        let sw = sched.schedule_from_trap(0x2100, true);
        assert_eq!(sw.next_sp, 0x2100);
        assert_eq!(sched.current_thread().id, bg);

        // Tick 2: `kernel-monitor` timer expires -> immediately preempts `bg-worker`!
        let sw = sched.schedule_from_trap(0x2200, true);
        assert_eq!(sw.next_sp, 0x1111);
        assert_eq!(sched.current_thread().id, ThreadId(1));

        // Now block both `kernel-monitor` (Io) and let `bg-worker` exit -> CPU falls back to `idle`!
        sched.block_current(WaitReason::Io, None).unwrap();
        let sw = sched.schedule_from_trap(0x1222, false);
        assert_eq!(sw.next_sp, 0x2200);
        assert_eq!(sched.current_thread().id, bg);

        sched.mark_current_exited().unwrap();
        let sw = sched.schedule_from_trap(0x2300, false);
        assert_eq!(sw.next_sp, 0x0100);
        assert_eq!(sched.current_thread().id, ThreadId(0));

        // Wake `kernel-monitor` -> preempts `idle` immediately!
        assert!(sched.wake_thread(ThreadId(1)));
        let sw = sched.schedule_from_trap(0x0120, true);
        assert_eq!(sw.next_sp, 0x1222);
        assert_eq!(sched.current_thread().id, ThreadId(1));

        let reclaimed = sched.take_exited().unwrap();
        assert_eq!(reclaimed.id, bg);
        assert_eq!(reclaimed.owner_domain, DomainId(0));
    }

    #[test]
    fn quantum_exhaustion_demotes_cpu_hog_and_aging_recovers() {
        let mut sched = Scheduler::new();
        sched.init_idle(0x0100);

        let slot = sched.first_free_slot().unwrap();
        let hog = sched
            .insert_at_slot(
                slot,
                "cpu-hog",
                DomainId(1),
                DomainId(0),
                false,
                Priority::Normal,
                0x3000,
                0xF000,
                0xB000,
                4,
            )
            .unwrap();

        // Block monitor so hog runs.
        sched.block_current(WaitReason::Io, None).unwrap();
        let _ = sched.schedule_from_trap(0x1000, false);
        assert_eq!(sched.current_thread().id, hog);
        assert_eq!(sched.current_thread().priority, Priority::Normal);

        // Burn Normal quantum (4 ticks) -> demotes to Background.
        for _ in 0..4 {
            let _ = sched.schedule_from_trap(0x3000, true);
        }
        assert_eq!(sched.current_thread().priority, Priority::Background);

        // Wake interactive monitor -> hog goes Ready in Background band.
        sched.wake_thread(ThreadId(1));
        let _ = sched.schedule_from_trap(0x3000, false);
        assert_eq!(sched.current_thread().id, ThreadId(1));

        // Keep an interactive workload active (simulating repeated I/O wakeups) while hog waits.
        for _ in 0..(AGING_INTERVAL_TICKS + AGING_SCAN_INTERVAL) {
            sched.block_current(WaitReason::Io, None).unwrap();
            assert!(sched.wake_thread(ThreadId(1)));
            let _ = sched.schedule_from_trap(0x1000, true);
            assert_eq!(sched.current_thread().id, ThreadId(1));
        }

        let mut snap = [None; MAX_THREADS];
        let _ = sched.snapshot(&mut snap);
        assert_eq!(snap[slot].unwrap().priority, Priority::Normal);
    }
}
