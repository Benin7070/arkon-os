#![no_std]
#![no_main]

use arkon_sdk::{
    EndpointRights, IpcMessage, get_dom, ipc_close, ipc_create, ipc_recv, ipc_send, println,
};

arkon_sdk::entry!(main);

fn main() -> i32 {
    let srv_ep = ipc_create(EndpointRights::all());
    if srv_ep < 0 {
        return 1;
    }

    // Send our service capability handle back to `init` on bootstrap handle 0, then drop broker.
    let mut reg = IpcMessage::zeroed();
    reg.tag = 1;
    reg.transferred_handle = srv_ep as i32;
    if ipc_send(0, &reg) < 0 {
        return 2;
    }
    let _ = ipc_close(0);

    let mut req = IpcMessage::zeroed();
    if ipc_recv(srv_ep as u32, &mut req) < 0 || req.transferred_handle < 0 {
        let _ = ipc_close(srv_ep as u32);
        return 3;
    }

    let reply_handle = req.transferred_handle as u32;
    let client_dom = req.sender_domain;
    let mut rep = IpcMessage::zeroed();
    rep.tag = req.tag + 1;
    rep.len = 4;
    rep.data[..4].copy_from_slice(b"pong");

    let send_rc = ipc_send(reply_handle, &rep);
    let _ = ipc_close(reply_handle);
    let _ = ipc_close(srv_ep as u32);
    if send_rc < 0 {
        return 4;
    }

    println!(
        "[echo_srv] dom#{} served client dom#{client_dom} (tag={} -> pong)",
        get_dom(),
        req.tag
    );
    0
}
