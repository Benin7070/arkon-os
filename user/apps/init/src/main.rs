#![no_std]
#![no_main]

use arkon_sdk::{
    Cap, CapSet, EndpointRights, FsClient, IpcMessage, NetClient, get_dom, ipc_close, ipc_create,
    ipc_recv, println, spawn, spawn_ex, wait_domain,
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

    // 4. Launch privileged `net_srv` holding `Cap::NetIo` and run `nettest` (zero NetIo).
    let (net_srv_dom, net_ep) = launch_net_srv(worker_caps);
    if let Some(ep) = net_ep {
        let net_cli_caps = worker_caps.with(Cap::Net);
        let nettest_dom = spawn("nettest", net_cli_caps, 64, Some((ep, client_rights)));
        if nettest_dom > 0 {
            let _ = wait_domain(nettest_dom as u16);
        }
    }

    // 5. Launch interactive Ring 3 shell `ash` sharing `fs_ep` (handle 0) and `net_ep` (handle 1).
    let ash_caps = worker_caps.with(Cap::TaskControl).with(Cap::Net);
    let ash_dom = spawn_ex(
        "ash",
        None,
        "",
        ash_caps,
        128,
        [
            Some((fs_ep, client_rights)),
            net_ep.map(|ep| (ep, client_rights)),
        ],
    );
    if ash_dom > 0 {
        let _ = wait_domain(ash_dom as u16);
    }

    if let Some(ep) = net_ep {
        if let Ok(mut net) = NetClient::connect(ep) {
            let _ = net.shutdown_server();
        }
        let _ = ipc_close(ep);
    }
    if net_srv_dom > 0 {
        let _ = wait_domain(net_srv_dom as u16);
    }

    if let Ok(fs) = FsClient::connect(fs_ep) {
        let _ = fs.shutdown_server();
    }
    let _ = ipc_close(fs_ep);
    if fs_srv_dom > 0 {
        let _ = wait_domain(fs_srv_dom as u16);
    }

    println!("[init] orchestration complete (fs_srv=dom#{fs_srv_dom} net_srv=dom#{net_srv_dom})");
    0
}

fn launch_net_srv(worker_caps: CapSet) -> (i64, Option<u32>) {
    let broker = ipc_create(EndpointRights::all());
    if broker < 0 {
        return (-1, None);
    }
    let dom = spawn(
        "net_srv",
        worker_caps.with(Cap::NetIo),
        64,
        Some((broker as u32, EndpointRights::all())),
    );
    let mut reg = IpcMessage::zeroed();
    if dom <= 0 || ipc_recv(broker as u32, &mut reg) < 0 || reg.transferred_handle < 0 {
        let _ = ipc_close(broker as u32);
        if dom > 0 {
            let _ = wait_domain(dom as u16);
        }
        return (dom, None);
    }
    let _ = ipc_close(broker as u32);
    (dom, Some(reg.transferred_handle as u32))
}
