//! Ergonomic Ring 3 SHM + IPC client for communicating with `net_srv`.

use hal::ipc::{EndpointRights, IpcMessage, NO_HANDLE};
use hal::net_ipc::{
    NET_SHM_BYTES, NET_TAG_DETACH, NET_TAG_INFO, NET_TAG_SHUTDOWN, NET_TAG_UDP_CLOSE,
    NET_TAG_UDP_RECV, NetStackInfo, decode_net_status, decode_udp_recv_reply, encode_dns,
    encode_net_attach_shm, encode_ping, encode_udp_bind, encode_udp_send, encode_udp_sock_op,
};
use hal::syscall::{ERR_INVALID_ARG, ERR_IPC_FAILED, PROT_READ, PROT_WRITE};

use crate::{ipc_close, ipc_create, ipc_recv, ipc_send, shm_create, shm_map, shm_unmap};

/// Parse a dotted-decimal IPv4 string (`a.b.c.d`) cleanly without allocation.
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut count = 0usize;
    for part in s.trim().split('.') {
        if count >= 4 {
            return None;
        }
        out[count] = part.parse::<u8>().ok()?;
        count += 1;
    }
    (count == 4).then_some(out)
}

pub struct NetClient {
    net_handle: u32,
    reply_ep: u32,
    shm_addr: u64,
    shm_len: usize,
    shut_down: bool,
}

impl NetClient {
    pub fn endpoint(&self) -> u32 {
        self.net_handle
    }

    /// Connect to `net_srv` and attach a shared 4 KiB transfer page.
    pub fn connect(net_handle: u32) -> Result<Self, i64> {
        let reply_ep = ipc_create(EndpointRights::all());
        if reply_ep < 0 {
            return Err(reply_ep);
        }
        let shm_h = shm_create(NET_SHM_BYTES, EndpointRights::all());
        if shm_h < 0 {
            let _ = ipc_close(reply_ep as u32);
            return Err(shm_h);
        }
        let shm_addr = shm_map(shm_h as u32, 0, PROT_READ | PROT_WRITE);
        if shm_addr < 0 {
            let _ = ipc_close(shm_h as u32);
            let _ = ipc_close(reply_ep as u32);
            return Err(shm_addr);
        }

        let attach = encode_net_attach_shm(NET_SHM_BYTES as u32, shm_h as i32);
        let rc = ipc_send(net_handle, &attach);
        let _ = ipc_close(shm_h as u32);
        if rc < 0 {
            let _ = shm_unmap(shm_addr as u64);
            let _ = ipc_close(reply_ep as u32);
            return Err(rc);
        }

        Ok(Self {
            net_handle,
            reply_ep: reply_ep as u32,
            shm_addr: shm_addr as u64,
            shm_len: NET_SHM_BYTES,
            shut_down: false,
        })
    }

    pub fn info(&self) -> Result<NetStackInfo, i64> {
        let mut req = IpcMessage::zeroed();
        req.tag = NET_TAG_INFO;
        req.transferred_handle = self.reply_ep as i32;
        let rc = ipc_send(self.net_handle, &req);
        if rc < 0 {
            return Err(rc);
        }
        let mut rep = IpcMessage::zeroed();
        let n = ipc_recv(self.reply_ep, &mut rep);
        if n < 0 {
            return Err(n);
        }
        let status = decode_net_status(&rep).ok_or(ERR_IPC_FAILED)?;
        if status < 0 || (rep.len as usize) < 8 + core::mem::size_of::<NetStackInfo>() {
            return Err(status);
        }
        // SAFETY: `rep.data[8..]` carries packed `NetStackInfo`.
        Ok(unsafe { (rep.data[8..].as_ptr() as *const NetStackInfo).read_unaligned() })
    }

    pub fn ping(&self, dst_ip: [u8; 4], seq: u16) -> Result<(), i64> {
        let req = encode_ping(dst_ip, seq, self.reply_ep as i32);
        let rep = self.roundtrip(&req)?;
        let st = decode_net_status(&rep).ok_or(ERR_IPC_FAILED)?;
        if st < 0 { Err(st) } else { Ok(()) }
    }

