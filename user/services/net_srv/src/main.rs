#![no_std]
#![no_main]

mod handlers;

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use arkon_sdk::{
    EndpointRights, IpcMessage, MAX_ETH_FRAME, NetDeviceInfo, PROT_READ, PROT_WRITE, ipc_close,
    ipc_create, ipc_recv, ipc_send, net_info, println, shm_map, shm_unmap,
};
use hal::isolation::DomainId;
use hal::net_ipc::{
    NET_TAG_ATTACH_SHM, NET_TAG_DETACH, NET_TAG_DNS, NET_TAG_INFO, NET_TAG_PING, NET_TAG_SHUTDOWN,
    NET_TAG_UDP_BIND, NET_TAG_UDP_CLOSE, NET_TAG_UDP_RECV, NET_TAG_UDP_SEND, NetStackInfo,
    decode_udp_sock_op, encode_net_reply,
};
use hal::syscall::{ERR_INVALID_ARG, ERR_IO_FAILED, ERR_IPC_FAILED};
use handlers::{
    ClientSession, MAX_CLIENTS, handle_dns, handle_ping, handle_udp_recv, handle_udp_send, pump_rx,
};
use net::{NetConfig, NetStack};

arkon_sdk::entry!(main);

struct NetState {
    stack: NetStack,
    rx_buf: [u8; MAX_ETH_FRAME],
    sessions: [Option<ClientSession>; MAX_CLIENTS],
    next_txid: u16,
}

impl NetState {
    const fn empty() -> Self {
        Self {
            stack: NetStack::empty(),
            rx_buf: [0; MAX_ETH_FRAME],
            sessions: [None; MAX_CLIENTS],
            next_txid: 0,
        }
    }
}

struct StateSlot {
    claimed: AtomicBool,
    inner: UnsafeCell<NetState>,
}

// SAFETY: Access is serialized by `claimed` atomic flag; `net_srv` claims once on its single thread.
unsafe impl Sync for StateSlot {}

impl StateSlot {
    const fn new() -> Self {
        Self {
            claimed: AtomicBool::new(false),
            inner: UnsafeCell::new(NetState::empty()),
        }
    }

    #[expect(clippy::mut_from_ref)]
    fn claim(&self) -> Option<&mut NetState> {
        self.claimed
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
            .ok()
            .map(|_| unsafe { &mut *self.inner.get() })
    }
}

static STATE: StateSlot = StateSlot::new();

fn main() -> i32 {
    let mut hw = NetDeviceInfo::default();
    let info_rc = net_info(&mut hw);
    if info_rc < 0 {
        println!("[net_srv] no NetIo adapter available ({info_rc})");
        return 1;
    }

    let srv_ep = ipc_create(EndpointRights::all());
    if srv_ep < 0 {
        return 2;
    }
    let srv_handle = srv_ep as u32;

    let mut reg = IpcMessage::zeroed();
    reg.tag = 1;
    reg.transferred_handle = srv_ep as i32;
    if ipc_send(0, &reg) < 0 {
        let _ = ipc_close(srv_handle);
        return 3;
    }
    let _ = ipc_close(0);

    let cfg = NetConfig::qemu_slirp(hw.mac);
    let Some(state) = STATE.claim() else {
        let _ = ipc_close(srv_handle);
        return 4;
    };
    state.stack.configure(cfg, hw.link_up != 0);
    state.next_txid = 0x2001;

    println!(
        "[net_srv] ring 3 network stack ready ip={}.{}.{}.{} gw={}.{}.{}.{} dns={}.{}.{}.{}",
        cfg.ip[0],
        cfg.ip[1],
        cfg.ip[2],
        cfg.ip[3],
        cfg.gateway[0],
        cfg.gateway[1],
        cfg.gateway[2],
        cfg.gateway[3],
        cfg.dns[0],
        cfg.dns[1],
        cfg.dns[2],
        cfg.dns[3],
    );

    loop {
        let mut req = IpcMessage::zeroed();
        if ipc_recv(srv_handle, &mut req) < 0 {
            break;
        }
        pump_rx(&mut state.stack, &mut state.rx_buf);
        if req.tag == NET_TAG_SHUTDOWN {
            if req.transferred_handle >= 0 {
                let _ = ipc_close(req.transferred_handle as u32);
            }
            break;
        }

        let dom = DomainId(req.sender_domain);
        let reply_h = (req.transferred_handle >= 0).then_some(req.transferred_handle as u32);
        let reply = match req.tag {
            NET_TAG_ATTACH_SHM => {
                if let Some(shm_h) = reply_h {
                    let size = req.data[..4]
                        .try_into()
                        .map(u32::from_le_bytes)
                        .unwrap_or(0) as usize;
                    if let Some(slot) = state.sessions.get_mut(dom.0 as usize)
                        && size >= 4096
                    {
                        if let Some(old) = slot.take() {
                            let _ = shm_unmap(old.shm_addr);
                        }
                        let addr = shm_map(shm_h, 0, PROT_READ | PROT_WRITE);
                        if addr > 0 {
                            *slot = Some(ClientSession {
                                shm_addr: addr as u64,
                                shm_len: size,
                            });
                        }
                    }
                    let _ = ipc_close(shm_h);
                }
                continue;
            }
            NET_TAG_DETACH => {
                state.stack.revoke_domain(dom);
                if let Some(slot) = state.sessions.get_mut(dom.0 as usize)
                    && let Some(sess) = slot.take()
                {
                    let _ = shm_unmap(sess.shm_addr);
                }
                if let Some(h) = reply_h {
                    let _ = ipc_close(h);
                }
                continue;
            }
            NET_TAG_INFO => {
                let info = state.stack.info();
                // SAFETY: `NetStackInfo` is plain `#[repr(C)]` POD bytes.
                let bytes = unsafe {
                    core::slice::from_raw_parts(
                        (&info as *const NetStackInfo) as *const u8,
                        core::mem::size_of::<NetStackInfo>(),
                    )
                };
                encode_net_reply(0, bytes)
            }
            NET_TAG_PING => handle_ping(&mut state.stack, &mut state.rx_buf, &req),
            NET_TAG_DNS => handle_dns(
                &mut state.stack,
                &mut state.rx_buf,
                &req,
                &mut state.next_txid,
            ),
            NET_TAG_UDP_BIND => {
                let port = u16::from_le_bytes([req.data[0], req.data[1]]);
                let st = state
                    .stack
                    .bind_udp(dom, port)
                    .map(|id| id as i64)
                    .unwrap_or(ERR_IO_FAILED);
                encode_net_reply(st, &[])
            }
            NET_TAG_UDP_SEND => handle_udp_send(&mut state.stack, &state.sessions, dom, &req),
            NET_TAG_UDP_RECV => handle_udp_recv(
                &mut state.stack,
                &mut state.rx_buf,
                &state.sessions,
                dom,
                &req,
            ),
            NET_TAG_UDP_CLOSE => {
                let st = match decode_udp_sock_op(&req) {
                    Some((sock, _)) if state.stack.close_udp(dom, sock) => 0,
                    _ => ERR_INVALID_ARG,
                };
                encode_net_reply(st, &[])
            }
            _ => encode_net_reply(ERR_IPC_FAILED, &[]),
        };

        if let Some(h) = reply_h {
            let _ = ipc_send(h, &reply);
            let _ = ipc_close(h);
        }
    }

    for slot in &mut state.sessions {
        if let Some(sess) = slot.take() {
            let _ = shm_unmap(sess.shm_addr);
        }
    }
    let _ = ipc_close(srv_handle);
    0
}
