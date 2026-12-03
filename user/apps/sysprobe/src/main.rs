#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU64, Ordering};

use arkon_sdk::{IpcMessage, get_tid, ipc_send, println, yield_now};

arkon_sdk::entry!(main);

static RODATA_BANNER: &str = "W^X rodata verified";
static BSS_COUNTER: AtomicU64 = AtomicU64::new(0);

fn main() -> i32 {
    let tid = get_tid();
    let count = BSS_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;

    let mut msg = IpcMessage::zeroed();
    msg.tag = 1;
    msg.len = 5;
    msg.data[..5].copy_from_slice(b"probe");
    let forged_err = ipc_send(99, &msg);
    let _ = yield_now();

    println!(
        "[elf:sysprobe] tid={tid} bss={count} rodata=\"{RODATA_BANNER}\" forged_ipc={forged_err}"
    );
    0
}
