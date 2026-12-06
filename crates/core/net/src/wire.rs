//! Ethernet II, ARP, IPv4, and ICMP packet encoding/decoding helpers (`no_std`).

pub const ETH_HDR_LEN: usize = 14;
pub const ARP_LEN: usize = 28;
pub const IPV4_MIN_HDR: usize = 20;
pub const ICMP_HDR_LEN: usize = 8;

pub const ETHERTYPE_ARP: u16 = 0x0806;
pub const ETHERTYPE_IPV4: u16 = 0x0800;

pub const IP_PROTO_ICMP: u8 = 1;
pub const IP_PROTO_UDP: u8 = 17;

pub const ARP_OP_REQUEST: u16 = 1;
pub const ARP_OP_REPLY: u16 = 2;

pub const ICMP_ECHO_REPLY: u8 = 0;
pub const ICMP_ECHO_REQUEST: u8 = 8;

#[derive(Debug, Clone, Copy)]
pub struct EthHeader {
    pub dst: [u8; 6],
    pub src: [u8; 6],
    pub ethertype: u16,
}

pub fn parse_eth(frame: &[u8]) -> Option<(EthHeader, &[u8])> {
    if frame.len() < ETH_HDR_LEN {
        return None;
    }
    let mut dst = [0u8; 6];
    let mut src = [0u8; 6];
    dst.copy_from_slice(&frame[0..6]);
    src.copy_from_slice(&frame[6..12]);
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    Some((
        EthHeader {
            dst,
            src,
            ethertype,
        },
        &frame[ETH_HDR_LEN..],
    ))
}

pub fn write_eth(out: &mut [u8], dst: [u8; 6], src: [u8; 6], ethertype: u16) -> Option<usize> {
    if out.len() < ETH_HDR_LEN {
        return None;
    }
    out[0..6].copy_from_slice(&dst);
    out[6..12].copy_from_slice(&src);
    out[12..14].copy_from_slice(&ethertype.to_be_bytes());
    Some(ETH_HDR_LEN)
}

#[derive(Debug, Clone, Copy)]
pub struct ArpPacket {
    pub op: u16,
    pub sha: [u8; 6],
    pub spa: [u8; 4],
    pub tha: [u8; 6],
    pub tpa: [u8; 4],
}

pub fn parse_arp(payload: &[u8]) -> Option<ArpPacket> {
    if payload.len() < ARP_LEN {
        return None;
    }
    let htype = u16::from_be_bytes([payload[0], payload[1]]);
    let ptype = u16::from_be_bytes([payload[2], payload[3]]);
    if htype != 1 || ptype != ETHERTYPE_IPV4 || payload[4] != 6 || payload[5] != 4 {
        return None;
    }
    let op = u16::from_be_bytes([payload[6], payload[7]]);
    let mut sha = [0u8; 6];
    let mut spa = [0u8; 4];
    let mut tha = [0u8; 6];
    let mut tpa = [0u8; 4];
    sha.copy_from_slice(&payload[8..14]);
    spa.copy_from_slice(&payload[14..18]);
    tha.copy_from_slice(&payload[18..24]);
    tpa.copy_from_slice(&payload[24..28]);
    Some(ArpPacket {
        op,
        sha,
        spa,
        tha,
        tpa,
    })
}

pub fn build_arp(out: &mut [u8], dst_mac: [u8; 6], arp: ArpPacket) -> Option<usize> {
    if out.len() < ETH_HDR_LEN + ARP_LEN {
        return None;
    }
    write_eth(out, dst_mac, arp.sha, ETHERTYPE_ARP)?;
    let p = &mut out[ETH_HDR_LEN..ETH_HDR_LEN + ARP_LEN];
    p[0..2].copy_from_slice(&1u16.to_be_bytes());
    p[2..4].copy_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    p[4] = 6;
    p[5] = 4;
    p[6..8].copy_from_slice(&arp.op.to_be_bytes());
    p[8..14].copy_from_slice(&arp.sha);
    p[14..18].copy_from_slice(&arp.spa);
    p[18..24].copy_from_slice(&arp.tha);
    p[24..28].copy_from_slice(&arp.tpa);
    Some(ETH_HDR_LEN + ARP_LEN)
}

#[derive(Debug, Clone, Copy)]
pub struct Ipv4Header {
    pub proto: u8,
    pub src: [u8; 4],
    pub dst: [u8; 4],
    pub payload_len: usize,
}

pub fn parse_ipv4(pkt: &[u8]) -> Option<(Ipv4Header, &[u8])> {
    if pkt.len() < IPV4_MIN_HDR {
        return None;
    }
    let ver = pkt[0] >> 4;
    let ihl = ((pkt[0] & 0x0F) as usize) * 4;
    if ver != 4 || ihl < IPV4_MIN_HDR || ihl > pkt.len() {
        return None;
    }
    let total_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if total_len < ihl || total_len > pkt.len() {
        return None;
    }
    if checksum16(&pkt[..ihl]) != 0 {
        return None;
    }
    let proto = pkt[9];
    let src = [pkt[12], pkt[13], pkt[14], pkt[15]];
    let dst = [pkt[16], pkt[17], pkt[18], pkt[19]];
    Some((
        Ipv4Header {
            proto,
            src,
            dst,
            payload_len: total_len - ihl,
        },
        &pkt[ihl..total_len],
    ))
}

pub fn write_ipv4_hdr(
    out: &mut [u8],
    proto: u8,
    src: [u8; 4],
    dst: [u8; 4],
    payload_len: usize,
    id: u16,
) -> Option<usize> {
    if out.len() < IPV4_MIN_HDR {
        return None;
    }
    let total_len = (IPV4_MIN_HDR + payload_len) as u16;
    out[0] = 0x45;
    out[1] = 0;
    out[2..4].copy_from_slice(&total_len.to_be_bytes());
    out[4..6].copy_from_slice(&id.to_be_bytes());
    out[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // DF
    out[8] = 64;
    out[9] = proto;
    out[10..12].copy_from_slice(&[0, 0]);
    out[12..16].copy_from_slice(&src);
    out[16..20].copy_from_slice(&dst);
    let csum = checksum16(&out[..IPV4_MIN_HDR]);
    out[10..12].copy_from_slice(&csum.to_be_bytes());
    Some(IPV4_MIN_HDR)
}

pub fn write_icmp_echo(
    out: &mut [u8],
    msg_type: u8,
    id: u16,
    seq: u16,
    payload: &[u8],
) -> Option<usize> {
    let total = ICMP_HDR_LEN + payload.len();
    if out.len() < total {
        return None;
    }
    out[0] = msg_type;
    out[1] = 0;
    out[2..4].copy_from_slice(&[0, 0]);
    out[4..6].copy_from_slice(&id.to_be_bytes());
    out[6..8].copy_from_slice(&seq.to_be_bytes());
    out[ICMP_HDR_LEN..total].copy_from_slice(payload);
    let csum = checksum16(&out[..total]);
    out[2..4].copy_from_slice(&csum.to_be_bytes());
    Some(total)
}

/// RFC 1071 16-bit one's complement checksum.
pub fn checksum16(bytes: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        sum += u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u32;
        i += 2;
    }
    if i < bytes.len() {
        sum += (bytes[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}
