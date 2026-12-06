//! UDP framing and compact DNS A-record query/response codecs (`no_std`).

use crate::wire::{IP_PROTO_UDP, checksum16};

pub const UDP_HDR_LEN: usize = 8;
pub const DNS_HDR_LEN: usize = 12;

#[derive(Debug, Clone, Copy)]
pub struct UdpHeader {
    pub src_port: u16,
    pub dst_port: u16,
    pub payload_len: usize,
}

pub fn parse_udp(pkt: &[u8]) -> Option<(UdpHeader, &[u8])> {
    if pkt.len() < UDP_HDR_LEN {
        return None;
    }
    let src_port = u16::from_be_bytes([pkt[0], pkt[1]]);
    let dst_port = u16::from_be_bytes([pkt[2], pkt[3]]);
    let total_len = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    if total_len < UDP_HDR_LEN || total_len > pkt.len() {
        return None;
    }
    Some((
        UdpHeader {
            src_port,
            dst_port,
            payload_len: total_len - UDP_HDR_LEN,
        },
        &pkt[UDP_HDR_LEN..total_len],
    ))
}

pub fn write_udp(
    out: &mut [u8],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Option<usize> {
    let total = UDP_HDR_LEN + payload.len();
    if out.len() < total {
        return None;
    }
    out[0..2].copy_from_slice(&src_port.to_be_bytes());
    out[2..4].copy_from_slice(&dst_port.to_be_bytes());
    out[4..6].copy_from_slice(&(total as u16).to_be_bytes());
    out[6..8].copy_from_slice(&[0, 0]);
    out[UDP_HDR_LEN..total].copy_from_slice(payload);

    let csum = udp_checksum(src_ip, dst_ip, &out[..total]);
    out[6..8].copy_from_slice(&csum.to_be_bytes());
    Some(total)
}

fn udp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], udp_seg: &[u8]) -> u16 {
    let mut sum = 0u32;
    for pair in [
        [src_ip[0], src_ip[1]],
        [src_ip[2], src_ip[3]],
        [dst_ip[0], dst_ip[1]],
        [dst_ip[2], dst_ip[3]],
        [0, IP_PROTO_UDP],
        [(udp_seg.len() >> 8) as u8, udp_seg.len() as u8],
    ] {
        sum += u16::from_be_bytes(pair) as u32;
    }
    let mut i = 0usize;
    while i + 1 < udp_seg.len() {
        sum += u16::from_be_bytes([udp_seg[i], udp_seg[i + 1]]) as u32;
        i += 2;
    }
    if i < udp_seg.len() {
        sum += (udp_seg[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let _ = checksum16;
    let res = !(sum as u16);
    if res == 0 { 0xFFFF } else { res }
}

/// Build a standard DNS IPv4 (`TYPE A`) query for `host` with transaction `txid`.
pub fn build_dns_query(out: &mut [u8], txid: u16, host: &str) -> Option<usize> {
    if host.is_empty() || host.len() > 128 || out.len() < DNS_HDR_LEN + host.len() + 8 {
        return None;
    }
    out[0..2].copy_from_slice(&txid.to_be_bytes());
    out[2..4].copy_from_slice(&0x0100u16.to_be_bytes()); // Recursion desired
    out[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    out[6..12].fill(0);

    let mut pos = DNS_HDR_LEN;
    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        out[pos] = label.len() as u8;
        pos += 1;
        out[pos..pos + label.len()].copy_from_slice(label.as_bytes());
        pos += label.len();
    }
    out[pos] = 0; // root terminator
    pos += 1;
    out[pos..pos + 2].copy_from_slice(&1u16.to_be_bytes()); // QTYPE = A
    out[pos + 2..pos + 4].copy_from_slice(&1u16.to_be_bytes()); // QCLASS = IN
    Some(pos + 4)
}

/// Parse a DNS response and return `(txid, ipv4)` for the first `TYPE A` answer record.
pub fn parse_dns_a_response(pkt: &[u8]) -> Option<(u16, [u8; 4])> {
    if pkt.len() < DNS_HDR_LEN {
        return None;
    }
    let txid = u16::from_be_bytes([pkt[0], pkt[1]]);
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    if (flags & 0x8000) == 0 || (flags & 0x000F) != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;

    let mut off = DNS_HDR_LEN;
    for _ in 0..qdcount {
        off = skip_dns_name(pkt, off)?;
        off = off.checked_add(4)?;
        if off > pkt.len() {
            return None;
        }
    }

    for _ in 0..ancount {
        off = skip_dns_name(pkt, off)?;
        if off + 10 > pkt.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rclass = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
        let rdlen = u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]) as usize;
        off += 10;
        if off + rdlen > pkt.len() {
            return None;
        }
        if rtype == 1 && rclass == 1 && rdlen == 4 {
            return Some((txid, [pkt[off], pkt[off + 1], pkt[off + 2], pkt[off + 3]]));
        }
        off += rdlen;
    }
    None
}

fn skip_dns_name(pkt: &[u8], mut off: usize) -> Option<usize> {
    for _ in 0..64 {
        let len = *pkt.get(off)? as usize;
        if len == 0 {
            return Some(off + 1);
        }
        if (len & 0xC0) == 0xC0 {
            let _ = pkt.get(off + 1)?;
            return Some(off + 2);
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        off = off.checked_add(1 + len)?;
        if off > pkt.len() {
            return None;
        }
    }
    None
}
