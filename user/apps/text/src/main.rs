#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use arkon_sdk::pipe::{pipe_read_chunk, pipe_send_eof, pipe_write_all};
use arkon_sdk::{IPC_MAX_DATA, args_str, ipc_close, print};

arkon_sdk::entry!(main);

fn read_pipe_all(handle: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; IPC_MAX_DATA];
    while let Ok(n) = pipe_read_chunk(handle, &mut chunk) {
        if n == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..n]);
    }
    let _ = ipc_close(handle);
    out
}

fn emit(pipe_out: bool, bytes: &[u8]) {
    if pipe_out {
        let _ = pipe_write_all(0, bytes);
        let _ = pipe_send_eof(0);
        let _ = ipc_close(0);
    } else if let Ok(s) = core::str::from_utf8(bytes) {
        print!("{s}");
    }
}

fn main() -> i32 {
    let raw = args_str().trim();
    let (pipe_out, pipe_in, cmdline) = if let Some(rest) = raw.strip_prefix("pipe-out:") {
        (true, false, rest.trim())
    } else if let Some(rest) = raw.strip_prefix("pipe-in:") {
        (false, true, rest.trim())
    } else {
        (false, false, raw)
    };

    let mut parts = cmdline.splitn(2, ' ');
    let op = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();

    match op {
        "echo" => {
            let mut out = String::from(rest);
            out.push('\n');
            emit(pipe_out, out.as_bytes());
            0
        }
        "upper" => {
            let src = if pipe_in {
                read_pipe_all(0)
            } else {
                let mut v = Vec::from(rest.as_bytes());
                v.push(b'\n');
                v
            };
            let converted: Vec<u8> = src.into_iter().map(|b| b.to_ascii_uppercase()).collect();
            emit(pipe_out, &converted);
            0
        }
        "wc" => {
            let src = if pipe_in {
                read_pipe_all(0)
            } else {
                Vec::from(rest.as_bytes())
            };
            let lines = src.iter().filter(|&&b| b == b'\n').count();
            let words = core::str::from_utf8(&src)
                .map(|s| s.split_whitespace().count())
                .unwrap_or(0);
            let report = alloc::format!("lines={} words={} bytes={}\n", lines, words, src.len());
            emit(pipe_out, report.as_bytes());
            0
        }
        "exit" => rest.parse::<i32>().unwrap_or(0),
        _ => {
            let msg = alloc::format!("[text] args='{cmdline}'\n");
            emit(pipe_out, msg.as_bytes());
            0
        }
    }
}
