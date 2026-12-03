#![no_std]
#![no_main]

use arkon_sdk::{get_tid, println, sleep_ms};

arkon_sdk::entry!(main);

fn main() -> i32 {
    let tid = get_tid();
    println!("[elf:hello] running in Rust ring 3! tid={tid}");
    sleep_ms(20);
    println!("[elf:hello] woke cleanly after sleep_ms(20); exiting");
    0
}
