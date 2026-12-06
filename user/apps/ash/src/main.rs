#![no_std]
#![no_main]

extern crate alloc;

mod builtins;
mod editor;
mod net_cmds;

use arkon_sdk::{FsClient, NetClient, get_dom, print, println};
use editor::LineEditor;

arkon_sdk::entry!(main);

fn main() -> i32 {
    let fs = FsClient::connect(0).ok();
    let net = NetClient::connect(1).ok();
    println!(
        "[ash] arkon-os Ring 3 shell (dom#{}) - type 'help' or 'exit'",
        get_dom()
    );

    let mut ed = LineEditor::new();
    let mut last_status = 0i32;

    while let Some(line) = ed.read_line("ash> ") {
        let cmd = line.trim();
        if cmd == "exit" || cmd == "quit" {
            break;
        }
        if !cmd.is_empty() {
            last_status = dispatch(cmd, fs.as_ref(), net.as_ref(), last_status);
        }
    }
    0
}

fn dispatch(cmd: &str, fs: Option<&FsClient>, net: Option<&NetClient>, last_status: i32) -> i32 {
    if let Some((left, right)) = cmd.split_once('|') {
        return builtins::cmd_pipeline(left, right);
    }

    match cmd {
        "help" => {
            println!(
                "ash commands: help | clear | ls | cat <f> | write <f> <txt> | rm <f> | mkbin <f> | mmaptest | heaptest | netstat | ping <ip> | dns <host> | udp <ip> <port> <msg> | status | run <app|/disk/f> [args] | <l> | <r> | exit"
            );
            0
        }
        "clear" => {
            print!("\x1b[2J\x1b[H");
            0
        }
        "ls" => {
            builtins::cmd_ls(fs);
            0
        }
        "mmaptest" => {
            builtins::cmd_mmaptest();
            0
        }
        "heaptest" => {
            builtins::cmd_heaptest();
            0
        }
        "netstat" => net_cmds::cmd_netstat(net),
        "status" => {
            println!("[ash] last exit={last_status}");
            0
        }
        c if c.starts_with("cat ") => {
            builtins::cmd_cat(fs, c.strip_prefix("cat ").unwrap_or("").trim());
            0
        }
        c if c.starts_with("write ") => {
            builtins::cmd_write(fs, c.strip_prefix("write ").unwrap_or(""));
            0
        }
        c if c.starts_with("rm ") => {
            builtins::cmd_rm(fs, c.strip_prefix("rm ").unwrap_or("").trim());
            0
        }
        c if c.starts_with("mkbin ") => {
            builtins::cmd_mkbin(fs, c.strip_prefix("mkbin ").unwrap_or(""));
            0
        }
        c if c.starts_with("ping ") => {
            net_cmds::cmd_ping(net, c.strip_prefix("ping ").unwrap_or("").trim())
        }
        c if c.starts_with("dns ") => {
            net_cmds::cmd_dns(net, c.strip_prefix("dns ").unwrap_or("").trim())
        }
        c if c.starts_with("udp ") => net_cmds::cmd_udp(net, c.strip_prefix("udp ").unwrap_or("")),
        c if c.starts_with("run ") => builtins::cmd_run(fs, c.strip_prefix("run ").unwrap_or("")),
        other => {
            println!("[ash] unknown '{other}' (try 'help')");
            -1
        }
    }
}
