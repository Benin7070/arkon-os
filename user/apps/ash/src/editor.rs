//! Interactive line editor with mid-line cursor movement and command history.

use alloc::string::String;
use alloc::vec::Vec;

use arkon_sdk::{print, println, read_console};

const MAX_HISTORY: usize = 16;
const MAX_LINE: usize = 192;

#[derive(Clone, Copy, PartialEq, Eq)]
enum EscSeq {
    None,
    Esc,
    Csi,
}

pub struct LineEditor {
    history: Vec<String>,
}

impl LineEditor {
    pub fn new() -> Self {
        Self {
            history: Vec::new(),
        }
    }

    pub fn read_line(&mut self, prompt: &str) -> Option<String> {
        print!("{prompt}");
        let mut buf: Vec<u8> = Vec::new();
        let mut cursor = 0usize;
        let mut hist_idx = self.history.len();
        let mut esc = EscSeq::None;
        let mut csi_buf = [0u8; 8];
        let mut csi_len = 0usize;
        let mut last_cr = false;

        loop {
            let mut ch = [0u8; 1];
            if read_console(&mut ch, true) <= 0 {
                continue;
            }
            let byte = ch[0];
            if byte == b'\n' && last_cr {
                last_cr = false;
                continue;
            }
            last_cr = byte == b'\r';

            match esc {
                EscSeq::Esc => {
                    if byte == b'[' {
                        esc = EscSeq::Csi;
                        csi_len = 0;
                    } else {
                        esc = EscSeq::None;
                    }
                    continue;
                }
                EscSeq::Csi => {
                    if !byte.is_ascii_alphabetic() && byte != b'~' {
                        if csi_len < csi_buf.len() {
                            csi_buf[csi_len] = byte;
                            csi_len += 1;
                        }
                        continue;
                    }
                    esc = EscSeq::None;
                    match byte {
                        b'D' => {
                            if cursor > 0 {
                                cursor -= 1;
                                print!("\x1b[D");
                            }
                        }
                        b'C' => {
                            if cursor < buf.len() {
                                cursor += 1;
                                print!("\x1b[C");
                            }
                        }
                        b'H' => {
                            if cursor > 0 {
                                print!("\x1b[{cursor}D");
                                cursor = 0;
                            }
                        }
                        b'F' => {
                            if cursor < buf.len() {
                                let delta = buf.len() - cursor;
                                print!("\x1b[{delta}C");
                                cursor = buf.len();
                            }
                        }
                        b'A' if !self.history.is_empty() => {
                            if hist_idx > 0 {
                                hist_idx -= 1;
                                buf.clear();
                                buf.extend_from_slice(self.history[hist_idx].as_bytes());
                                cursor = buf.len();
                                redraw(prompt, &buf, cursor);
                            }
                        }
                        b'B' if !self.history.is_empty() => {
                            if hist_idx + 1 < self.history.len() {
                                hist_idx += 1;
                                buf.clear();
                                buf.extend_from_slice(self.history[hist_idx].as_bytes());
                            } else {
                                hist_idx = self.history.len();
                                buf.clear();
                            }
                            cursor = buf.len();
                            redraw(prompt, &buf, cursor);
                        }
                        b'~' if csi_len == 1 && csi_buf[0] == b'3' && cursor < buf.len() => {
                            buf.remove(cursor);
                            redraw(prompt, &buf, cursor);
                        }
                        _ => {}
                    }
                    continue;
                }
                EscSeq::None => {}
            }

            if byte == 0x1B {
                esc = EscSeq::Esc;
                continue;
            }

            match byte {
                b'\r' | b'\n' => {
                    println!();
                    let line = String::from(core::str::from_utf8(&buf).unwrap_or("").trim());
                    if !line.is_empty()
                        && self.history.last().is_none_or(|prev| prev.as_str() != line)
                    {
                        if self.history.len() >= MAX_HISTORY {
                            self.history.remove(0);
                        }
                        self.history.push(line.clone());
                    }
                    return Some(line);
                }
                0x0C => {
                    print!("\x1b[2J\x1b[H");
                    redraw(prompt, &buf, cursor);
                }
                0x08 | 0x7f => {
                    if cursor > 0 {
                        cursor -= 1;
                        buf.remove(cursor);
                        redraw(prompt, &buf, cursor);
                    }
                }
                0x20..=0x7E if buf.len() < MAX_LINE => {
                    if cursor == buf.len() {
                        buf.push(byte);
                        cursor += 1;
                        let _ = arkon_sdk::write(&[byte]);
                    } else {
                        buf.insert(cursor, byte);
                        cursor += 1;
                        redraw(prompt, &buf, cursor);
                    }
                }
                _ => {}
            }
        }
    }
}

fn redraw(prompt: &str, buf: &[u8], cursor: usize) {
    let text = core::str::from_utf8(buf).unwrap_or("");
    print!("\r{prompt}{text}\x1b[K");
    if cursor < buf.len() {
        let back = buf.len() - cursor;
        print!("\x1b[{back}D");
    }
}
