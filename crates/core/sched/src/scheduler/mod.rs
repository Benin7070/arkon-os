//! SMP-safe O(1) 4-band priority-bitmask preemptive thread scheduler.

mod maintenance;

use hal::isolation::DomainId;
use hal::task::{MAX_CPUS, Priority, ThreadId, ThreadState, WaitReason};

use crate::types::{
    AGING_SCAN_INTERVAL, MAX_THREADS, MONITOR_SLOT, SchedError, ScheduleSwitch, ThreadControlBlock,
    WORKLOAD_START,
};

/// Fixed-capacity `O(1)` 4-band priority preemptive scheduler supporting up to [`MAX_CPUS`] cores.
pub struct Scheduler {
    pub(super) threads: [Option<ThreadControlBlock>; MAX_THREADS],
    pub(super) ready_mask: [u64; Priority::COUNT],
    pub(super) band_cursor: [u8; Priority::COUNT],
    pub(super) current: [usize; MAX_CPUS],
    pub(super) idle_ready: [bool; MAX_CPUS],
    pub(super) switching_out: [Option<usize>; MAX_CPUS],
    pub(super) pending_ready: [Option<(usize, Priority)>; MAX_CPUS],
    pub(super) total_ticks: u64,
    pub(super) context_switches: u64,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    pub const fn new() -> Self {
        let mut threads = [None; MAX_THREADS];
        let mut c = 0usize;
        while c < MAX_CPUS {
            threads[c] = Some(ThreadControlBlock::idle_slot(c));
            c += 1;
        }
        threads[MONITOR_SLOT] = Some(ThreadControlBlock::monitor_slot());

        let mut current = [0usize; MAX_CPUS];
        current[0] = MONITOR_SLOT;
        let mut k = 1usize;
        while k < MAX_CPUS {
            current[k] = k;
            k += 1;
        }

        Self {
            threads,
            ready_mask: [0; Priority::COUNT],
            band_cursor: [63; Priority::COUNT],
            current,
            idle_ready: [false; MAX_CPUS],
            switching_out: [None; MAX_CPUS],
            pending_ready: [None; MAX_CPUS],
            total_ticks: 0,
            context_switches: 0,
        }
    }

    pub fn init_idle(&mut self, saved_sp: usize) {
        self.init_idle_on(0, saved_sp);
    }

    pub fn init_idle_on(&mut self, cpu_id: usize, saved_sp: usize) {
        if cpu_id >= MAX_CPUS {
            return;
        }
        if let Some(idle) = self.threads[cpu_id].as_mut() {
            idle.saved_sp = saved_sp;
            idle.state = if cpu_id == 0 {
                ThreadState::Ready
            } else {
                ThreadState::Running
            };
            self.idle_ready[cpu_id] = true;
        }
    }

