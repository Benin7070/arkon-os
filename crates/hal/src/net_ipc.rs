//! Shared capability-IPC + SHM wire protocol between Ring 3 `net_srv` and network clients.

use core::mem::size_of;

use crate::ipc::{IPC_MAX_DATA, IpcMessage, NO_HANDLE};

/// Shared 4 KiB transfer page attached per `net_srv` client session.
pub const NET_SHM_BYTES: usize = 4096;
/// Maximum simultaneous UDP sockets tracked by `net_srv`.
pub const MAX_NET_SOCKETS: usize = 8;

pub const NET_TAG_ATTACH_SHM: u64 = 1;
pub const NET_TAG_DETACH: u64 = 2;
pub const NET_TAG_INFO: u64 = 3;
pub const NET_TAG_PING: u64 = 4;
pub const NET_TAG_DNS: u64 = 5;
pub const NET_TAG_UDP_BIND: u64 = 6;
pub const NET_TAG_UDP_SEND: u64 = 7;
pub const NET_TAG_UDP_RECV: u64 = 8;
pub const NET_TAG_UDP_CLOSE: u64 = 9;
pub const NET_TAG_SHUTDOWN: u64 = 10;

/// Fixed-layout interface snapshot returned by `NET_TAG_INFO`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct NetStackInfo {
    pub mac: [u8; 6],
    pub link_up: u8,
    pub _pad: u8,
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
    pub rx_packets: u64,
    pub tx_packets: u64,
}

const _: () = assert!(size_of::<NetStackInfo>() <= IPC_MAX_DATA);

/// Encode SHM attachment message for `net_srv`.
pub fn encode_net_attach_shm(shm_size: u32, shm_handle: i32) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = NET_TAG_ATTACH_SHM;
    msg.len = 4;
    msg.data[..4].copy_from_slice(&shm_size.to_le_bytes());
    msg.transferred_handle = shm_handle;
    msg
}

/// Encode `NET_TAG_PING` request (`dst_ip`, `seq`, `reply_handle`).
pub fn encode_ping(dst_ip: [u8; 4], seq: u16, reply_handle: i32) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = NET_TAG_PING;
    msg.len = 6;
    msg.data[0..4].copy_from_slice(&dst_ip);
    msg.data[4..6].copy_from_slice(&seq.to_le_bytes());
    msg.transferred_handle = reply_handle;
    msg
}

pub fn decode_ping(msg: &IpcMessage) -> Option<([u8; 4], u16)> {
    if msg.len < 6 {
        return None;
    }
    let ip = [msg.data[0], msg.data[1], msg.data[2], msg.data[3]];
    let seq = u16::from_le_bytes([msg.data[4], msg.data[5]]);
    Some((ip, seq))
}

/// Encode `NET_TAG_DNS` query with hostname copied inline (`<= 56 B`).
pub fn encode_dns(host: &str, reply_handle: i32) -> Option<IpcMessage> {
    let bytes = host.as_bytes();
    if bytes.is_empty() || bytes.len() > 56 {
        return None;
    }
    let mut msg = IpcMessage::zeroed();
    msg.tag = NET_TAG_DNS;
    msg.len = (4 + bytes.len()) as u32;
    msg.data[..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    msg.data[4..4 + bytes.len()].copy_from_slice(bytes);
    msg.transferred_handle = reply_handle;
    Some(msg)
}

pub fn decode_dns(msg: &IpcMessage) -> Option<&str> {
    if (msg.len as usize) < 4 {
        return None;
    }
    let n = u32::from_le_bytes(msg.data[..4].try_into().ok()?) as usize;
    if 4 + n > msg.len as usize || 4 + n > IPC_MAX_DATA {
        return None;
    }
    core::str::from_utf8(&msg.data[4..4 + n]).ok()
}

pub fn encode_udp_bind(port: u16, reply_handle: i32) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = NET_TAG_UDP_BIND;
    msg.len = 2;
    msg.data[..2].copy_from_slice(&port.to_le_bytes());
    msg.transferred_handle = reply_handle;
    msg
}

