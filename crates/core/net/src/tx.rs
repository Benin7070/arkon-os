//! Egress path and per-domain UDP socket management for [`NetStack`].

use hal::isolation::DomainId;
use hal::net::MAX_ETH_FRAME;

use crate::stack::{DNS_LOCAL_PORT, NetStack, SOCKET_QUEUE_CAP, UDP_MAX_PAYLOAD};
use crate::udp_dns::{build_dns_query, write_udp};
use crate::wire::{
    ETH_HDR_LEN, ICMP_ECHO_REQUEST, IP_PROTO_ICMP, IP_PROTO_UDP, IPV4_MIN_HDR, write_icmp_echo,
};

impl NetStack {
    pub fn send_icmp_ping(
        &mut self,
        dst_ip: [u8; 4],
        seq: u16,
        tx: &mut impl FnMut(&[u8]) -> bool,
    ) -> bool {
        self.last_ping = None;
        let mut frame = [0u8; MAX_ETH_FRAME];
        let payload = *b"arkon-os-ping!!";
        let Some(icmp_len) = write_icmp_echo(
            &mut frame[ETH_HDR_LEN + IPV4_MIN_HDR..],
            ICMP_ECHO_REQUEST,
            0x414B,
            seq,
            &payload,
        ) else {
            return false;
        };
        self.send_ipv4_packet(dst_ip, IP_PROTO_ICMP, icmp_len, &mut frame, tx)
    }

    pub fn take_ping_reply(&mut self, from_ip: [u8; 4], seq: u16) -> bool {
        if self.last_ping == Some((from_ip, seq)) {
            self.last_ping = None;
            true
        } else {
            false
        }
    }

    pub fn send_dns_query(
        &mut self,
        txid: u16,
        host: &str,
        tx: &mut impl FnMut(&[u8]) -> bool,
    ) -> bool {
        self.last_dns = None;
        let mut dns_buf = [0u8; 256];
        let Some(dns_len) = build_dns_query(&mut dns_buf, txid, host) else {
            return false;
        };
        let mut frame = [0u8; MAX_ETH_FRAME];
        let Some(udp_len) = write_udp(
            &mut frame[ETH_HDR_LEN + IPV4_MIN_HDR..],
            self.cfg.ip,
            self.cfg.dns,
            DNS_LOCAL_PORT,
            53,
            &dns_buf[..dns_len],
        ) else {
            return false;
        };
        self.send_ipv4_packet(self.cfg.dns, IP_PROTO_UDP, udp_len, &mut frame, tx)
    }

    pub fn take_dns_reply(&mut self, txid: u16) -> Option<[u8; 4]> {
        if let Some((id, ip)) = self.last_dns
            && id == txid
        {
            self.last_dns = None;
            return Some(ip);
        }
        None
    }

    pub fn bind_udp(&mut self, owner: DomainId, req_port: u16) -> Option<u32> {
        let port = if req_port == 0 {
            let p = self.next_ephemeral;
            self.next_ephemeral = if p == u16::MAX { 49152 } else { p + 1 };
            p
        } else {
            req_port
        };
        if port == DNS_LOCAL_PORT || self.sockets.iter().any(|s| s.used && s.local_port == port) {
            return None;
        }
        for (idx, slot) in self.sockets.iter_mut().enumerate() {
            if !slot.used {
                slot.used = true;
                slot.owner = owner;
                slot.local_port = port;
                slot.head = 0;
                slot.tail = 0;
                slot.len = 0;
                return Some(idx as u32);
            }
        }
        None
    }

    pub fn send_udp(
        &mut self,
        owner: DomainId,
        sock: u32,
        dst_ip: [u8; 4],
        dst_port: u16,
        payload: &[u8],
        tx: &mut impl FnMut(&[u8]) -> bool,
    ) -> bool {
        let Some(s) = self
            .sockets
            .get(sock as usize)
            .filter(|s| s.used && s.owner == owner)
        else {
            return false;
        };
        if payload.len() > UDP_MAX_PAYLOAD {
            return false;
        }
        let local_port = s.local_port;
        let mut frame = [0u8; MAX_ETH_FRAME];
        let Some(udp_len) = write_udp(
            &mut frame[ETH_HDR_LEN + IPV4_MIN_HDR..],
            self.cfg.ip,
            dst_ip,
            local_port,
            dst_port,
            payload,
        ) else {
            return false;
        };
        self.send_ipv4_packet(dst_ip, IP_PROTO_UDP, udp_len, &mut frame, tx)
    }

    pub fn recv_udp(
        &mut self,
        owner: DomainId,
        sock: u32,
        out: &mut [u8],
    ) -> Option<([u8; 4], u16, usize)> {
        let s = self
            .sockets
            .get_mut(sock as usize)
            .filter(|s| s.used && s.owner == owner)?;
        if s.len == 0 {
            return None;
        }
        let pkt = &mut s.queue[s.head];
        let copy = (pkt.len as usize).min(out.len());
        out[..copy].copy_from_slice(&pkt.data[..copy]);
        let res = (pkt.src_ip, pkt.src_port, copy);
        pkt.scrub();
        s.head = (s.head + 1) % SOCKET_QUEUE_CAP;
        s.len -= 1;
        Some(res)
    }

    pub fn close_udp(&mut self, owner: DomainId, sock: u32) -> bool {
        let Some(s) = self
            .sockets
            .get_mut(sock as usize)
            .filter(|s| s.used && s.owner == owner)
        else {
            return false;
        };
        s.scrub_all();
        true
    }

    pub fn revoke_domain(&mut self, owner: DomainId) {
        for slot in &mut self.sockets {
            if slot.used && slot.owner == owner {
                slot.scrub_all();
            }
        }
    }
}
