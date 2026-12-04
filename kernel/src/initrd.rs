//! Zero-allocation USTAR tar archive reader for Limine boot initrd modules.

use core::sync::atomic::{AtomicUsize, Ordering};

const BLOCK_SIZE: usize = 512;

static INITRD_PTR: AtomicUsize = AtomicUsize::new(0);
static INITRD_LEN: AtomicUsize = AtomicUsize::new(0);

/// Register the immutable boot initrd archive slice (called once during boot).
pub fn init(archive: &'static [u8]) {
    INITRD_PTR.store(archive.as_ptr() as usize, Ordering::Release);
    INITRD_LEN.store(archive.len(), Ordering::Release);
}

/// Retrieve the registered boot initrd archive slice, if loaded.
pub fn get() -> Option<&'static [u8]> {
    let ptr = INITRD_PTR.load(Ordering::Acquire);
    let len = INITRD_LEN.load(Ordering::Acquire);
    if ptr == 0 || len == 0 {
        return None;
    }
    // SAFETY: registered once from Limine's boot-time module HHDM memory.
    Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len) })
}

/// Look up `(static_name, elf_bytes)` for an application inside the registered boot initrd archive.
pub fn find_entry(target: &str) -> Option<(&'static str, &'static [u8])> {
    let archive = get()?;
    let mut matched = None;
    for_each_file(archive, |name, data| {
        if name == target && matched.is_none() {
            matched = Some((name, data));
        }
    });
    matched
}

pub fn find_file<'a>(archive: &'a [u8], target: &str) -> Option<&'a [u8]> {
    let mut matched = None;
    for_each_file(archive, |name, data| {
        if name == target && matched.is_none() {
            matched = Some(data);
        }
    });
    matched
}

pub fn count_files(archive: &[u8]) -> usize {
    let mut count = 0usize;
    for_each_file(archive, |_, _| count += 1);
    count
}

/// Return the `(name, byte_len)` of entry `index` inside the registered boot initrd.
pub fn entry_at(index: usize) -> Option<(&'static str, usize)> {
    let archive = get()?;
    let mut seen = 0usize;
    let mut found = None;
    for_each_file(archive, |name, data| {
        if seen == index && found.is_none() {
            found = Some((name, data.len()));
        }
        seen += 1;
    });
    found
}

pub fn for_each_file<'a>(archive: &'a [u8], mut f: impl FnMut(&'a str, &'a [u8])) {
    let mut offset = 0usize;
    while offset.saturating_add(BLOCK_SIZE) <= archive.len() {
        let hdr = &archive[offset..offset + BLOCK_SIZE];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        if &hdr[257..262] != b"ustar" {
            break;
        }

        let Some(size) = parse_octal(&hdr[124..136]) else {
            break;
        };
        let data_start = offset + BLOCK_SIZE;
        let Some(data_end) = data_start.checked_add(size) else {
            break;
        };
        if data_end > archive.len() {
            break;
        }

        let raw_name = cstr_prefix(&hdr[0..100]);
        let name = core::str::from_utf8(raw_name)
            .unwrap_or("")
            .trim_start_matches("./");
        let typeflag = hdr[156];
        if (typeflag == b'0' || typeflag == 0) && !name.is_empty() {
            f(name, &archive[data_start..data_end]);
        }

        let aligned = size.div_ceil(BLOCK_SIZE) * BLOCK_SIZE;
        let Some(next) = data_start.checked_add(aligned) else {
            break;
        };
        offset = next;
    }
}

fn cstr_prefix(bytes: &[u8]) -> &[u8] {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..len]
}

fn parse_octal(bytes: &[u8]) -> Option<usize> {
    let mut val = 0usize;
    let mut saw_digit = false;
    for &b in bytes {
        if b == 0 || b == b' ' {
            if saw_digit {
                break;
            }
            continue;
        }
        if !(b'0'..=b'7').contains(&b) {
            return None;
        }
        saw_digit = true;
        val = val.checked_mul(8)?.checked_add((b - b'0') as usize)?;
    }
    Some(val)
}
