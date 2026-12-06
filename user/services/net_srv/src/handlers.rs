//! IPC request handlers for Ring 3 `net_srv`.

use arkon_sdk::{IpcMessage, MAX_ETH_FRAME, net_recv, net_send, sleep_ms};
use hal::isolation::DomainId;
use hal::net_ipc::{
    decode_dns, decode_ping, decode_udp_send, decode_udp_sock_op, encode_net_reply,
    encode_udp_recv_reply,
};
use hal::syscall::{ERR_INVALID_ARG, ERR_IO_FAILED, ERR_IPC_FAILED};
use net::NetStack;

pub const MAX_CLIENTS: usize = 32;

#[derive(Clone, Copy)]
pub struct ClientSession {
    pub shm_addr: u64,
    pub shm_len: usize,
}

fn send_frame(frame: &[u8]) -> bool {
    net_send(frame) >= 0
}

pub fn pump_rx(stack: &mut NetStack, rx_buf: &mut [u8; MAX_ETH_FRAME]) -> usize {
    let mut count = 0usize;
    for _ in 0..16 {
        let n = net_recv(rx_buf, false);
        if n <= 0 {
            break;
        }
        stack.handle_rx_frame(&rx_buf[..n as usize], &mut send_frame);
        count += 1;
    }
    rx_buf.fill(0);
    count
}

pub fn handle_ping(
    stack: &mut NetStack,
    rx_buf: &mut [u8; MAX_ETH_FRAME],
    req: &IpcMessage,
) -> IpcMessage {
    let Some((dst_ip, seq)) = decode_ping(req) else {
        return encode_net_reply(ERR_INVALID_ARG, &[]);
    };
    if !stack.send_icmp_ping(dst_ip, seq, &mut send_frame) {
        return encode_net_reply(ERR_IO_FAILED, &[]);
    }
    for _ in 0..50 {
        pump_rx(stack, rx_buf);
        if stack.take_ping_reply(dst_ip, seq) {
            return encode_net_reply(0, &[]);
        }
        sleep_ms(10);
    }
    encode_net_reply(ERR_IO_FAILED, &[])
}

pub fn handle_dns(
    stack: &mut NetStack,
    rx_buf: &mut [u8; MAX_ETH_FRAME],
    req: &IpcMessage,
    next_txid: &mut u16,
) -> IpcMessage {
    let Some(host) = decode_dns(req) else {
        return encode_net_reply(ERR_INVALID_ARG, &[]);
    };
    let txid = *next_txid;
    *next_txid = next_txid.wrapping_add(1).max(1);
    if !stack.send_dns_query(txid, host, &mut send_frame) {
        return encode_net_reply(ERR_IO_FAILED, &[]);
    }
    for _ in 0..100 {
        pump_rx(stack, rx_buf);
        if let Some(ip) = stack.take_dns_reply(txid) {
            return encode_net_reply(0, &ip);
        }
        sleep_ms(10);
    }
    encode_net_reply(ERR_IO_FAILED, &[])
}

pub fn handle_udp_send(
    stack: &mut NetStack,
    sessions: &[Option<ClientSession>; MAX_CLIENTS],
    dom: DomainId,
    req: &IpcMessage,
) -> IpcMessage {
    let Some((sock, dst_ip, dst_port, len)) = decode_udp_send(req) else {
        return encode_net_reply(ERR_INVALID_ARG, &[]);
    };
    let Some(sess) = sessions.get(dom.0 as usize).and_then(|s| *s) else {
        return encode_net_reply(ERR_IPC_FAILED, &[]);
    };
    let n = (len as usize).min(sess.shm_len);
    // SAFETY: client mapped RW SHM page attached to this session.
    let data = unsafe { core::slice::from_raw_parts(sess.shm_addr as *const u8, n) };
    if stack.send_udp(dom, sock, dst_ip, dst_port, data, &mut send_frame) {
        encode_net_reply(n as i64, &[])
    } else {
        encode_net_reply(ERR_IO_FAILED, &[])
    }
}

pub fn handle_udp_recv(
    stack: &mut NetStack,
    rx_buf: &mut [u8; MAX_ETH_FRAME],
    sessions: &[Option<ClientSession>; MAX_CLIENTS],
    dom: DomainId,
    req: &IpcMessage,
) -> IpcMessage {
    let Some((sock, timeout_ms)) = decode_udp_sock_op(req) else {
        return encode_net_reply(ERR_INVALID_ARG, &[]);
    };
    let Some(sess) = sessions.get(dom.0 as usize).and_then(|s| *s) else {
        return encode_net_reply(ERR_IPC_FAILED, &[]);
    };
    let max_out = sess.shm_len.min(512);
    let mut tmp = [0u8; 512];
    let rounds = (timeout_ms / 10).clamp(1, 200);
    for _ in 0..rounds {
        pump_rx(stack, rx_buf);
        if let Some((ip, port, n)) = stack.recv_udp(dom, sock, &mut tmp[..max_out]) {
            // SAFETY: `sess.shm_addr` is mapped RW for `sess.shm_len >= n`.
            unsafe {
                core::ptr::copy_nonoverlapping(tmp.as_ptr(), sess.shm_addr as *mut u8, n);
            }
            tmp[..n].fill(0);
            return encode_udp_recv_reply(ip, port, n as u32);
        }
        if timeout_ms == 0 {
            break;
        }
        sleep_ms(10);
    }
    encode_net_reply(ERR_IO_FAILED, &[])
}
