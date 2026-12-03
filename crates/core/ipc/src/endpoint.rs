//! Fixed-capacity capability IPC endpoints and per-domain handle tables.

use hal::ipc::{EndpointRights, IPC_MAX_DATA, IpcMessage, NO_HANDLE};
use hal::isolation::DomainId;
use hal::task::ThreadId;

/// Maximum number of concurrent IPC endpoints system-wide.
pub const MAX_ENDPOINTS: usize = 32;
/// Maximum number of domain capability tables (matches `sched::MAX_DOMAINS`).
pub const MAX_DOMAINS: usize = 32;
/// Maximum capability handles held per domain.
pub const MAX_HANDLES_PER_DOMAIN: usize = 16;
/// Bounded ring-buffer depth per endpoint.
pub const QUEUE_CAP: usize = 8;
/// Maximum blocked waiter slots per direction on an endpoint.
const MAX_WAITERS: usize = 4;

/// Internal kernel identifier for an IPC endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct EndpointId(pub u16);

/// Domain-local capability handle index (`0..MAX_HANDLES_PER_DOMAIN`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct HandleId(pub u16);

/// Errors returned by IPC table operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcError {
    /// Handle index is invalid or not present in this domain's table.
    InvalidHandle,
    /// Handle lacks the required `SEND`, `RECV`, or `GRANT` right.
    PermissionDenied,
    /// Domain ID is out of range.
    InvalidDomain,
    /// System endpoint table is full.
    EndpointTableFull,
    /// Target domain's handle table is full.
    HandleTableFull,
    /// Message payload length exceeded [`IPC_MAX_DATA`].
    MessageTooLarge,
    /// Endpoint has been closed / has no remaining peers.
    PeerClosed,
}

/// Outcome of a non-blocking send attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    /// Message enqueued; wake the returned waiting receiver thread if present.
    Sent { wake_receiver: Option<ThreadId> },
    /// Endpoint ring buffer is full; `caller` was recorded in send waiters.
    WouldBlock,
}

/// Outcome of a non-blocking receive attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvOutcome {
    /// Message dequeued; wake the returned waiting sender thread if present.
    Received {
        msg: IpcMessage,
        wake_sender: Option<ThreadId>,
    },
    /// Endpoint ring buffer is empty; `caller` was recorded in receive waiters.
    WouldBlock,
}

/// System-wide IPC telemetry counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IpcStats {
    /// Number of currently live endpoints.
    pub active_endpoints: usize,
    /// Total messages sent across all endpoints.
    pub messages_sent: u64,
    /// Total messages received across all endpoints.
    pub messages_received: u64,
}

#[derive(Clone, Copy)]
struct HandleEntry {
    endpoint: EndpointId,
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

/// Fixed-capacity global IPC endpoint and per-domain capability handle table.
pub struct IpcTable {
    endpoints: [Option<Endpoint>; MAX_ENDPOINTS],
    handles: [[Option<HandleEntry>; MAX_HANDLES_PER_DOMAIN]; MAX_DOMAINS],
    messages_sent: u64,
    messages_received: u64,
}

impl Default for IpcTable {
    fn default() -> Self {
        Self::new()
    }
}

impl IpcTable {
    /// Construct an empty IPC table.
    pub const fn new() -> Self {
        Self {
            endpoints: [None; MAX_ENDPOINTS],
            handles: [[None; MAX_HANDLES_PER_DOMAIN]; MAX_DOMAINS],
            messages_sent: 0,
            messages_received: 0,
        }
    }

    /// Create a new endpoint and grant a handle with `rights` to `owner`.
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
                endpoint: ep_id,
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

