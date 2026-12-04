//! Scheduler queue bitmask operations, thread reaping, snapshots, and timer/aging scans.

use hal::task::{MAX_CPUS, Priority, ThreadState, WaitReason};

use crate::types::{
    AGING_INTERVAL_TICKS, MAX_THREADS, MONITOR_SLOT, SchedError, SchedStats, ThreadControlBlock,
    WORKLOAD_START,
};

use super::Scheduler;

impl Scheduler {
    pub fn mark_current_exited(&mut self) -> Result<(), SchedError> {
        self.mark_current_exited_on(0)
    }

    pub fn mark_current_exited_on(&mut self, cpu_id: usize) -> Result<(), SchedError> {
        let cur_idx = self.current.get(cpu_id).copied().unwrap_or(0);
        if cur_idx <= MONITOR_SLOT {
            return Err(SchedError::ProtectedThread);
        }
        if let Some(t) = self.threads[cur_idx].as_mut() {
            t.state = ThreadState::Exited;
            t.wake_tick = None;
        }
        Ok(())
    }

    pub fn take_exited(&mut self) -> Option<ThreadControlBlock> {
        for (idx, slot) in self.threads.iter_mut().enumerate().skip(WORKLOAD_START) {
            let running_anywhere = self.current.contains(&idx);
            let switching_anywhere = self.switching_out.contains(&Some(idx));
            let pending_anywhere = self
                .pending_ready
                .iter()
                .any(|p| p.is_some_and(|(p_idx, _)| p_idx == idx));
            if !running_anywhere
                && !switching_anywhere
                && !pending_anywhere
                && slot
                    .as_ref()
                    .is_some_and(|t| t.state == ThreadState::Exited)
            {
                return slot.take();
            }
        }
        None
    }

    pub fn snapshot(&self, out: &mut [Option<ThreadControlBlock>; MAX_THREADS]) -> usize {
        *out = self.threads;
        self.threads.iter().filter(|s| s.is_some()).count()
    }

    pub fn stats(&self) -> SchedStats {
        let mut runnable_threads = 0usize;
        let mut blocked_threads = 0usize;
        let mut exited_threads = 0usize;
        for (idx, slot) in self.threads.iter().enumerate() {
            let Some(t) = slot.as_ref() else {
                continue;
            };
            if idx < MAX_CPUS {
                continue;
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

    pub(super) fn enqueue_ready(&mut self, idx: usize, prio: Priority) {
        self.ready_mask[prio as usize] |= 1u64 << idx;
    }

    pub(super) fn remove_ready(&mut self, idx: usize, prio: Priority) {
        self.ready_mask[prio as usize] &= !(1u64 << idx);
    }

    pub(super) fn highest_ready_band(&self) -> Option<usize> {
        self.ready_mask.iter().position(|&m| m != 0)
    }

    pub(super) fn pop_next_ready(&mut self) -> Option<usize> {
        for band in 0..Priority::COUNT {
            let mask = self.ready_mask[band];
            if mask == 0 {
                continue;
            }
            let start = (self.band_cursor[band] as u32 + 1) & 63;
            let rotated = mask.rotate_right(start);
            let idx = ((rotated.trailing_zeros() + start) & 63) as usize;
            self.band_cursor[band] = idx as u8;
            self.ready_mask[band] &= !(1u64 << idx);
            return Some(idx);
        }
        None
    }

    pub(super) fn wake_expired_timers(&mut self) {
        let now = self.total_ticks;
        for idx in MAX_CPUS..MAX_THREADS {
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

    pub(super) fn age_starved_threads(&mut self) {
        let now = self.total_ticks;
        for idx in MAX_CPUS..MAX_THREADS {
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
