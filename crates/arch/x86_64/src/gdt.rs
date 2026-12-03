//! `x86_64` Global Descriptor Table (GDT) and Task State Segment (TSS).

use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::size_of;

/// Kernel code segment selector (GDT index 1, RPL 0).
pub const KERNEL_CODE_SEL: u16 = 0x08;
/// Kernel data segment selector (GDT index 2, RPL 0).
pub const KERNEL_DATA_SEL: u16 = 0x10;
/// User data segment selector (GDT index 3, RPL 3).
pub const USER_DATA_SEL: u16 = 0x18 | 3;
/// User code segment selector (GDT index 4, RPL 3).
pub const USER_CODE_SEL: u16 = 0x20 | 3;
/// 64-bit TSS selector (GDT index 5, RPL 0).
pub const TSS_SEL: u16 = 0x28;

/// Dedicated IST1 stack index used for Double Fault (`#DF`) handling.
pub const DOUBLE_FAULT_IST_INDEX: u8 = 1;

const DOUBLE_FAULT_STACK_SIZE: usize = 4096 * 4;

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

#[repr(C, align(16))]
struct IstStack([u8; DOUBLE_FAULT_STACK_SIZE]);

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Tss {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

impl Tss {
    const fn empty() -> Self {
        Self {
            reserved0: 0,
            rsp: [0; 3],
            reserved1: 0,
            ist: [0; 7],
            reserved2: 0,
            reserved3: 0,
            iomap_base: size_of::<Self>() as u16,
        }
    }
}

#[repr(C, align(16))]
struct GdtTable([u64; 7]);

#[repr(C, packed)]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

static DF_STACK: SyncCell<IstStack> =
    SyncCell(UnsafeCell::new(IstStack([0; DOUBLE_FAULT_STACK_SIZE])));
static TSS: SyncCell<Tss> = SyncCell(UnsafeCell::new(Tss::empty()));
static GDT: SyncCell<GdtTable> = SyncCell(UnsafeCell::new(GdtTable([0; 7])));

/// Update `TSS.rsp[0]` used by the CPU on Ring 3 -> Ring 0 interrupts and faults.
pub fn set_rsp0(stack_top: u64) {
    unsafe {
        (*TSS.0.get()).rsp[0] = stack_top;
    }
}

/// Encode a 16-byte 64-bit Available TSS GDT descriptor (`[low, high]`).
const fn encode_tss_descriptor(base: u64, limit: u32) -> [u64; 2] {
    let limit_low = (limit & 0xFFFF) as u64;
    let limit_high = (((limit >> 16) & 0xF) as u64) << 48;
    let base_low = (base & 0xFF_FFFF) << 16;
    let base_mid = ((base >> 24) & 0xFF) << 56;
    // Present=1, DPL=0, S=0, Type=0b1001 (64-bit Available TSS)
    let access = 0x89u64 << 40;

    let low = limit_low | base_low | access | limit_high | base_mid;
    let high = base >> 32;
    [low, high]
}

/// Initialize the GDT, populate IST1 in the TSS, load `GDTR` and `TR`, and reload segment registers.
pub fn init() {
    unsafe {
        let df_stack_top = DF_STACK.0.get() as u64 + DOUBLE_FAULT_STACK_SIZE as u64;
        let tss = &mut *TSS.0.get();
        *tss = Tss::empty();
        tss.ist[(DOUBLE_FAULT_IST_INDEX - 1) as usize] = df_stack_top;

        let tss_addr = TSS.0.get() as u64;
        let tss_limit = (size_of::<Tss>() - 1) as u32;
        let [tss_low, tss_high] = encode_tss_descriptor(tss_addr, tss_limit);

        let gdt = &mut *GDT.0.get();
        gdt.0 = [
            0,                     // 0x00: Null
            0x00AF_9A00_0000_FFFF, // 0x08: Kernel Code 64-bit
            0x00CF_9200_0000_FFFF, // 0x10: Kernel Data 64-bit
            0x00CF_F200_0000_FFFF, // 0x18: User Data 64-bit
            0x00AF_FA00_0000_FFFF, // 0x20: User Code 64-bit
            tss_low,               // 0x28: TSS (low)
            tss_high,              // 0x30: TSS (high)
        ];

        let gdtr = DescriptorTablePointer {
            limit: (size_of::<GdtTable>() - 1) as u16,
            base: GDT.0.get() as u64,
        };

        asm!(
            "lgdt [{gdtr}]",
            // Reload CS via far return
            "push {kcode}",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            // Reload data segments
            "mov ds, {kdata:x}",
            "mov es, {kdata:x}",
            "mov ss, {kdata:x}",
            "xor eax, eax",
            "mov fs, ax",
            "mov gs, ax",
            // Load TSS
            "ltr {tss:x}",
            gdtr = in(reg) &gdtr,
            kcode = const KERNEL_CODE_SEL as u64,
            kdata = in(reg) KERNEL_DATA_SEL,
            tss = in(reg) TSS_SEL,
            out("rax") _,
            options(preserves_flags),
        );
    }
}
