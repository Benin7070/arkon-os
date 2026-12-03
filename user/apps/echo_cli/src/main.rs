#![no_std]
#![no_main]

use arkon_sdk::{
    EndpointRights, IpcMessage, get_dom, ipc_close, ipc_create, ipc_recv, ipc_send, println,
};

arkon_sdk::entry!(main);

fn main() -> i32 {
    // Handle 0 was attenuated to SEND | GRANT; attempting RECV must fail (< 0).
    let mut dummy = IpcMessage::zeroed();
    let recv_denied = ipc_recv(0, &mut dummy) < 0;

    let reply_ep = ipc_create(EndpointRights::all());
    if reply_ep < 0 {
        return 1;
    }

    let mut ping = IpcMessage::zeroed();
    ping.tag = 100;
    ping.len = 4;
    ping.transferred_handle = reply_ep as i32;
    ping.data[..4].copy_from_slice(b"ping");

    if ipc_send(0, &ping) < 0 {
        let _ = ipc_close(reply_ep as u32);
        return 2;
    }

    let mut rep = IpcMessage::zeroed();
    let rc = ipc_recv(reply_ep as u32, &mut rep);
    let _ = ipc_close(reply_ep as u32);
    let _ = ipc_close(0);
    if rc < 0 || rep.len != 4 || &rep.data[..4] != b"pong" {
        return 3;
    }

    println!(
        "[echo_cli] dom#{} got reply \"pong\" (tag={}) from dom#{} (recv_denied={recv_denied})",
        get_dom(),
        rep.tag,
        rep.sender_domain
    );
    0
}
