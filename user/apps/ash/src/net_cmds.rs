//! Built-in network commands (`netstat`, `ping`, `dns`, `udp`) routed to Ring 3 `net_srv`.

use arkon_sdk::{NetClient, parse_ipv4, println};

pub fn cmd_netstat(net: Option<&NetClient>) -> i32 {
    let Some(net) = net else {
        println!("[ash] net_srv disconnected");
        return -1;
    };
    let Ok(info) = net.info() else {
        println!("[ash] netstat query failed");
        return -1;
    };
    println!(
        "[net] mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ip={}.{}.{}.{}/24 gw={}.{}.{}.{} dns={}.{}.{}.{}",
        info.mac[0],
        info.mac[1],
        info.mac[2],
        info.mac[3],
        info.mac[4],
        info.mac[5],
        info.ip[0],
        info.ip[1],
        info.ip[2],
        info.ip[3],
        info.gateway[0],
        info.gateway[1],
        info.gateway[2],
        info.gateway[3],
        info.dns[0],
        info.dns[1],
        info.dns[2],
        info.dns[3],
    );
    println!(
        "[net] link={} rx_packets={} tx_packets={}",
        if info.link_up != 0 { "up" } else { "down" },
        info.rx_packets,
        info.tx_packets
    );
    0
}

pub fn cmd_ping(net: Option<&NetClient>, target: &str) -> i32 {
    let Some(net) = net else {
        println!("[ash] net_srv disconnected");
        return -1;
    };
    if target.is_empty() {
        println!("usage: ping <ip|host>");
        return -1;
    }
    let ip = match parse_ipv4(target) {
        Some(ip) => ip,
        None => match net.dns_lookup(target) {
            Ok(ip) => {
                println!(
                    "[ash] resolved {target} -> {}.{}.{}.{}",
                    ip[0], ip[1], ip[2], ip[3]
                );
                ip
            }
            Err(err) => {
                println!("[ash] ping resolve '{target}' failed ({err})");
                return -1;
            }
        },
    };
    for seq in 1..=2u16 {
        match net.ping(ip, seq) {
            Ok(()) => {
                println!(
                    "[ash] ping {}.{}.{}.{}: icmp_seq={} ok",
                    ip[0], ip[1], ip[2], ip[3], seq
                );
            }
            Err(err) => {
                println!(
                    "[ash] ping {}.{}.{}.{}: icmp_seq={} timeout/err ({err})",
                    ip[0], ip[1], ip[2], ip[3], seq
                );
                return -1;
            }
        }
    }
    0
}

pub fn cmd_dns(net: Option<&NetClient>, host: &str) -> i32 {
    let Some(net) = net else {
        println!("[ash] net_srv disconnected");
        return -1;
    };
    if host.is_empty() {
        println!("usage: dns <hostname>");
        return -1;
    }
    match net.dns_lookup(host) {
        Ok(ip) => {
            println!(
                "[ash] dns {host} -> {}.{}.{}.{}",
                ip[0], ip[1], ip[2], ip[3]
            );
            0
        }
        Err(err) => {
            println!("[ash] dns '{host}' failed ({err})");
            -1
        }
    }
}

pub fn cmd_udp(net: Option<&NetClient>, rest: &str) -> i32 {
    let Some(net) = net else {
        println!("[ash] net_srv disconnected");
        return -1;
    };
    let rest = rest.trim();
    let Some((ip_s, tail)) = rest.split_once(' ') else {
        println!("usage: udp <ip> <port> <message>");
        return -1;
    };
    let Some((port_s, msg)) = tail.trim_start().split_once(' ') else {
        println!("usage: udp <ip> <port> <message>");
        return -1;
    };
    let Some(ip) = parse_ipv4(ip_s.trim()) else {
        println!("[ash] invalid ipv4 '{ip_s}'");
        return -1;
    };
    let Ok(port) = port_s.trim().parse::<u16>() else {
        println!("[ash] invalid port '{port_s}'");
        return -1;
    };
    let Ok(sock) = net.udp_bind(0) else {
        println!("[ash] udp_bind failed");
        return -1;
    };
    let res = match net.udp_sendto(sock, ip, port, msg.as_bytes()) {
        Ok(sent) => {
            println!(
                "[ash] udp tx {} B -> {}.{}.{}.{}:{}",
                sent, ip[0], ip[1], ip[2], ip[3], port
            );
            let mut rx = [0u8; 256];
            if let Ok((n, rip, rport)) = net.udp_recvfrom(sock, &mut rx, 80) {
                let text = core::str::from_utf8(&rx[..n]).unwrap_or("<binary>");
                println!(
                    "[ash] udp rx {} B <- {}.{}.{}.{}:{}: {}",
                    n, rip[0], rip[1], rip[2], rip[3], rport, text
                );
            }
            0
        }
        Err(err) => {
            println!("[ash] udp_sendto failed ({err})");
            -1
        }
    };
    let _ = net.udp_close(sock);
    res
}
