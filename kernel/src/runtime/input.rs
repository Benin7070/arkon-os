//! Interrupt-driven console input ring buffer bridging PS/2 keyboard and COM1 serial.

use hal::Platform;
use hal::task::ThreadId;

use crate::CurrentPlatform;

use super::{IrqLock, tasking};

const RING_CAP: usize = 128;

struct InputState {
    buf: [u8; RING_CAP],
    head: usize,
    tail: usize,
    len: usize,
    waiter: Option<ThreadId>,
}

impl InputState {
    const fn new() -> Self {
        Self {
            buf: [0; RING_CAP],
            head: 0,
            tail: 0,
            len: 0,
            waiter: None,
        }
    }

    fn push(&mut self, byte: u8) {
        if self.len == RING_CAP {
            self.head = (self.head + 1) % RING_CAP;
            self.len -= 1;
        }
        self.buf[self.tail] = byte;
        self.tail = (self.tail + 1) % RING_CAP;
        self.len += 1;
    }

    fn pop(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let b = self.buf[self.head];
        self.head = (self.head + 1) % RING_CAP;
        self.len -= 1;
        Some(b)
    }
}

static INPUT: IrqLock<InputState> = IrqLock::new(InputState::new());

/// Enqueue decoded input bytes from an IRQ handler and wake any blocked console reader.
pub fn push_input_bytes(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let waiter = INPUT.with(|st| {
        for &b in bytes {
            st.push(b);
        }
        st.waiter.take()
    });
    if let Some(tid) = waiter {
        tasking::wake_thread_and_nudge(tid);
    }
}

/// Pop up to `out.len()` buffered console bytes, optionally blocking on `WaitReason::Io`.
pub fn read_input_bytes(out: &mut [u8], blocking: bool) -> usize {
    if out.is_empty() {
        return 0;
    }
    loop {
        super::drain_serial_input();

        let (count, waiter_armed) = INPUT.with(|st| {
            let mut n = 0usize;
            while n < out.len() {
                let Some(b) = st.pop() else {
                    break;
                };
                out[n] = b;
                n += 1;
            }
            if n == 0 && blocking {
                st.waiter = Some(tasking::current_thread_id());
                tasking::block_current_io_locked();
                (0, true)
            } else {
                (n, false)
            }
        });

        if count > 0 || !waiter_armed {
            return count;
        }
        CurrentPlatform::yield_now();
        INPUT.with(|st| {
            if st.waiter == Some(tasking::current_thread_id()) {
                st.waiter = None;
            }
        });
    }
}

/// Non-blocking single-byte pop for the kernel debug monitor (`arkon> `).
pub fn try_pop_input_byte() -> Option<u8> {
    super::drain_serial_input();
    INPUT.with(InputState::pop)
}
