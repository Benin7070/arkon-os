//! Byte-stream pipe helpers built over bounded capability IPC endpoints.

use hal::ipc::{IPC_MAX_DATA, IpcMessage};

use crate::{ipc_recv, ipc_send};

const PIPE_TAG_EOF: u64 = 0;
const PIPE_TAG_DATA: u64 = 1;

/// Write UTF-8/byte stream `data` in 64 B chunks across IPC handle `handle`.
pub fn pipe_write_all(handle: u32, data: &[u8]) -> Result<(), i64> {
    let mut off = 0usize;
    while off < data.len() {
        let chunk = (data.len() - off).min(IPC_MAX_DATA);
        let mut msg = IpcMessage::zeroed();
        msg.tag = PIPE_TAG_DATA;
        msg.len = chunk as u32;
        msg.data[..chunk].copy_from_slice(&data[off..off + chunk]);
        let res = ipc_send(handle, &msg);
        if res < 0 {
            return Err(res);
        }
        off += chunk;
    }
    Ok(())
}

/// Signal end-of-stream (`PIPE_TAG_EOF`) on pipe handle `handle`.
pub fn pipe_send_eof(handle: u32) -> i64 {
    let mut msg = IpcMessage::zeroed();
    msg.tag = PIPE_TAG_EOF;
    ipc_send(handle, &msg)
}

/// Receive one chunk from pipe `handle`, returning `Ok(0)` on clean EOF.
pub fn pipe_read_chunk(handle: u32, out: &mut [u8; IPC_MAX_DATA]) -> Result<usize, i64> {
    let mut msg = IpcMessage::zeroed();
    let res = ipc_recv(handle, &mut msg);
    if res < 0 {
        return Err(res);
    }
    if msg.tag == PIPE_TAG_EOF {
        return Ok(0);
    }
    let n = (msg.len as usize).min(IPC_MAX_DATA);
    out[..n].copy_from_slice(&msg.data[..n]);
    Ok(n)
}
