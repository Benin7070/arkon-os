//! Ring 3 syscall, fault-containment, and capability-IPC monitor self-tests.

#[cfg(target_arch = "x86_64")]
use hal::ipc::EndpointRights;
#[cfg(target_arch = "x86_64")]
use hal::isolation::{Cap, CapSet};
#[cfg(target_arch = "x86_64")]
use hal::task::Priority;

#[cfg(target_arch = "x86_64")]
use crate::{kprintln, runtime};

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn user_hello_blob() {
    core::arch::naked_asm!(
        "mov eax, 5",
        "syscall",
        "mov eax, 1",
        "lea rdi, [rip + 2f]",
        "mov rsi, 21",
        "syscall",
        "mov eax, 3",
        "mov edi, 20",
        "syscall",
        "mov eax, 4",
        "xor edi, edi",
        "syscall",
        "2:",
        ".ascii \"[user] hello ring 3!\\n\"",
        ".globl user_hello_blob_end",
        "user_hello_blob_end:",
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn user_fault_blob() {
    core::arch::naked_asm!(
        "mov rax, 0xffffffff80000000",
        "mov rax, [rax]",
        "mov eax, 4",
        "mov edi, 1",
        "syscall",
        ".globl user_fault_blob_end",
        "user_fault_blob_end:",
    );
}

#[cfg(target_arch = "x86_64")]
fn run_user_blob(name: &'static str, code: &[u8], caps: CapSet) {
    const USER_CODE_VADDR: u64 = 0x0000_0000_0040_0000;
    const USER_STACK_VADDR: u64 = 0x0000_0000_0080_0000;

    let Ok(dom) = runtime::create_user_domain(name, caps, 8) else {
        kprintln!("[err] failed to create user domain '{name}'");
        return;
    };

    let Ok((entry, stack_top)) =
        runtime::map_user_image(dom, USER_CODE_VADDR, code, USER_STACK_VADDR)
    else {
        let _ = runtime::destroy_domain(dom);
        kprintln!("[err] failed to map user image '{name}'");
        return;
    };

    match runtime::spawn_user_thread(name, dom, Priority::Normal, entry, stack_top, 0) {
        Ok(tid) => {
            kprintln!(
                "[user] spawned ring 3 th#{} in isolated dom#{}",
                tid.0,
                dom.0
            );
            runtime::sleep_ms(60);
            let reaped = runtime::reap_exited_threads();
            kprintln!("[user] '{name}' reaped={reaped}");
        }
        Err(err) => {
            let _ = runtime::destroy_domain(dom);
            kprintln!("[err] spawn_user_thread failed: {err}");
        }
    }
}

pub(super) fn run_user_test() {
    #[cfg(target_arch = "x86_64")]
    {
        unsafe extern "C" {
            static user_hello_blob_end: u8;
            static user_fault_blob_end: u8;
        }
        let hello_start = user_hello_blob as *const () as usize;
        let hello_end = (&raw const user_hello_blob_end) as usize;
        // SAFETY: `user_hello_blob..user_hello_blob_end` is static read-only machine code.
        let hello_bytes = unsafe {
            core::slice::from_raw_parts(hello_start as *const u8, hello_end - hello_start)
        };
        run_user_blob("user-hello", hello_bytes, CapSet::of(Cap::ConsoleIo));

        let fault_start = user_fault_blob as *const () as usize;
        let fault_end = (&raw const user_fault_blob_end) as usize;
        // SAFETY: `user_fault_blob..user_fault_blob_end` is static read-only machine code.
        let fault_bytes = unsafe {
            core::slice::from_raw_parts(fault_start as *const u8, fault_end - fault_start)
        };
        run_user_blob("user-fault", fault_bytes, CapSet::of(Cap::ConsoleIo));
    }
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn user_ipc_server_blob() {
    core::arch::naked_asm!(
        "sub rsp, 96",
        // SYS_IPC_RECV(handle=0, out_ptr=rsp)
        "mov eax, 7",
        "xor edi, edi",
        "mov rsi, rsp",
        "syscall",
        // SYS_WRITE("[ipc-srv] ping ok\n")
        "mov eax, 1",
        "lea rdi, [rip + 2f]",
        "mov rsi, 18",
        "syscall",
        // Prepare reply in rsp: tag=43, len=4, transferred_handle=-1, data="pong"
        "mov qword ptr [rsp + 0], 43",
        "mov dword ptr [rsp + 8], 4",
        "mov dword ptr [rsp + 12], -1",
        "mov dword ptr [rsp + 24], 0x676e6f70",
        // SYS_IPC_SEND(handle=1, msg_ptr=rsp)
        "mov eax, 6",
        "mov edi, 1",
        "mov rsi, rsp",
        "syscall",
        // SYS_EXIT(0)
        "mov eax, 4",
        "xor edi, edi",
        "syscall",
        "2:",
        ".ascii \"[ipc-srv] ping ok\\n\"",
        ".globl user_ipc_server_blob_end",
        "user_ipc_server_blob_end:",
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn user_ipc_client_blob() {
    core::arch::naked_asm!(
        "sub rsp, 96",
        "mov qword ptr [rsp + 0], 42",
        "mov dword ptr [rsp + 8], 4",
        "mov dword ptr [rsp + 12], -1",
        "mov dword ptr [rsp + 24], 0x676e6970",
        // Try forged handle=9 first -> must fail with rax < 0
        "mov eax, 6",
        "mov edi, 9",
        "mov rsi, rsp",
        "syscall",
        "test rax, rax",
        "jns 3f",
        // Send valid ping on handle=0
        "mov eax, 6",
        "xor edi, edi",
        "mov rsi, rsp",
        "syscall",
        // Recv pong on handle=1
        "mov eax, 7",
        "mov edi, 1",
        "mov rsi, rsp",
        "syscall",
        // SYS_WRITE("[ipc-cli] pong ok\n")
        "mov eax, 1",
        "lea rdi, [rip + 2f]",
        "mov rsi, 18",
        "syscall",
        "mov eax, 4",
        "xor edi, edi",
        "syscall",
        "3:",
        "mov eax, 4",
        "mov edi, 99",
        "syscall",
        "2:",
        ".ascii \"[ipc-cli] pong ok\\n\"",
        ".globl user_ipc_client_blob_end",
        "user_ipc_client_blob_end:",
    );
}

pub(super) fn run_ipc_test() {
    #[cfg(target_arch = "x86_64")]
    {
        const USER_CODE_VADDR: u64 = 0x0000_0000_0040_0000;
        const USER_STACK_VADDR: u64 = 0x0000_0000_0080_0000;

        let caps = CapSet::of(Cap::ConsoleIo).with(Cap::Ipc);
        let Ok(srv_dom) = runtime::create_user_domain("ipc-srv", caps, 8) else {
            kprintln!("[err] failed to create ipc-srv domain");
            return;
        };
        let Ok(cli_dom) = runtime::create_user_domain("ipc-cli", caps, 8) else {
            let _ = runtime::destroy_domain(srv_dom);
            kprintln!("[err] failed to create ipc-cli domain");
            return;
        };

        // Server: handle 0 = req (all), handle 1 = rep (SEND)
        // Client: handle 0 = req (SEND), handle 1 = rep (all)
        let Ok(req_srv) = runtime::ipc_create_endpoint(srv_dom, EndpointRights::all()) else {
            let _ = runtime::destroy_domain(srv_dom);
            let _ = runtime::destroy_domain(cli_dom);
            kprintln!("[err] failed to create req endpoint");
            return;
        };

        let req_cli_ok =
            runtime::ipc_grant_handle(srv_dom, req_srv, cli_dom, EndpointRights::SEND).is_ok();
        let rep_cli = runtime::ipc_create_endpoint(cli_dom, EndpointRights::all());
        let rep_srv_ok = rep_cli.is_ok_and(|h| {
            runtime::ipc_grant_handle(cli_dom, h, srv_dom, EndpointRights::SEND).is_ok()
        });
        if !req_cli_ok || !rep_srv_ok {
            let _ = runtime::destroy_domain(srv_dom);
            let _ = runtime::destroy_domain(cli_dom);
            kprintln!("[err] failed to wire IPC handles");
            return;
        }

        unsafe extern "C" {
            static user_ipc_server_blob_end: u8;
            static user_ipc_client_blob_end: u8;
        }
        let srv_start = user_ipc_server_blob as *const () as usize;
        let srv_end = (&raw const user_ipc_server_blob_end) as usize;
        // SAFETY: `user_ipc_server_blob..user_ipc_server_blob_end` is static read-only machine code.
        let srv_bytes =
            unsafe { core::slice::from_raw_parts(srv_start as *const u8, srv_end - srv_start) };

        let cli_start = user_ipc_client_blob as *const () as usize;
        let cli_end = (&raw const user_ipc_client_blob_end) as usize;
        // SAFETY: `user_ipc_client_blob..user_ipc_client_blob_end` is static read-only machine code.
        let cli_bytes =
            unsafe { core::slice::from_raw_parts(cli_start as *const u8, cli_end - cli_start) };

        let Ok((srv_entry, srv_stack)) =
            runtime::map_user_image(srv_dom, USER_CODE_VADDR, srv_bytes, USER_STACK_VADDR)
        else {
            let _ = runtime::destroy_domain(srv_dom);
            let _ = runtime::destroy_domain(cli_dom);
            kprintln!("[err] failed to map ipc-srv");
            return;
        };
        let Ok((cli_entry, cli_stack)) =
            runtime::map_user_image(cli_dom, USER_CODE_VADDR, cli_bytes, USER_STACK_VADDR)
        else {
            let _ = runtime::destroy_domain(srv_dom);
            let _ = runtime::destroy_domain(cli_dom);
            kprintln!("[err] failed to map ipc-cli");
            return;
        };

        let s_res = runtime::spawn_user_thread(
            "ipc-srv",
            srv_dom,
            Priority::Normal,
            srv_entry,
            srv_stack,
            0,
        );
        let c_res = runtime::spawn_user_thread(
            "ipc-cli",
            cli_dom,
            Priority::Normal,
            cli_entry,
            cli_stack,
            0,
        );
        kprintln!(
            "[ipc] spawned ring 3 pair srv={:?} cli={:?}",
            s_res.is_ok(),
            c_res.is_ok()
        );

        runtime::sleep_ms(80);
        let reaped = runtime::reap_exited_threads();
        let is = runtime::ipc_stats();
        kprintln!(
            "[ipc] ipctest reaped={reaped} endpoints={} sent={} received={}",
            is.active_endpoints,
            is.messages_sent,
            is.messages_received
        );
    }
}
