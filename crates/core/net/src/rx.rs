//! Incoming Ethernet, ARP, IPv4, ICMP, and UDP/DNS receive handlers for [`NetStack`].

use hal::net::MAX_ETH_FRAME;

use crate::stack::{DNS_LOCAL_PORT, NetStack, SOCKET_QUEUE_CAP, UDP_MAX_PAYLOAD};
use crate::udp_dns::{parse_dns_a_response, parse_udp};
use crate::wire::{
    ARP_OP_REPLY, ARP_OP_REQUEST, ETH_HDR_LEN, ETHERTYPE_IPV4, ICMP_ECHO_REPLY, ICMP_ECHO_REQUEST,
    ICMP_HDR_LEN, IP_PROTO_ICMP, IP_PROTO_UDP, IPV4_MIN_HDR, build_arp, checksum16, parse_arp,
    parse_eth, parse_ipv4, write_eth, write_icmp_echo, write_ipv4_hdr,
};

impl NetStack {
    /// Process one incoming Ethernet frame, updating ARP/ICMP/DNS/UDP state and transmitting replies.
    pub fn handle_rx_frame(&mut self, frame: &[u8], tx: &mut impl FnMut(&[u8]) -> bool) {
        let Some((eth, eth_payload)) = parse_eth(frame) else {
            return;
        };
        self.rx_packets += 1;

        match eth.ethertype {
            crate::ETHERTYPE_ARP => {
                let Some(arp) = parse_arp(eth_payload) else {
                    return;
                };
                self.seed_arp(arp.spa, arp.sha);
                self.flush_pending(arp.spa, arp.sha, tx);
                if arp.op == ARP_OP_REQUEST && arp.tpa == self.cfg.ip {
                    let mut rep = [0u8; 64];
                    let pkt = crate::wire::ArpPacket {
                        op: ARP_OP_REPLY,
                        sha: self.cfg.mac,
                        spa: self.cfg.ip,
                        tha: arp.sha,
                        tpa: arp.spa,
                    };
                    if let Some(len) = build_arp(&mut rep, arp.sha, pkt)
                        && tx(&rep[..len])
                    {
                        self.tx_packets += 1;
                    }
                }
            }
            ETHERTYPE_IPV4 => {
                let Some((ip, payload)) = parse_ipv4(eth_payload) else {
                    return;
                };
                if ip.dst != self.cfg.ip {
                    return;
                }
                let next_hop = self.route_next_hop(ip.src);
                self.seed_arp(next_hop, eth.src);

                match ip.proto {
                    IP_PROTO_ICMP => self.handle_icmp(ip.src, payload, eth.src, tx),
                    IP_PROTO_UDP => self.handle_udp(ip.src, payload),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn flush_pending(
        &mut self,
        resolved_ip: [u8; 4],
        mac: [u8; 6],
        tx: &mut impl FnMut(&[u8]) -> bool,
    ) {
        if self.pending_next_hop == Some(resolved_ip) && self.pending_len >= ETH_HDR_LEN {
            self.pending_next_hop = None;
            let len = self.pending_len;
            if write_eth(&mut self.pending_frame, mac, self.cfg.mac, ETHERTYPE_IPV4).is_some()
                && tx(&self.pending_frame[..len])
            {
                self.tx_packets += 1;
            }
            self.pending_frame[..len].fill(0);
            self.pending_len = 0;
        }
    }

    fn handle_icmp(
        &mut self,
        src_ip: [u8; 4],
        payload: &[u8],
        src_mac: [u8; 6],
        tx: &mut impl FnMut(&[u8]) -> bool,
    ) {
        if payload.len() < ICMP_HDR_LEN || checksum16(payload) != 0 {
            return;
        }
        let msg_ty = payload[0];
        let seq = u16::from_be_bytes([payload[6], payload[7]]);
        if msg_ty == ICMP_ECHO_REPLY {
            self.last_ping = Some((src_ip, seq));
        } else if msg_ty == ICMP_ECHO_REQUEST {
            let mut frame = [0u8; MAX_ETH_FRAME];
            let id = u16::from_be_bytes([payload[4], payload[5]]);
            if let Some(icmp_len) = write_icmp_echo(
                &mut frame[ETH_HDR_LEN + IPV4_MIN_HDR..],
                ICMP_ECHO_REPLY,
                id,
                seq,
                &payload[ICMP_HDR_LEN..],
            ) && write_ipv4_hdr(
                &mut frame[ETH_HDR_LEN..],
                IP_PROTO_ICMP,
                self.cfg.ip,
                src_ip,
                icmp_len,
                self.ip_id,
            )
            .is_some()
                && write_eth(&mut frame, src_mac, self.cfg.mac, ETHERTYPE_IPV4).is_some()
            {
                self.ip_id = self.ip_id.wrapping_add(1);
                if tx(&frame[..ETH_HDR_LEN + IPV4_MIN_HDR + icmp_len]) {
                    self.tx_packets += 1;
                }
            }
        }
    }

    fn handle_udp(&mut self, src_ip: [u8; 4], payload: &[u8]) {
        let Some((udp, data)) = parse_udp(payload) else {
            return;
        };
        if udp.dst_port == DNS_LOCAL_PORT {
            if let Some((txid, ip)) = parse_dns_a_response(data) {
                self.last_dns = Some((txid, ip));
            }
            return;
        }
        for slot in &mut self.sockets {
            if slot.used && slot.local_port == udp.dst_port {
                if slot.len == SOCKET_QUEUE_CAP {
                    return;
                }
                let copy = data.len().min(UDP_MAX_PAYLOAD);
                let pkt = &mut slot.queue[slot.tail];
                pkt.src_ip = src_ip;
                pkt.src_port = udp.src_port;
                pkt.len = copy as u16;
                pkt.data[..copy].copy_from_slice(&data[..copy]);
                slot.tail = (slot.tail + 1) % SOCKET_QUEUE_CAP;
                slot.len += 1;
                return;
            }
        }
    }
}
