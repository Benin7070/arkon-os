//! Per-CPU Global Descriptor Table (GDT) and Task State Segment (TSS) for SMP.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::size_of;

use hal::task::MAX_CPUS;

pub const KERNEL_CODE_SEL: u16 = 0x08;
pub const KERNEL_DATA_SEL: u16 = 0x10;
pub const USER_DATA_SEL: u16 = 0x18 | 3;
pub const USER_CODE_SEL: u16 = 0x20 | 3;
pub const TSS_SEL: u16 = 0x28;
pub const DOUBLE_FAULT_IST_INDEX: u8 = 1;

const DOUBLE_FAULT_STACK_SIZE: usize = 4096 * 4;

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
struct GdtTable([u64; 7]);

#[repr(C, packed)]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

static DF_STACKS: SyncCell<[IstStack; MAX_CPUS]> = SyncCell(UnsafeCell::new(
    [IstStack([0; DOUBLE_FAULT_STACK_SIZE]); MAX_CPUS],
));
static TSSS: SyncCell<[Tss; MAX_CPUS]> = SyncCell(UnsafeCell::new([Tss::empty(); MAX_CPUS]));
static GDTS: SyncCell<[GdtTable; MAX_CPUS]> =
    SyncCell(UnsafeCell::new([GdtTable([0; 7]); MAX_CPUS]));

/// Update `TSS.rsp[0]` on `cpu_id` used on Ring 3 -> Ring 0 traps.
pub fn set_rsp0_on(cpu_id: usize, stack_top: u64) {
    if cpu_id < MAX_CPUS {
        // SAFETY: each `cpu_id` only writes its own `TSSS[cpu_id]`.
        unsafe {
            (*TSSS.0.get())[cpu_id].rsp[0] = stack_top;
        }
    }
}

/// Update `TSS.rsp[0]` on CPU 0 (convenience wrapper).
pub fn set_rsp0(stack_top: u64) {
    set_rsp0_on(0, stack_top);
}

const fn encode_tss_descriptor(base: u64, limit: u32) -> [u64; 2] {
    let limit_low = (limit & 0xFFFF) as u64;
    let limit_high = (((limit >> 16) & 0xF) as u64) << 48;
    let base_low = (base & 0xFF_FFFF) << 16;
    let base_mid = ((base >> 24) & 0xFF) << 56;
    let access = 0x89u64 << 40;
    let low = limit_low | base_low | access | limit_high | base_mid;
    let high = base >> 32;
    [low, high]
}

/// Initialize BSP GDT + TSS (`cpu_id = 0`).
pub fn init() {
    init_cpu(0);
}

/// Initialize per-CPU GDT + TSS + IST1 Double-Fault stack and load `GDTR`/`TR`.
pub fn init_cpu(cpu_id: usize) {
    assert!(cpu_id < MAX_CPUS, "cpu_id out of range");
    unsafe {
        let df_base = (*DF_STACKS.0.get()).as_ptr().add(cpu_id) as u64;
        let df_top = df_base + DOUBLE_FAULT_STACK_SIZE as u64;
        let tss = &mut (*TSSS.0.get())[cpu_id];
        *tss = Tss::empty();
        tss.ist[(DOUBLE_FAULT_IST_INDEX - 1) as usize] = df_top;

        let tss_addr = tss as *const Tss as u64;
        let [tss_low, tss_high] = encode_tss_descriptor(tss_addr, (size_of::<Tss>() - 1) as u32);

        let gdt = &mut (*GDTS.0.get())[cpu_id];
        gdt.0 = [
            0,
            0x00AF_9A00_0000_FFFF,
            0x00CF_9200_0000_FFFF,
            0x00CF_F200_0000_FFFF,
            0x00AF_FA00_0000_FFFF,
            tss_low,
            tss_high,
        ];

        let gdtr = DescriptorTablePointer {
            limit: (size_of::<GdtTable>() - 1) as u16,
            base: gdt as *const GdtTable as u64,
        };

        asm!(
            "lgdt [{gdtr}]",
            "push {kcode}",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            "mov ds, {kdata:x}",
            "mov es, {kdata:x}",
            "mov ss, {kdata:x}",
            "xor eax, eax",
            "mov fs, ax",
            "mov gs, ax",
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