/// Encode `NET_TAG_UDP_SEND` (`sock`, `dst_ip`, `dst_port`, `payload_len` read from SHM).
pub fn encode_udp_send(
    sock: u32,
    dst_ip: [u8; 4],
    dst_port: u16,
    len: u32,
    reply_handle: i32,
) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = NET_TAG_UDP_SEND;
    msg.len = 16;
    msg.data[0..4].copy_from_slice(&sock.to_le_bytes());
    msg.data[4..8].copy_from_slice(&dst_ip);
    msg.data[8..10].copy_from_slice(&dst_port.to_le_bytes());
    msg.data[12..16].copy_from_slice(&len.to_le_bytes());
    msg.transferred_handle = reply_handle;
    msg
}

pub fn decode_udp_send(msg: &IpcMessage) -> Option<(u32, [u8; 4], u16, u32)> {
    if msg.len < 16 {
        return None;
    }
    let sock = u32::from_le_bytes(msg.data[0..4].try_into().ok()?);
    let ip = [msg.data[4], msg.data[5], msg.data[6], msg.data[7]];
    let port = u16::from_le_bytes([msg.data[8], msg.data[9]]);
    let len = u32::from_le_bytes(msg.data[12..16].try_into().ok()?);
    Some((sock, ip, port, len))
}

pub fn encode_udp_sock_op(tag: u64, sock: u32, param: u32, reply_handle: i32) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = tag;
    msg.len = 8;
    msg.data[0..4].copy_from_slice(&sock.to_le_bytes());
    msg.data[4..8].copy_from_slice(&param.to_le_bytes());
    msg.transferred_handle = reply_handle;
    msg
}

pub fn decode_udp_sock_op(msg: &IpcMessage) -> Option<(u32, u32)> {
    if msg.len < 8 {
        return None;
    }
    let sock = u32::from_le_bytes(msg.data[0..4].try_into().ok()?);
    let param = u32::from_le_bytes(msg.data[4..8].try_into().ok()?);
    Some((sock, param))
}

/// Encode UDP datagram metadata reply (`src_ip`, `src_port`, `payload_len` in SHM).
pub fn encode_udp_recv_reply(src_ip: [u8; 4], src_port: u16, len: u32) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = 0;
    msg.len = 16;
    msg.data[0..8].copy_from_slice(&(len as i64).to_le_bytes());
    msg.data[8..12].copy_from_slice(&src_ip);
    msg.data[12..14].copy_from_slice(&src_port.to_le_bytes());
    msg
}

pub fn decode_udp_recv_reply(msg: &IpcMessage) -> Option<(Result<usize, i64>, [u8; 4], u16)> {
    if msg.len < 8 {
        return None;
    }
    let status = i64::from_le_bytes(msg.data[0..8].try_into().ok()?);
    if status < 0 {
        return Some((Err(status), [0; 4], 0));
    }
    if msg.len < 14 {
        return None;
    }
    let ip = [msg.data[8], msg.data[9], msg.data[10], msg.data[11]];
    let port = u16::from_le_bytes([msg.data[12], msg.data[13]]);
    Some((Ok(status as usize), ip, port))
}

pub fn encode_net_reply(status: i64, extra: &[u8]) -> IpcMessage {
    let mut msg = IpcMessage::zeroed();
    msg.tag = 0;
    msg.data[..8].copy_from_slice(&status.to_le_bytes());
    let copy = extra.len().min(IPC_MAX_DATA - 8);
    msg.data[8..8 + copy].copy_from_slice(&extra[..copy]);
    msg.len = (8 + copy) as u32;
    msg.transferred_handle = NO_HANDLE;
    msg
}

pub fn decode_net_status(msg: &IpcMessage) -> Option<i64> {
    if (msg.len as usize) < 8 {
        return None;
    }
    Some(i64::from_le_bytes(msg.data[..8].try_into().ok()?))
}