    pub fn first_free_slot(&self) -> Option<usize> {
        self.threads
            .iter()
            .enumerate()
            .skip(WORKLOAD_START)
            .find_map(|(idx, slot)| slot.is_none().then_some(idx))
    }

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
        if slot.is_some() || !(WORKLOAD_START..MAX_THREADS).contains(&slot_idx) {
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

    pub fn current_thread(&self) -> &ThreadControlBlock {
        self.current_thread_on(0)
    }

    pub fn current_thread_on(&self, cpu_id: usize) -> &ThreadControlBlock {
        let slot = self.current.get(cpu_id).copied().unwrap_or(0);
        self.threads[slot]
            .as_ref()
            .expect("current thread slot must exist")
    }

    pub fn total_ticks(&self) -> u64 {
        self.total_ticks
    }

    pub fn has_domain(&self, domain: DomainId) -> bool {
        self.threads.iter().flatten().any(|t| t.domain == domain)
    }

    pub fn block_current(
        &mut self,
        reason: WaitReason,
        sleep_ticks: Option<u64>,
    ) -> Result<(), SchedError> {
        self.block_current_on(0, reason, sleep_ticks)
    }

    pub fn block_current_on(
        &mut self,
        cpu_id: usize,
        reason: WaitReason,
        sleep_ticks: Option<u64>,
    ) -> Result<(), SchedError> {
        let cur_idx = self.current.get(cpu_id).copied().unwrap_or(0);
        if cur_idx < MAX_CPUS {
            return Err(SchedError::ProtectedThread);
        }
        let wake_tick = sleep_ticks.map(|dt| self.total_ticks.saturating_add(dt.max(1)));
        if let Some(cur) = self.threads[cur_idx].as_mut() {
            cur.state = ThreadState::Blocked(reason);
            cur.wake_tick = wake_tick;
        }
        Ok(())
    }

    pub fn wake_thread(&mut self, id: ThreadId) -> bool {
        let idx = id.0 as usize;
        if !(MAX_CPUS..MAX_THREADS).contains(&idx) {
            return false;
        }
        let is_current = self.current.contains(&idx);
        let switching_cpu = self.switching_out.iter().position(|s| *s == Some(idx));

        let Some(t) = self.threads[idx].as_mut() else {
            return false;
        };
        if !matches!(t.state, ThreadState::Blocked(_)) {
            return false;
        }
        t.wake_tick = None;
        t.priority = t.base_priority;
        t.quantum_left = t.priority.default_quantum();
        let prio = t.priority;

        if is_current {
            // Thread hasn't called `yield_now()` / switched off its stack yet: un-block in-place.
            t.state = ThreadState::Running;
        } else if let Some(cpu) = switching_cpu {
            // CPU `cpu` is in the middle of switching away from `idx`'s stack; defer enqueue.
            t.state = ThreadState::Ready;
            self.pending_ready[cpu] = Some((idx, prio));
        } else {
            t.state = ThreadState::Ready;
            self.enqueue_ready(idx, prio);
        }
        true
    }

    /// Return another online CPU currently running its `idle` thread to nudge via IPI.
    pub fn idle_cpu_to_nudge(&self, caller_cpu: usize) -> Option<usize> {
        (0..MAX_CPUS).find(|&c| c != caller_cpu && self.idle_ready[c] && self.current[c] == c)
    }

    pub fn schedule_from_trap(&mut self, current_sp: usize, from_timer: bool) -> ScheduleSwitch {
        self.schedule_from_trap_on(0, current_sp, from_timer, true)
    }

    /// Preemptive / cooperative trap scheduling step on `cpu_id`.
    ///
    /// When `defer_requeue` is `true` (SMP interrupt return path), outgoing `Ready` workload
    /// threads remain off `ready_mask` until [`Self::finish_switch_on`] runs after hardware `SP`
    /// switches away from the outgoing stack.
    pub fn schedule_from_trap_on(
        &mut self,
        cpu_id: usize,
        current_sp: usize,
        from_timer: bool,
        defer_requeue: bool,
    ) -> ScheduleSwitch {
        let cpu = cpu_id.min(MAX_CPUS - 1);
        self.switching_out[cpu] = None;
        if let Some((p_idx, prio)) = self.pending_ready[cpu].take() {
            self.enqueue_ready(p_idx, prio);
        }

        if from_timer && cpu == 0 {
            self.total_ticks = self.total_ticks.wrapping_add(1);
            self.wake_expired_timers();
            if self.total_ticks.is_multiple_of(AGING_SCAN_INTERVAL) {
                self.age_starved_threads();
            }
        }

        let cur_idx = self.current[cpu];
        let highest_ready = self.highest_ready_band();

        let keep_running = if let Some(cur) = self.threads[cur_idx].as_mut() {
            cur.saved_sp = current_sp;
            if from_timer {
                cur.ticks = cur.ticks.wrapping_add(1);
                cur.last_run_tick = self.total_ticks;
            }
            if cur_idx == cpu {
                false // Idle core immediately picks up newly arrived work if any.
            } else if cur.state == ThreadState::Running {
                let preempted_by_higher =
                    highest_ready.is_some_and(|band| band < cur.priority as usize);

                if from_timer && cur.quantum_left > 1 && !preempted_by_higher {
                    cur.quantum_left -= 1;
                    true
                } else {
                    if from_timer && cur.quantum_left <= 1 && !preempted_by_higher {
                        cur.priority = cur.priority.demote();
                        cur.quantum_left = cur.priority.default_quantum();
                    } else if cur.quantum_left == 0 {
                        cur.quantum_left = cur.priority.default_quantum();
                    }
                    cur.state = ThreadState::Ready;
                    let prio = cur.priority;
                    if defer_requeue {
                        self.pending_ready[cpu] = Some((cur_idx, prio));
                    } else {
                        self.enqueue_ready(cur_idx, prio);
                    }
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        if keep_running {
            let cur = self.threads[cur_idx].as_ref().expect("current exists");
            return ScheduleSwitch {
                next_sp: current_sp,
                next_domain: cur.domain,
                next_kernel_stack_top: cur.kernel_stack_top,
            };
        }

        let chosen =
            self.pop_next_ready()
                .unwrap_or(if self.idle_ready[cpu] { cpu } else { cur_idx });
        if cur_idx == cpu
            && chosen != cpu
            && let Some(idle) = self.threads[cpu].as_mut()
        {
            idle.state = ThreadState::Ready;
        }
        let next = self.threads[chosen].as_mut().expect("chosen exists");
        next.state = ThreadState::Running;
        next.last_run_tick = self.total_ticks;
        if chosen != cur_idx {
            next.switches = next.switches.wrapping_add(1);
            self.context_switches = self.context_switches.wrapping_add(1);
            self.current[cpu] = chosen;
            if defer_requeue {
                self.switching_out[cpu] = Some(cur_idx);
            }
        }
        ScheduleSwitch {
            next_sp: next.saved_sp,
            next_domain: next.domain,
            next_kernel_stack_top: next.kernel_stack_top,
        }
    }

    /// Re-enqueue an outgoing `Ready` thread once `cpu_id` has switched onto the incoming stack.
    pub fn finish_switch_on(&mut self, cpu_id: usize) {
        if let Some(slot) = self.switching_out.get_mut(cpu_id) {
            *slot = None;
        }
        if let Some((idx, prio)) = self.pending_ready.get_mut(cpu_id).and_then(|s| s.take()) {
            self.enqueue_ready(idx, prio);
        }
    }
}
