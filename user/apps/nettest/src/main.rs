#![no_std]
#![no_main]

use arkon_sdk::{NetClient, NetDeviceInfo, get_dom, net_info, println};

arkon_sdk::entry!(main);

fn main() -> i32 {
    let dom = get_dom();
    let mut hw = NetDeviceInfo::default();
    let raw_denied = net_info(&mut hw) < 0;

    let Ok(net) = NetClient::connect(0) else {
        println!("[elf:nettest] dom#{dom} net_srv connect failed");
        return 1;
    };

    let Ok(info) = net.info() else {
        println!("[elf:nettest] dom#{dom} info failed");
        return 2;
    };
    let info_ok = info.ip == [10, 0, 2, 15] && info.mac != [0; 6];
    let ping_gw = net.ping([10, 0, 2, 2], 1).is_ok();

    let sock_ok = match net.udp_bind(0) {
        Ok(sock) => {
            let tx_ok = net
                .udp_sendto(sock, [10, 0, 2, 2], 9999, b"arkon-net")
                .is_ok();
            let close_ok = net.udp_close(sock).is_ok();
            tx_ok && close_ok
        }
        Err(_) => false,
    };

    println!(
        "[elf:nettest] dom#{dom} raw_denied={raw_denied} info_ok={info_ok} ping_gw={ping_gw} udp_tx={sock_ok} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        info.mac[0], info.mac[1], info.mac[2], info.mac[3], info.mac[4], info.mac[5],
    );
    if raw_denied && info_ok && ping_gw && sock_ok {
        0
    } else {
        3
    }
}