    /// Mint an attenuated copy of `src_handle` in `from` and install it into `to`.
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
            endpoint: entry.endpoint,
            rights: entry.rights.intersect(mask),
        };
        let new_handle = self.insert_handle(to, attenuated)?;
        if let Some(ep) = self
            .endpoints
            .get_mut(entry.endpoint.0 as usize)
            .and_then(|s| s.as_mut())
        {
            ep.ref_count = ep.ref_count.saturating_add(1);
        }
        Ok(new_handle)
    }

    /// Attempt to send `msg` through `handle` owned by `sender_domain` (`caller` is recorded on `WouldBlock`).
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

        let granted = if msg.transferred_handle != NO_HANDLE {
            if !entry.rights.has(EndpointRights::GRANT) {
                return Err(IpcError::PermissionDenied);
            }
            let Ok(h_idx) = u16::try_from(msg.transferred_handle) else {
                return Err(IpcError::InvalidHandle);
            };
            let target_entry = self.lookup_handle(sender_domain, HandleId(h_idx))?;
            Some(target_entry)
        } else {
            None
        };

        let ep_idx = entry.endpoint.0 as usize;
        let Some(ep) = self.endpoints.get_mut(ep_idx).and_then(|s| s.as_mut()) else {
            return Err(IpcError::PeerClosed);
        };

        if ep.len >= QUEUE_CAP {
            ep.send_waiters.push(caller);
            return Ok(SendOutcome::WouldBlock);
        }

        // Kernel stamps authentic sender domain and clears unused trailing payload bytes.
        msg.sender_domain = sender_domain.0;
        msg._pad = [0; 6];
        let used_len = msg.len as usize;
        msg.data[used_len..].fill(0);
        msg.transferred_handle = NO_HANDLE;

        if let Some(g) = granted
            && let Some(g_ep) = self
                .endpoints
                .get_mut(g.endpoint.0 as usize)
                .and_then(|s| s.as_mut())
        {
            g_ep.ref_count = g_ep.ref_count.saturating_add(1);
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

    /// Attempt to receive a message from `handle` owned by `receiver_domain`.
    pub fn try_recv(
        &mut self,
        receiver_domain: DomainId,
        caller: ThreadId,
        handle: HandleId,
    ) -> Result<RecvOutcome, IpcError> {
        let entry = self.lookup_handle(receiver_domain, handle)?;
        if !entry.rights.has(EndpointRights::RECV) {
            return Err(IpcError::PermissionDenied);
        }

        let ep_idx = entry.endpoint.0 as usize;
        let Some(ep) = self.endpoints.get_mut(ep_idx).and_then(|s| s.as_mut()) else {
            return Err(IpcError::PeerClosed);
        };

        if ep.len == 0 {
            ep.recv_waiters.push(caller);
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
                    self.release_endpoint_ref(g.endpoint);
                    out_msg.transferred_handle = NO_HANDLE;
                }
            }
        }

        Ok(RecvOutcome::Received {
            msg: out_msg,
            wake_sender,
        })
    }

    /// Close a single IPC `handle` owned by `domain`, returning any blocked peer threads to wake.
    pub fn close_handle(
        &mut self,
        domain: DomainId,
        handle: HandleId,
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
        self.collect_and_release(entry.endpoint, &mut wake, &mut wake_len);
        Ok(wake)
    }

    /// Close all IPC handles held by `domain`, returning any blocked peer threads to wake.
    pub fn revoke_domain(&mut self, domain: DomainId) -> [Option<ThreadId>; MAX_WAITERS * 2] {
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
            self.collect_and_release(entry.endpoint, &mut wake, &mut wake_len);
        }
        wake
    }

    /// Return global IPC statistics.
    pub fn stats(&self) -> IpcStats {
        IpcStats {
            active_endpoints: self.endpoints.iter().filter(|s| s.is_some()).count(),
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

    fn release_endpoint_ref(&mut self, ep_id: EndpointId) {
        let mut dummy = [None; MAX_WAITERS * 2];
        let mut dummy_len = 0usize;
        self.collect_and_release(ep_id, &mut dummy, &mut dummy_len);
    }

    fn collect_and_release(
        &mut self,
        ep_id: EndpointId,
        wake: &mut [Option<ThreadId>],
        wake_len: &mut usize,
    ) {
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

        // Scrub all queued messages and drop any in-flight granted endpoints.
        let mut granted_to_drop = [None; QUEUE_CAP];
        for (i, slot) in ep.queue.iter_mut().enumerate() {
            granted_to_drop[i] = slot.granted.map(|g| g.endpoint);
            slot.scrub();
        }
        self.endpoints[ep_idx] = None;

        for g_ep in granted_to_drop.into_iter().flatten() {
            self.collect_and_release(g_ep, wake, wake_len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_rights_attenuation_and_forged_handle_rejection() {
        let mut ipc = IpcTable::new();
        let srv_dom = DomainId(1);
        let cli_dom = DomainId(2);
        let rogue_dom = DomainId(3);

        let srv_handle = ipc
            .create_endpoint(srv_dom, EndpointRights::all())
            .expect("endpoint created");

        // Grant SEND-only attenuated handle to client.
        let cli_send = ipc
            .grant_handle(srv_dom, srv_handle, cli_dom, EndpointRights::SEND)
            .expect("grant send handle");

        // Client cannot receive on a SEND-only handle.
        assert_eq!(
            ipc.try_recv(cli_dom, ThreadId(2), cli_send),
            Err(IpcError::PermissionDenied)
        );
        // Client cannot re-grant without GRANT right.
        assert_eq!(
            ipc.grant_handle(cli_dom, cli_send, rogue_dom, EndpointRights::SEND),
            Err(IpcError::PermissionDenied)
        );
        // Rogue domain guessing HandleId(0) is rejected.
        assert_eq!(
            ipc.try_send(rogue_dom, ThreadId(3), HandleId(0), IpcMessage::zeroed()),
            Err(IpcError::InvalidHandle)
        );

        let mut ping = IpcMessage::zeroed();
        ping.tag = 42;
        ping.len = 4;
        ping.data[..4].copy_from_slice(b"ping");
        // Attempted sender spoofing must be overwritten by kernel with real sender_domain.
        ping.sender_domain = 999;

        assert_eq!(
            ipc.try_send(cli_dom, ThreadId(2), cli_send, ping),
            Ok(SendOutcome::Sent {
                wake_receiver: None
            })
        );

        let RecvOutcome::Received { msg, .. } = ipc
            .try_recv(srv_dom, ThreadId(1), srv_handle)
            .expect("recv succeeds")
        else {
            panic!("expected message");
        };
        assert_eq!(msg.tag, 42);
        assert_eq!(msg.len, 4);
        assert_eq!(&msg.data[..4], b"ping");
        assert_eq!(msg.sender_domain, cli_dom.0);
    }

    #[test]
    fn bounded_queue_blocks_and_wakes_waiters_and_cleans_up_on_revoke() {
        let mut ipc = IpcTable::new();
        let d1 = DomainId(1);
        let d2 = DomainId(2);
        let h1 = ipc.create_endpoint(d1, EndpointRights::all()).unwrap();
        let h2 = ipc.grant_handle(d1, h1, d2, EndpointRights::SEND).unwrap();

        // Empty recv records waiter.
        assert_eq!(
            ipc.try_recv(d1, ThreadId(10), h1),
            Ok(RecvOutcome::WouldBlock)
        );
        // Next send wakes waiting receiver.
        assert_eq!(
            ipc.try_send(d2, ThreadId(20), h2, IpcMessage::zeroed()),
            Ok(SendOutcome::Sent {
                wake_receiver: Some(ThreadId(10))
            })
        );

        // Drain the 1 queued message, then fill queue to QUEUE_CAP.
        assert!(matches!(
            ipc.try_recv(d1, ThreadId(10), h1),
            Ok(RecvOutcome::Received { .. })
        ));
        for _ in 0..QUEUE_CAP {
            assert!(matches!(
                ipc.try_send(d2, ThreadId(20), h2, IpcMessage::zeroed()),
                Ok(SendOutcome::Sent { .. })
            ));
        }
        // Next send blocks.
        assert_eq!(
            ipc.try_send(d2, ThreadId(20), h2, IpcMessage::zeroed()),
            Ok(SendOutcome::WouldBlock)
        );

        // Receiving wakes blocked sender.
        let mut expected = IpcMessage::zeroed();
        expected.sender_domain = d2.0;
        assert_eq!(
            ipc.try_recv(d1, ThreadId(10), h1),
            Ok(RecvOutcome::Received {
                msg: expected,
                wake_sender: Some(ThreadId(20)),
            })
        );

        // Revoking both domains frees and scrubs the endpoint.
        ipc.revoke_domain(d1);
        assert_eq!(ipc.stats().active_endpoints, 1);
        ipc.revoke_domain(d2);
        assert_eq!(ipc.stats().active_endpoints, 0);
    }

    #[test]
    fn closes_handle_and_transfers_capability_in_message() {
        let mut ipc = IpcTable::new();
        let d1 = DomainId(1);
        let d2 = DomainId(2);
        let broker_1 = ipc.create_endpoint(d1, EndpointRights::all()).unwrap();
        let broker_2 = ipc
            .grant_handle(d1, broker_1, d2, EndpointRights::all())
            .unwrap();
        let priv_2 = ipc.create_endpoint(d2, EndpointRights::all()).unwrap();

        let mut msg = IpcMessage::zeroed();
        msg.tag = 7;
        msg.transferred_handle = priv_2.0 as i32;
        assert!(matches!(
            ipc.try_send(d2, ThreadId(2), broker_2, msg),
            Ok(SendOutcome::Sent { .. })
        ));

        let RecvOutcome::Received { msg: got, .. } =
            ipc.try_recv(d1, ThreadId(1), broker_1).unwrap()
        else {
            panic!("expected message");
        };
        assert_eq!(got.tag, 7);
        assert!(got.transferred_handle >= 0);

        let transferred = HandleId(got.transferred_handle as u16);
        assert_eq!(ipc.stats().active_endpoints, 2);
        ipc.close_handle(d1, broker_1).unwrap();
        ipc.close_handle(d2, broker_2).unwrap();
        ipc.close_handle(d1, transferred).unwrap();
        ipc.close_handle(d2, priv_2).unwrap();
        assert_eq!(ipc.stats().active_endpoints, 0);
    }
}
