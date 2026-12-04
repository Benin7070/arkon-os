#![no_std]
#![no_main]

use arkon_sdk::{
    Cap, CapSet, EndpointRights, FsClient, IpcMessage, get_dom, ipc_close, ipc_create, ipc_recv,
    println, spawn, wait_domain,
};

arkon_sdk::entry!(main);

fn main() -> i32 {
    let dom = get_dom();
    println!("[init] ring 3 supervisor online (dom#{dom})");

    // 1. Verify service-to-client capability delegation with `echo_srv` <-> `echo_cli`.
    let broker_ep = ipc_create(EndpointRights::all());
    if broker_ep < 0 {
        return 1;
    }
    let worker_caps = CapSet::worker_default();
    let srv_dom = spawn(
        "echo_srv",
        worker_caps,
        64,
        Some((broker_ep as u32, EndpointRights::all())),
    );
    let mut reg = IpcMessage::zeroed();
    if srv_dom <= 0 || ipc_recv(broker_ep as u32, &mut reg) < 0 || reg.transferred_handle < 0 {
        let _ = ipc_close(broker_ep as u32);
        return 2;
    }
    let _ = ipc_close(broker_ep as u32);
    let echo_ep = reg.transferred_handle as u32;
    let cli_dom = spawn(
        "echo_cli",
        worker_caps,
        64,
        Some((echo_ep, EndpointRights::SEND.union(EndpointRights::GRANT))),
    );
    let _ = ipc_close(echo_ep);
    if cli_dom > 0 {
        let _ = wait_domain(cli_dom as u16);
    }
    let _ = wait_domain(srv_dom as u16);

    // 2. Launch privileged `fs_srv` holding `Cap::BlockIo` and register its IPC capability.
    let fs_broker = ipc_create(EndpointRights::all());
    if fs_broker < 0 {
        return 3;
    }
    let fs_srv_caps = worker_caps.with(Cap::BlockIo);
    let fs_srv_dom = spawn(
        "fs_srv",
        fs_srv_caps,
        64,
        Some((fs_broker as u32, EndpointRights::all())),
    );
    let mut fs_reg = IpcMessage::zeroed();
    if fs_srv_dom <= 0
        || ipc_recv(fs_broker as u32, &mut fs_reg) < 0
        || fs_reg.transferred_handle < 0
    {
        let _ = ipc_close(fs_broker as u32);
        return 4;
    }
    let _ = ipc_close(fs_broker as u32);
    let fs_ep = fs_reg.transferred_handle as u32;
    let client_rights = EndpointRights::SEND.union(EndpointRights::GRANT);

    // 3. Run unprivileged `fstest` (zero BlockIo) over IPC to `fs_srv`.
    let fstest_dom = spawn("fstest", worker_caps, 64, Some((fs_ep, client_rights)));
    if fstest_dom > 0 {
        let _ = wait_domain(fstest_dom as u16);
    }

    // 4. Launch interactive Ring 3 shell `ash` sharing `fs_ep`.
    let ash_caps = worker_caps.with(Cap::TaskControl);
    let ash_dom = spawn("ash", ash_caps, 64, Some((fs_ep, client_rights)));
    if ash_dom > 0 {
        let _ = wait_domain(ash_dom as u16);
    }

    if let Ok(fs) = FsClient::connect(fs_ep) {
        let _ = fs.shutdown_server();
    }
    let _ = ipc_close(fs_ep);
    if fs_srv_dom > 0 {
        let _ = wait_domain(fs_srv_dom as u16);
    }

    println!("[init] orchestration complete (fs_srv=dom#{fs_srv_dom})");
    0
}