    pub fn dns_lookup(&self, host: &str) -> Result<[u8; 4], i64> {
        let req = encode_dns(host, self.reply_ep as i32).ok_or(ERR_INVALID_ARG)?;
        let rep = self.roundtrip(&req)?;
        let st = decode_net_status(&rep).ok_or(ERR_IPC_FAILED)?;
        if st < 0 || (rep.len as usize) < 12 {
            return Err(if st < 0 { st } else { ERR_IPC_FAILED });
        }
        Ok([rep.data[8], rep.data[9], rep.data[10], rep.data[11]])
    }

    pub fn udp_bind(&self, port: u16) -> Result<u32, i64> {
        let req = encode_udp_bind(port, self.reply_ep as i32);
        let rep = self.roundtrip(&req)?;
        let st = decode_net_status(&rep).ok_or(ERR_IPC_FAILED)?;
        if st < 0 { Err(st) } else { Ok(st as u32) }
    }

    pub fn udp_sendto(
        &self,
        sock: u32,
        dst_ip: [u8; 4],
        dst_port: u16,
        data: &[u8],
    ) -> Result<usize, i64> {
        if data.len() > self.shm_len {
            return Err(ERR_INVALID_ARG);
        }
        // SAFETY: client mapped RW SHM buffer of `shm_len` bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), self.shm_addr as *mut u8, data.len());
        }
        let req = encode_udp_send(
            sock,
            dst_ip,
            dst_port,
            data.len() as u32,
            self.reply_ep as i32,
        );
        let rep = self.roundtrip(&req)?;
        let st = decode_net_status(&rep).ok_or(ERR_IPC_FAILED)?;
        if st < 0 { Err(st) } else { Ok(st as usize) }
    }

    pub fn udp_recvfrom(
        &self,
        sock: u32,
        out: &mut [u8],
        timeout_ms: u32,
    ) -> Result<(usize, [u8; 4], u16), i64> {
        let cap = out.len().min(self.shm_len) as u32;
        let _ = cap;
        let req = encode_udp_sock_op(NET_TAG_UDP_RECV, sock, timeout_ms, self.reply_ep as i32);
        let rep = self.roundtrip(&req)?;
        let (status, ip, port) = decode_udp_recv_reply(&rep).ok_or(ERR_IPC_FAILED)?;
        let n = status?.min(out.len());
        // SAFETY: server copied incoming payload into mapped SHM window.
        unsafe {
            core::ptr::copy_nonoverlapping(self.shm_addr as *const u8, out.as_mut_ptr(), n);
        }
        Ok((n, ip, port))
    }

    pub fn udp_close(&self, sock: u32) -> Result<(), i64> {
        let req = encode_udp_sock_op(NET_TAG_UDP_CLOSE, sock, 0, self.reply_ep as i32);
        let rep = self.roundtrip(&req)?;
        let st = decode_net_status(&rep).ok_or(ERR_IPC_FAILED)?;
        if st < 0 { Err(st) } else { Ok(()) }
    }

    pub fn shutdown_server(&mut self) -> Result<(), i64> {
        if self.shut_down {
            return Ok(());
        }
        let mut msg = IpcMessage::zeroed();
        msg.tag = NET_TAG_SHUTDOWN;
        msg.transferred_handle = NO_HANDLE;
        let rc = ipc_send(self.net_handle, &msg);
        if rc == 0 {
            self.shut_down = true;
            Ok(())
        } else {
            Err(rc)
        }
    }

    fn roundtrip(&self, req: &IpcMessage) -> Result<IpcMessage, i64> {
        let rc = ipc_send(self.net_handle, req);
        if rc < 0 {
            return Err(rc);
        }
        let mut rep = IpcMessage::zeroed();
        let n = ipc_recv(self.reply_ep, &mut rep);
        if n < 0 { Err(n) } else { Ok(rep) }
    }
}

impl Drop for NetClient {
    fn drop(&mut self) {
        if !self.shut_down {
            let mut msg = IpcMessage::zeroed();
            msg.tag = NET_TAG_DETACH;
            msg.transferred_handle = NO_HANDLE;
            let _ = ipc_send(self.net_handle, &msg);
        }
        let _ = shm_unmap(self.shm_addr);
        let _ = ipc_close(self.reply_ep);
    }
}
