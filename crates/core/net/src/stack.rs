//! Bounded, zero-allocation network protocol stack with ARP, ICMP, UDP sockets, and DNS.

use hal::isolation::DomainId;
use hal::net::MAX_ETH_FRAME;
use hal::net_ipc::{MAX_NET_SOCKETS, NetStackInfo};

use crate::wire::{
    ARP_OP_REQUEST, ETH_HDR_LEN, ETHERTYPE_IPV4, IPV4_MIN_HDR, build_arp, write_eth, write_ipv4_hdr,
};

pub(crate) const ARP_CACHE_SIZE: usize = 8;
pub(crate) const SOCKET_QUEUE_CAP: usize = 4;
pub(crate) const UDP_MAX_PAYLOAD: usize = 512;
pub(crate) const DNS_LOCAL_PORT: u16 = 53000;

#[derive(Debug, Clone, Copy)]
pub struct NetConfig {
    pub mac: [u8; 6],
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
}

impl NetConfig {
    /// Zero-initialized config suitable for static `.bss` placement.
    pub const fn zeroed() -> Self {
        Self {
            mac: [0; 6],
            ip: [0; 4],
            mask: [0; 4],
            gateway: [0; 4],
            dns: [0; 4],
        }
    }

    /// Default QEMU user-mode SLIRP configuration with NIC `mac`.
    pub const fn qemu_slirp(mac: [u8; 6]) -> Self {
        Self {
            mac,
            ip: [10, 0, 2, 15],
            mask: [255, 255, 255, 0],
            gateway: [10, 0, 2, 2],
            dns: [10, 0, 2, 3],
        }
    }
}

#[derive(Clone, Copy)]
struct ArpEntry {
    valid: bool,
    ip: [u8; 4],
    mac: [u8; 6],
}

