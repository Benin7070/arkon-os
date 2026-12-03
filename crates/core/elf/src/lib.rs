//! Zero-allocation `ELF64` parser and `W^X` validator for Ring 3 executables.

#![no_std]

use hal::addr::PAGE_SIZE;
use hal::paging::PageFlags;

pub const MAX_LOAD_SEGMENTS: usize = 8;
pub const USER_SPACE_LIMIT: u64 = 0x0000_8000_0000_0000;

const ELF_MAGIC: [u8; 4] = *b"\x7fELF";
const ELF_CLASS_64: u8 = 2;
const ELF_DATA_LSB: u8 = 1;
const ELF_TYPE_EXEC: u16 = 2;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 1 << 0;
const PF_W: u32 = 1 << 1;
const EHDR_SIZE: usize = 64;
const PHDR_MIN_SIZE: usize = 56;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum ArchMachine {
    X86_64 = 62,
    Aarch64 = 183,
}

impl ArchMachine {
    pub const fn current() -> Option<Self> {
        #[cfg(target_arch = "x86_64")]
        {
            Some(Self::X86_64)
        }
        #[cfg(target_arch = "aarch64")]
        {
            Some(Self::Aarch64)
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElfError {
    TooSmall,
    BadMagic,
    NotElf64,
    NotLittleEndian,
    NotExecutable,
    UnsupportedArch,
    BadProgramHeader,
    TooManySegments,
    WxViolation,
    OverlappingSegments,
    AddressOverflow,
    OutOfUserSpace,
    BadEntryPoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadSegment {
    pub vaddr: u64,
    pub file_offset: usize,
    pub file_size: usize,
    pub mem_size: usize,
    pub flags: PageFlags,
}

pub struct Elf64Image<'a> {
    pub entry: u64,
    segments: [Option<LoadSegment>; MAX_LOAD_SEGMENTS],
    count: usize,
    raw: &'a [u8],
}

impl<'a> Elf64Image<'a> {
    pub fn parse(raw: &'a [u8], expected_arch: ArchMachine) -> Result<Self, ElfError> {
        if raw.len() < EHDR_SIZE {
            return Err(ElfError::TooSmall);
        }
        if raw[0..4] != ELF_MAGIC {
            return Err(ElfError::BadMagic);
        }
        if raw[4] != ELF_CLASS_64 {
            return Err(ElfError::NotElf64);
        }
        if raw[5] != ELF_DATA_LSB {
            return Err(ElfError::NotLittleEndian);
        }
        if read_u16(raw, 16) != ELF_TYPE_EXEC {
            return Err(ElfError::NotExecutable);
        }
        if read_u16(raw, 18) != expected_arch as u16 {
            return Err(ElfError::UnsupportedArch);
        }

        let entry = read_u64(raw, 24);
        let phoff = read_u64(raw, 32) as usize;
        let phentsize = read_u16(raw, 54) as usize;
        let phnum = read_u16(raw, 56) as usize;

        if phnum == 0 || phentsize < PHDR_MIN_SIZE {
            return Err(ElfError::BadProgramHeader);
        }
        let ph_total = phnum
            .checked_mul(phentsize)
            .ok_or(ElfError::BadProgramHeader)?;
        let ph_end = phoff
            .checked_add(ph_total)
            .ok_or(ElfError::BadProgramHeader)?;
        if ph_end > raw.len() {
            return Err(ElfError::BadProgramHeader);
        }

        let mut segments: [Option<LoadSegment>; MAX_LOAD_SEGMENTS] = [None; MAX_LOAD_SEGMENTS];
        let mut count = 0usize;
        let mut entry_executable = false;

        for idx in 0..phnum {
            let off = phoff + idx * phentsize;
            let p_type = read_u32(raw, off);
            if p_type != PT_LOAD {
                continue;
            }
            let p_flags = read_u32(raw, off + 4);
            let p_offset = read_u64(raw, off + 8) as usize;
            let p_vaddr = read_u64(raw, off + 16);
            let p_filesz = read_u64(raw, off + 32) as usize;
            let p_memsz = read_u64(raw, off + 40) as usize;

            if p_memsz == 0 {
                continue;
            }
            if count >= MAX_LOAD_SEGMENTS {
                return Err(ElfError::TooManySegments);
            }
            if p_filesz > p_memsz {
                return Err(ElfError::BadProgramHeader);
            }
            let file_end = p_offset
                .checked_add(p_filesz)
                .ok_or(ElfError::AddressOverflow)?;
            if file_end > raw.len() {
                return Err(ElfError::BadProgramHeader);
            }
            let seg_end = p_vaddr
                .checked_add(p_memsz as u64)
                .ok_or(ElfError::AddressOverflow)?;
            if p_vaddr < PAGE_SIZE || seg_end > USER_SPACE_LIMIT {
                return Err(ElfError::OutOfUserSpace);
            }

            let is_write = (p_flags & PF_W) != 0;
            let is_exec = (p_flags & PF_X) != 0;
            if is_write && is_exec {
                return Err(ElfError::WxViolation);
            }
            let page_flags = if is_exec {
                PageFlags::user_rx()
            } else if is_write {
                PageFlags::user_rw()
            } else {
                PageFlags::user_ro()
            };

            let start_page = p_vaddr & !(PAGE_SIZE - 1);
            let end_page = seg_end.saturating_add(PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
            for prev in segments[..count].iter().flatten() {
                let prev_start = prev.vaddr & !(PAGE_SIZE - 1);
                let prev_end = (prev.vaddr + prev.mem_size as u64).saturating_add(PAGE_SIZE - 1)
                    & !(PAGE_SIZE - 1);
                if start_page < prev_end && prev_start < end_page {
                    return Err(ElfError::OverlappingSegments);
                }
            }

            if is_exec && entry >= p_vaddr && entry < seg_end {
                entry_executable = true;
            }

            segments[count] = Some(LoadSegment {
                vaddr: p_vaddr,
                file_offset: p_offset,
                file_size: p_filesz,
                mem_size: p_memsz,
                flags: page_flags,
            });
            count += 1;
        }

        if count == 0 || !entry_executable {
            return Err(ElfError::BadEntryPoint);
        }

        Ok(Self {
            entry,
            segments,
            count,
            raw,
        })
    }

    pub fn segments(&self) -> impl Iterator<Item = &LoadSegment> {
        self.segments[..self.count].iter().flatten()
    }

    pub fn segment_bytes(&self, seg: &LoadSegment) -> &'a [u8] {
        &self.raw[seg.file_offset..seg.file_offset + seg.file_size]
    }
}

fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_elf(entry: u64, vaddr: u64, memsz: u64, flags: u32) -> [u8; 192] {
        let mut buf = [0u8; 192];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELF_CLASS_64;
        buf[5] = ELF_DATA_LSB;
        buf[16..18].copy_from_slice(&ELF_TYPE_EXEC.to_le_bytes());
        buf[18..20].copy_from_slice(&(ArchMachine::X86_64 as u16).to_le_bytes());
        buf[24..32].copy_from_slice(&entry.to_le_bytes());
        buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        buf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        buf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

        let p = 64;
        buf[p..p + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        buf[p + 4..p + 8].copy_from_slice(&flags.to_le_bytes());
        buf[p + 8..p + 16].copy_from_slice(&128u64.to_le_bytes()); // p_offset
        buf[p + 16..p + 24].copy_from_slice(&vaddr.to_le_bytes());
        buf[p + 32..p + 40].copy_from_slice(&32u64.to_le_bytes()); // p_filesz
        buf[p + 40..p + 48].copy_from_slice(&memsz.to_le_bytes());
        buf[128] = 0xC3;
        buf
    }

    #[test]
    fn parses_valid_rx_segment() {
        let raw = fake_elf(0x0040_0000, 0x0040_0000, 128, PF_X | 4);
        let elf = Elf64Image::parse(&raw, ArchMachine::X86_64).expect("valid elf");
        assert_eq!(elf.entry, 0x0040_0000);
        let segs: [&LoadSegment; 1] = [elf.segments().next().unwrap()];
        assert_eq!(segs[0].flags, PageFlags::user_rx());
        assert_eq!(elf.segment_bytes(segs[0])[0], 0xC3);
    }

    #[test]
    fn rejects_wx_kernel_addr_and_non_exec_entry() {
        let wx = fake_elf(0x0040_0000, 0x0040_0000, 64, PF_W | PF_X | 4);
        assert_eq!(
            Elf64Image::parse(&wx, ArchMachine::X86_64).err(),
            Some(ElfError::WxViolation)
        );

        let kern = fake_elf(0xffff_8000_0000_0000, 0xffff_8000_0000_0000, 64, PF_X | 4);
        assert_eq!(
            Elf64Image::parse(&kern, ArchMachine::X86_64).err(),
            Some(ElfError::OutOfUserSpace)
        );

        let rw_entry = fake_elf(0x0040_0000, 0x0040_0000, 64, PF_W | 4);
        assert_eq!(
            Elf64Image::parse(&rw_entry, ArchMachine::X86_64).err(),
            Some(ElfError::BadEntryPoint)
        );
    }
}
