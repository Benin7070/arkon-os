#![no_std]
#![no_main]

use arkon_sdk::{
    CapSet, EndpointRights, IpcMessage, get_dom, ipc_close, ipc_create, ipc_recv, println, spawn,
    wait_domain,
};

arkon_sdk::entry!(main);

fn main() -> i32 {
    let dom = get_dom();
    println!("[init] ring 3 supervisor online (dom#{dom})");

    let broker_ep = ipc_create(EndpointRights::all());
    if broker_ep < 0 {
        println!("[init] ipc_create failed: {broker_ep}");
        return 1;
    }

    let worker_caps = CapSet::worker_default();
    let srv_dom = spawn(
        "echo_srv",
        worker_caps,
        64,
        Some((broker_ep as u32, EndpointRights::all())),
    );
    if srv_dom <= 0 {
        println!("[init] spawn echo_srv failed: {srv_dom}");
        return 2;
    }

    let mut reg = IpcMessage::zeroed();
    let r = ipc_recv(broker_ep as u32, &mut reg);
    let _ = ipc_close(broker_ep as u32);
    if r < 0 || reg.transferred_handle < 0 {
        println!("[init] service registration failed: rc={r}");
        return 3;
    }
    let srv_ep = reg.transferred_handle as u32;

    // Grant client only SEND | GRANT (RECV attenuated away).
    let cli_rights = EndpointRights::SEND.union(EndpointRights::GRANT);
    let cli_dom = spawn("echo_cli", worker_caps, 64, Some((srv_ep, cli_rights)));
    let _ = ipc_close(srv_ep);
    if cli_dom <= 0 {
        println!("[init] spawn echo_cli failed: {cli_dom}");
        return 4;
    }

    let _ = wait_domain(cli_dom as u16);
    let _ = wait_domain(srv_dom as u16);

    println!("[init] orchestration complete (srv=dom#{srv_dom}, cli=dom#{cli_dom})");
    0
}