impl ArpEntry {
    const fn empty() -> Self {
        Self {
            valid: false,
            ip: [0; 4],
            mac: [0; 6],
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct UdpPacket {
    pub src_ip: [u8; 4],
    pub src_port: u16,
    pub len: u16,
    pub data: [u8; UDP_MAX_PAYLOAD],
}

impl UdpPacket {
    const fn empty() -> Self {
        Self {
            src_ip: [0; 4],
            src_port: 0,
            len: 0,
            data: [0; UDP_MAX_PAYLOAD],
        }
    }

    pub(crate) fn scrub(&mut self) {
        self.data.fill(0);
        self.len = 0;
        self.src_port = 0;
        self.src_ip = [0; 4];
    }
}

#[derive(Clone, Copy)]
pub(crate) struct UdpSocket {
    pub used: bool,
    pub owner: DomainId,
    pub local_port: u16,
    pub head: usize,
    pub tail: usize,
    pub len: usize,
    pub queue: [UdpPacket; SOCKET_QUEUE_CAP],
}

impl UdpSocket {
    const fn empty() -> Self {
        Self {
            used: false,
            owner: DomainId(0),
            local_port: 0,
            head: 0,
            tail: 0,
            len: 0,
            queue: [UdpPacket::empty(); SOCKET_QUEUE_CAP],
        }
    }

    pub(crate) fn scrub_all(&mut self) {
        for p in &mut self.queue {
            p.scrub();
        }
        self.used = false;
        self.owner = DomainId(0);
        self.local_port = 0;
        self.head = 0;
        self.tail = 0;
        self.len = 0;
    }
}

/// Zero-allocation network stack processing raw Ethernet RX/TX frames.
pub struct NetStack {
    pub(crate) cfg: NetConfig,
    link_up: bool,
    arp: [ArpEntry; ARP_CACHE_SIZE],
    arp_cursor: usize,
    pub(crate) sockets: [UdpSocket; MAX_NET_SOCKETS],
    pub(crate) ip_id: u16,
    pub(crate) next_ephemeral: u16,
    pub(crate) last_ping: Option<([u8; 4], u16)>,
    pub(crate) last_dns: Option<(u16, [u8; 4])>,
    pub(crate) pending_next_hop: Option<[u8; 4]>,
    pub(crate) pending_frame: [u8; MAX_ETH_FRAME],
    pub(crate) pending_len: usize,
    pub rx_packets: u64,
    pub tx_packets: u64,
}

impl NetStack {
    /// Zeroed `.bss`-friendly network stack instance; call `configure()` before use.
    pub const fn empty() -> Self {
        Self {
            cfg: NetConfig::zeroed(),
            link_up: false,
            arp: [ArpEntry::empty(); ARP_CACHE_SIZE],
            arp_cursor: 0,
            sockets: [UdpSocket::empty(); MAX_NET_SOCKETS],
            ip_id: 0,
            next_ephemeral: 0,
            last_ping: None,
            last_dns: None,
            pending_next_hop: None,
            pending_frame: [0; MAX_ETH_FRAME],
            pending_len: 0,
            rx_packets: 0,
            tx_packets: 0,
        }
    }

    /// Configure an existing `NetStack` instance in place (avoiding large stack copies).
    pub fn configure(&mut self, cfg: NetConfig, link_up: bool) {
        self.cfg = cfg;
        self.link_up = link_up;
        self.ip_id = 1;
        self.next_ephemeral = 49152;
    }

    pub const fn new(cfg: NetConfig, link_up: bool) -> Self {
        Self {
            cfg,
            link_up,
            arp: [ArpEntry::empty(); ARP_CACHE_SIZE],
            arp_cursor: 0,
            sockets: [UdpSocket::empty(); MAX_NET_SOCKETS],
            ip_id: 1,
            next_ephemeral: 49152,
            last_ping: None,
            last_dns: None,
            pending_next_hop: None,
            pending_frame: [0; MAX_ETH_FRAME],
            pending_len: 0,
            rx_packets: 0,
            tx_packets: 0,
        }
    }

    pub fn config(&self) -> NetConfig {
        self.cfg
    }

    pub fn info(&self) -> NetStackInfo {
        NetStackInfo {
            mac: self.cfg.mac,
            link_up: u8::from(self.link_up),
            _pad: 0,
            ip: self.cfg.ip,
            mask: self.cfg.mask,
            gateway: self.cfg.gateway,
            dns: self.cfg.dns,
            rx_packets: self.rx_packets,
            tx_packets: self.tx_packets,
        }
    }

    pub fn seed_arp(&mut self, ip: [u8; 4], mac: [u8; 6]) {
        for entry in &mut self.arp {
            if entry.valid && entry.ip == ip {
                entry.mac = mac;
                return;
            }
        }
        let slot = self.arp_cursor % ARP_CACHE_SIZE;
        self.arp_cursor = self.arp_cursor.wrapping_add(1);
        self.arp[slot] = ArpEntry {
            valid: true,
            ip,
            mac,
        };
    }

    pub fn lookup_arp(&self, ip: [u8; 4]) -> Option<[u8; 6]> {
        self.arp
            .iter()
            .find(|e| e.valid && e.ip == ip)
            .map(|e| e.mac)
    }

    pub(crate) fn route_next_hop(&self, dst: [u8; 4]) -> [u8; 4] {
        for i in 0..4 {
            if (dst[i] & self.cfg.mask[i]) != (self.cfg.ip[i] & self.cfg.mask[i]) {
                return self.cfg.gateway;
            }
        }
        dst
    }

    /// Transmit an IPv4 frame to `dst_ip`, queueing once for ARP resolution if uncached.
    pub(crate) fn send_ipv4_packet(
        &mut self,
        dst_ip: [u8; 4],
        proto: u8,
        payload_len: usize,
        frame_buf: &mut [u8; MAX_ETH_FRAME],
        tx: &mut impl FnMut(&[u8]) -> bool,
    ) -> bool {
        let id = self.ip_id;
        self.ip_id = self.ip_id.wrapping_add(1);
        if write_ipv4_hdr(
            &mut frame_buf[ETH_HDR_LEN..],
            proto,
            self.cfg.ip,
            dst_ip,
            payload_len,
            id,
        )
        .is_none()
        {
            return false;
        }
        let total_len = ETH_HDR_LEN + IPV4_MIN_HDR + payload_len;
        let next_hop = self.route_next_hop(dst_ip);
        if let Some(dst_mac) = self.lookup_arp(next_hop) {
            if write_eth(frame_buf, dst_mac, self.cfg.mac, ETHERTYPE_IPV4).is_some()
                && tx(&frame_buf[..total_len])
            {
                self.tx_packets += 1;
                return true;
            }
            return false;
        }

        // Cache pending frame cleanly and broadcast ARP Who-Has for `next_hop`.
        self.pending_frame[..total_len].copy_from_slice(&frame_buf[..total_len]);
        self.pending_len = total_len;
        self.pending_next_hop = Some(next_hop);

        let mut arp_buf = [0u8; 64];
        let pkt = crate::wire::ArpPacket {
            op: ARP_OP_REQUEST,
            sha: self.cfg.mac,
            spa: self.cfg.ip,
            tha: [0; 6],
            tpa: next_hop,
        };
        if let Some(len) = build_arp(&mut arp_buf, [0xFF; 6], pkt)
            && tx(&arp_buf[..len])
        {
            self.tx_packets += 1;
            true
        } else {
            self.pending_next_hop = None;
            false
        }
    }
}
