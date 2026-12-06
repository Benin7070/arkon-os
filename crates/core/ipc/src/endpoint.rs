//! Fixed-capacity capability IPC endpoints and per-domain handle tables.

use hal::ipc::{EndpointRights, IPC_MAX_DATA, IPC_MAX_SHM_PAGES, IpcMessage, NO_HANDLE};
use hal::isolation::DomainId;
use hal::mem::PhysFrame;
use hal::task::ThreadId;

use crate::shm::{ShmDrop, ShmId, ShmTable};

pub const MAX_ENDPOINTS: usize = 32;
pub const MAX_DOMAINS: usize = 32;
pub const MAX_HANDLES_PER_DOMAIN: usize = 16;
pub const QUEUE_CAP: usize = 8;
pub const MAX_WAITERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct EndpointId(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct HandleId(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcError {
    InvalidHandle,
    PermissionDenied,
    InvalidDomain,
    EndpointTableFull,
    HandleTableFull,
    MessageTooLarge,
    PeerClosed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    Sent { wake_receiver: Option<ThreadId> },
    WouldBlock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvOutcome {
    Received {
        msg: IpcMessage,
        wake_sender: Option<ThreadId>,
    },
    WouldBlock,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IpcStats {
    pub active_endpoints: usize,
    pub active_shm: usize,
    pub messages_sent: u64,
    pub messages_received: u64,
}

pub type ShmReleaseList = [Option<ShmDrop>; MAX_HANDLES_PER_DOMAIN];

#[derive(Clone, Copy)]
enum HandleTarget {
    Endpoint(EndpointId),
    Shm(ShmId),
}

#[derive(Clone, Copy)]
struct HandleEntry {
    target: HandleTarget,
    rights: EndpointRights,
}

#[derive(Clone, Copy)]
struct QueuedMessage {
    msg: IpcMessage,
    granted: Option<HandleEntry>,
}

impl QueuedMessage {
    const fn empty() -> Self {
        Self {
            msg: IpcMessage::zeroed(),
            granted: None,
        }
    }

    fn scrub(&mut self) {
        self.msg = IpcMessage::zeroed();
        self.granted = None;
    }
}

#[derive(Clone, Copy)]
struct WaitQueue {
    slots: [Option<ThreadId>; MAX_WAITERS],
}

impl WaitQueue {
    const fn empty() -> Self {
        Self {
            slots: [None; MAX_WAITERS],
        }
    }

    fn push(&mut self, tid: ThreadId) {
        if self.slots.contains(&Some(tid)) {
            return;
        }
        if let Some(slot) = self.slots.iter_mut().find(|s| s.is_none()) {
            *slot = Some(tid);
        }
    }

    fn pop(&mut self) -> Option<ThreadId> {
        for slot in &mut self.slots {
            if let Some(tid) = slot.take() {
                return Some(tid);
            }
        }
        None
    }
}

#[derive(Clone, Copy)]
struct Endpoint {
    ref_count: u16,
    queue: [QueuedMessage; QUEUE_CAP],
    head: usize,
    tail: usize,
    len: usize,
    send_waiters: WaitQueue,
    recv_waiters: WaitQueue,
}

impl Endpoint {
    const fn new() -> Self {
        Self {
            ref_count: 0,
            queue: [QueuedMessage::empty(); QUEUE_CAP],
            head: 0,
            tail: 0,
            len: 0,
            send_waiters: WaitQueue::empty(),
            recv_waiters: WaitQueue::empty(),
        }
    }
}

/// Fixed-capacity global capability table unifying IPC endpoints and shared memory (`Shm`) objects.
pub struct IpcTable {
    endpoints: [Option<Endpoint>; MAX_ENDPOINTS],
    handles: [[Option<HandleEntry>; MAX_HANDLES_PER_DOMAIN]; MAX_DOMAINS],
    shm: ShmTable,
    messages_sent: u64,
    messages_received: u64,
}

impl Default for IpcTable {
    fn default() -> Self {
        Self::new()
    }
}

impl IpcTable {
    pub const fn new() -> Self {
        Self {
            endpoints: [None; MAX_ENDPOINTS],
            handles: [[None; MAX_HANDLES_PER_DOMAIN]; MAX_DOMAINS],
            shm: ShmTable::new(),
            messages_sent: 0,
            messages_received: 0,
        }
    }

    pub fn create_endpoint(
        &mut self,
        owner: DomainId,
        rights: EndpointRights,
    ) -> Result<HandleId, IpcError> {
        if (owner.0 as usize) >= MAX_DOMAINS {
            return Err(IpcError::InvalidDomain);
        }
        let ep_idx = self
            .endpoints
            .iter()
            .position(|s| s.is_none())
            .ok_or(IpcError::EndpointTableFull)?;

        let ep_id = EndpointId(ep_idx as u16);
        let mut ep = Endpoint::new();
        ep.ref_count = 1;
        self.endpoints[ep_idx] = Some(ep);

        match self.insert_handle(
            owner,
            HandleEntry {
                target: HandleTarget::Endpoint(ep_id),
                rights,
            },
        ) {
            Ok(h) => Ok(h),
            Err(err) => {
                self.endpoints[ep_idx] = None;
                Err(err)
            }
        }
    }

    pub fn create_shm(
        &mut self,
        owner: DomainId,
        owner_gen: u32,
        pages: &[PhysFrame],
        rights: EndpointRights,
    ) -> Result<HandleId, IpcError> {
        if (owner.0 as usize) >= MAX_DOMAINS {
            return Err(IpcError::InvalidDomain);
        }
        let shm_id = self
            .shm
            .insert(owner, owner_gen, pages)
            .ok_or(IpcError::EndpointTableFull)?;
        match self.insert_handle(
            owner,
            HandleEntry {
                target: HandleTarget::Shm(shm_id),
                rights,
            },
        ) {
            Ok(h) => Ok(h),
            Err(err) => {
                let _ = self.shm.release_handle_ref(shm_id);
                Err(err)
            }
        }
    }

    pub fn acquire_shm_mapping(
        &mut self,
        domain: DomainId,
        handle: HandleId,
        required_rights: EndpointRights,
    ) -> Result<(ShmId, usize, [PhysFrame; IPC_MAX_SHM_PAGES]), IpcError> {
        let entry = self.lookup_handle(domain, handle)?;
        if !entry.rights.has(required_rights) {
            return Err(IpcError::PermissionDenied);
        }
        let HandleTarget::Shm(shm_id) = entry.target else {
            return Err(IpcError::InvalidHandle);
        };
        let (pages, frames) = self
            .shm
            .acquire_mapping(shm_id)
            .ok_or(IpcError::InvalidHandle)?;
        Ok((shm_id, pages, frames))
    }

    pub fn release_shm_mapping(&mut self, shm_id: ShmId) -> Option<ShmDrop> {
        self.shm.release_mapping(shm_id)
    }

    pub fn grant_handle(
        &mut self,
        from: DomainId,
        src_handle: HandleId,
        to: DomainId,
        mask: EndpointRights,
    ) -> Result<HandleId, IpcError> {
        if (to.0 as usize) >= MAX_DOMAINS {
            return Err(IpcError::InvalidDomain);
        }
        let entry = self.lookup_handle(from, src_handle)?;
        if !entry.rights.has(EndpointRights::GRANT) {
            return Err(IpcError::PermissionDenied);
        }
        let attenuated = HandleEntry {
            target: entry.target,
            rights: entry.rights.intersect(mask),
        };
        let new_handle = self.insert_handle(to, attenuated)?;
        self.inc_target_ref(entry.target);
        Ok(new_handle)
    }

    pub fn try_send(
        &mut self,
        sender_domain: DomainId,
        caller: ThreadId,
        handle: HandleId,
        mut msg: IpcMessage,
    ) -> Result<SendOutcome, IpcError> {
        if (msg.len as usize) > IPC_MAX_DATA {
            return Err(IpcError::MessageTooLarge);
        }
        let entry = self.lookup_handle(sender_domain, handle)?;
        if !entry.rights.has(EndpointRights::SEND) {
            return Err(IpcError::PermissionDenied);
        }
        let HandleTarget::Endpoint(ep_id) = entry.target else {
            return Err(IpcError::InvalidHandle);
        };

        let granted = if msg.transferred_handle != NO_HANDLE {
            if !entry.rights.has(EndpointRights::GRANT) {
                return Err(IpcError::PermissionDenied);
            }
            let Ok(h_idx) = u16::try_from(msg.transferred_handle) else {
                return Err(IpcError::InvalidHandle);
            };
            Some(self.lookup_handle(sender_domain, HandleId(h_idx))?)
        } else {
            None
        };

        let ep_idx = ep_id.0 as usize;
        let Some(ep) = self.endpoints.get_mut(ep_idx).and_then(|s| s.as_mut()) else {
            return Err(IpcError::PeerClosed);
        };
        if ep.len >= QUEUE_CAP {
            ep.send_waiters.push(caller);
            return Ok(SendOutcome::WouldBlock);
        }

        msg.sender_domain = sender_domain.0;
        msg._pad = [0; 6];
        msg.data[(msg.len as usize)..].fill(0);
        msg.transferred_handle = NO_HANDLE;

        if let Some(g) = granted {
            self.inc_target_ref(g.target);
        }

        let ep = self.endpoints[ep_idx].as_mut().expect("endpoint verified");
        let tail = ep.tail;
        ep.queue[tail] = QueuedMessage { msg, granted };
        ep.tail = (tail + 1) % QUEUE_CAP;
        ep.len += 1;
        self.messages_sent = self.messages_sent.saturating_add(1);

        Ok(SendOutcome::Sent {
            wake_receiver: ep.recv_waiters.pop(),
        })
    }

    pub fn try_recv(
        &mut self,
        receiver_domain: DomainId,
        caller: ThreadId,
        handle: HandleId,
        on_shm_drop: &mut impl FnMut(ShmDrop),
    ) -> Result<RecvOutcome, IpcError> {
        self.try_recv_opt(receiver_domain, caller, handle, true, on_shm_drop)
    }

    /// Receive an IPC message; when `wait_if_empty` is `false`, returns `WouldBlock` without registering a waiter.
    pub fn try_recv_opt(
        &mut self,
        receiver_domain: DomainId,
        caller: ThreadId,
        handle: HandleId,
        wait_if_empty: bool,
        on_shm_drop: &mut impl FnMut(ShmDrop),
    ) -> Result<RecvOutcome, IpcError> {
        let entry = self.lookup_handle(receiver_domain, handle)?;
        if !entry.rights.has(EndpointRights::RECV) {
            return Err(IpcError::PermissionDenied);
        }
        let HandleTarget::Endpoint(ep_id) = entry.target else {
            return Err(IpcError::InvalidHandle);
        };

        let ep_idx = ep_id.0 as usize;
        let Some(ep) = self.endpoints.get_mut(ep_idx).and_then(|s| s.as_mut()) else {
            return Err(IpcError::PeerClosed);
        };
        if ep.len == 0 {
            if wait_if_empty {
                ep.recv_waiters.push(caller);
            }
            return Ok(RecvOutcome::WouldBlock);
        }

        let head = ep.head;
        let queued = ep.queue[head];
        ep.queue[head].scrub();
        ep.head = (head + 1) % QUEUE_CAP;
        ep.len -= 1;
        let wake_sender = ep.send_waiters.pop();
        self.messages_received = self.messages_received.saturating_add(1);

        let mut out_msg = queued.msg;
        if let Some(g) = queued.granted {
            match self.insert_handle(receiver_domain, g) {
                Ok(new_h) => out_msg.transferred_handle = new_h.0 as i32,
                Err(_) => {
                    self.release_target(g.target, &mut [], &mut 0, on_shm_drop);
                    out_msg.transferred_handle = NO_HANDLE;
                }
            }
        }

        Ok(RecvOutcome::Received {
            msg: out_msg,
            wake_sender,
        })
    }

    pub fn close_handle(
        &mut self,
        domain: DomainId,
        handle: HandleId,
        on_shm_drop: &mut impl FnMut(ShmDrop),
    ) -> Result<[Option<ThreadId>; MAX_WAITERS * 2], IpcError> {
        let dom_idx = domain.0 as usize;
        let h_idx = handle.0 as usize;
        if dom_idx >= MAX_DOMAINS {
            return Err(IpcError::InvalidDomain);
        }
        if h_idx >= MAX_HANDLES_PER_DOMAIN {
            return Err(IpcError::InvalidHandle);
        }
        let entry = self.handles[dom_idx][h_idx]
            .take()
            .ok_or(IpcError::InvalidHandle)?;

        let mut wake = [None; MAX_WAITERS * 2];
        let mut wake_len = 0usize;
        self.release_target(entry.target, &mut wake, &mut wake_len, on_shm_drop);
        Ok(wake)
    }

    pub fn revoke_domain(
        &mut self,
        domain: DomainId,
        on_shm_drop: &mut impl FnMut(ShmDrop),
    ) -> [Option<ThreadId>; MAX_WAITERS * 2] {
        let mut wake = [None; MAX_WAITERS * 2];
        let mut wake_len = 0usize;
        let dom_idx = domain.0 as usize;
        if dom_idx >= MAX_DOMAINS {
            return wake;
        }
        for h_idx in 0..MAX_HANDLES_PER_DOMAIN {
            let Some(entry) = self.handles[dom_idx][h_idx].take() else {
                continue;
            };
            self.release_target(entry.target, &mut wake, &mut wake_len, on_shm_drop);
        }
        wake
    }

    pub fn stats(&self) -> IpcStats {
        IpcStats {
            active_endpoints: self.endpoints.iter().filter(|s| s.is_some()).count(),
            active_shm: self.shm.active_count(),
            messages_sent: self.messages_sent,
            messages_received: self.messages_received,
        }
    }

    fn lookup_handle(&self, domain: DomainId, handle: HandleId) -> Result<HandleEntry, IpcError> {
        let dom_idx = domain.0 as usize;
        let h_idx = handle.0 as usize;
        if dom_idx >= MAX_DOMAINS {
            return Err(IpcError::InvalidDomain);
        }
        if h_idx >= MAX_HANDLES_PER_DOMAIN {
            return Err(IpcError::InvalidHandle);
        }
        self.handles[dom_idx][h_idx].ok_or(IpcError::InvalidHandle)
    }

    fn insert_handle(
        &mut self,
        domain: DomainId,
        entry: HandleEntry,
    ) -> Result<HandleId, IpcError> {
        let dom_idx = domain.0 as usize;
        if dom_idx >= MAX_DOMAINS {
            return Err(IpcError::InvalidDomain);
        }
        for (idx, slot) in self.handles[dom_idx].iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(entry);
                return Ok(HandleId(idx as u16));
            }
        }
        Err(IpcError::HandleTableFull)
    }

    fn inc_target_ref(&mut self, target: HandleTarget) {
        match target {
            HandleTarget::Endpoint(ep_id) => {
                if let Some(ep) = self
                    .endpoints
                    .get_mut(ep_id.0 as usize)
                    .and_then(|s| s.as_mut())
                {
                    ep.ref_count = ep.ref_count.saturating_add(1);
                }
            }
            HandleTarget::Shm(shm_id) => self.shm.add_handle_ref(shm_id),
        }
    }

    fn release_target(
        &mut self,
        target: HandleTarget,
        wake: &mut [Option<ThreadId>],
        wake_len: &mut usize,
        on_shm_drop: &mut impl FnMut(ShmDrop),
    ) {
        match target {
            HandleTarget::Shm(shm_id) => {
                if let Some(drop_frames) = self.shm.release_handle_ref(shm_id) {
                    on_shm_drop(drop_frames);
                }
            }
            HandleTarget::Endpoint(ep_id) => {
                let ep_idx = ep_id.0 as usize;
                let Some(ep) = self.endpoints.get_mut(ep_idx).and_then(|s| s.as_mut()) else {
                    return;
                };
                ep.ref_count = ep.ref_count.saturating_sub(1);
                if ep.ref_count > 0 {
                    return;
                }
                while let Some(tid) = ep.recv_waiters.pop() {
                    if *wake_len < wake.len() {
                        wake[*wake_len] = Some(tid);
                        *wake_len += 1;
                    }
                }
                while let Some(tid) = ep.send_waiters.pop() {
                    if *wake_len < wake.len() {
                        wake[*wake_len] = Some(tid);
                        *wake_len += 1;
                    }
                }
                let mut granted_to_drop = [None; QUEUE_CAP];
                for (i, slot) in ep.queue.iter_mut().enumerate() {
                    granted_to_drop[i] = slot.granted.map(|g| g.target);
                    slot.scrub();
                }
                self.endpoints[ep_idx] = None;
                for g_target in granted_to_drop.into_iter().flatten() {
                    self.release_target(g_target, wake, wake_len, on_shm_drop);
                }
            }
        }
    }
}
