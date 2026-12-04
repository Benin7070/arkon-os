//! Naked `x86_64` exception, IRQ (`32..=71`), yield (`0x80`), and IPI trap entry stubs.

use core::arch::naked_asm;

use super::{post_switch_hook, trap_dispatch};

#[unsafe(naked)]
pub(crate) extern "C" fn common_trap_stub() {
    naked_asm!(
        "push rax",
        "push rbx",
        "push rcx",
        "push rdx",
        "push rsi",
        "push rdi",
        "push rbp",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov rdi, rsp",
        "mov rbp, rsp",
        "and rsp, -16",
        "call {dispatch}",
        "mov rbp, rax",
        "mov rsp, rax",
        "and rsp, -16",
        "call {post_switch}",
        "mov rsp, rbp",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rbp",
        "pop rdi",
        "pop rsi",
        "pop rdx",
        "pop rcx",
        "pop rbx",
        "pop rax",
        "add rsp, 16",
        "iretq",
        dispatch = sym trap_dispatch,
        post_switch = sym post_switch_hook,
    );
}

macro_rules! trap_no_err {
    ($name:ident, $vec:expr) => {
        #[unsafe(naked)]
        pub(super) extern "C" fn $name() {
            naked_asm!(
                "push 0",
                "push {vec}",
                "jmp {common}",
                vec = const $vec,
                common = sym common_trap_stub,
            );
        }
    };
}

macro_rules! trap_with_err {
    ($name:ident, $vec:expr) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            naked_asm!(
                "push {vec}",
                "jmp {common}",
                vec = const $vec,
                common = sym common_trap_stub,
            );
        }
    };
}

trap_no_err!(exc_0, 0);
trap_no_err!(exc_1, 1);
trap_no_err!(exc_2, 2);
trap_no_err!(exc_3, 3);
trap_no_err!(exc_4, 4);
trap_no_err!(exc_5, 5);
trap_no_err!(exc_6, 6);
trap_no_err!(exc_7, 7);
trap_with_err!(exc_8, 8);
trap_no_err!(exc_9, 9);
trap_with_err!(exc_10, 10);
trap_with_err!(exc_11, 11);
trap_with_err!(exc_12, 12);
trap_with_err!(exc_13, 13);
trap_with_err!(exc_14, 14);
trap_no_err!(exc_15, 15);
trap_no_err!(exc_16, 16);
trap_with_err!(exc_17, 17);
trap_no_err!(exc_18, 18);
trap_no_err!(exc_19, 19);
trap_no_err!(exc_20, 20);
trap_with_err!(exc_21, 21);
trap_no_err!(exc_22, 22);
trap_no_err!(exc_23, 23);
trap_no_err!(exc_24, 24);
trap_no_err!(exc_25, 25);
trap_no_err!(exc_26, 26);
trap_no_err!(exc_27, 27);
trap_no_err!(exc_28, 28);
trap_with_err!(exc_29, 29);
trap_with_err!(exc_30, 30);
trap_no_err!(exc_31, 31);

trap_no_err!(irq_32, 32);
trap_no_err!(irq_33, 33);
trap_no_err!(irq_34, 34);
trap_no_err!(irq_35, 35);
trap_no_err!(irq_36, 36);
trap_no_err!(irq_37, 37);
trap_no_err!(irq_38, 38);
trap_no_err!(irq_39, 39);
trap_no_err!(irq_40, 40);
trap_no_err!(irq_41, 41);
trap_no_err!(irq_42, 42);
trap_no_err!(irq_43, 43);
trap_no_err!(irq_44, 44);
trap_no_err!(irq_45, 45);
trap_no_err!(irq_46, 46);
trap_no_err!(irq_47, 47);

trap_no_err!(gsi_0, 48);
trap_no_err!(gsi_1, 49);
trap_no_err!(gsi_2, 50);
trap_no_err!(gsi_3, 51);
trap_no_err!(gsi_4, 52);
trap_no_err!(gsi_5, 53);
trap_no_err!(gsi_6, 54);
trap_no_err!(gsi_7, 55);
trap_no_err!(gsi_8, 56);
trap_no_err!(gsi_9, 57);
trap_no_err!(gsi_10, 58);
trap_no_err!(gsi_11, 59);
trap_no_err!(gsi_12, 60);
trap_no_err!(gsi_13, 61);
trap_no_err!(gsi_14, 62);
trap_no_err!(gsi_15, 63);
trap_no_err!(gsi_16, 64);
trap_no_err!(gsi_17, 65);
trap_no_err!(gsi_18, 66);
trap_no_err!(gsi_19, 67);
trap_no_err!(gsi_20, 68);
trap_no_err!(gsi_21, 69);
trap_no_err!(gsi_22, 70);
trap_no_err!(gsi_23, 71);

trap_no_err!(yield_trap, 0x80);
trap_no_err!(ipi_resched, 0xF0);
trap_no_err!(ipi_tlb, 0xF1);
trap_no_err!(apic_spurious, 0xFF);

pub(super) fn exc_table() -> [extern "C" fn(); 32] {
    [
        exc_0, exc_1, exc_2, exc_3, exc_4, exc_5, exc_6, exc_7, exc_8, exc_9, exc_10, exc_11,
        exc_12, exc_13, exc_14, exc_15, exc_16, exc_17, exc_18, exc_19, exc_20, exc_21, exc_22,
        exc_23, exc_24, exc_25, exc_26, exc_27, exc_28, exc_29, exc_30, exc_31,
    ]
}

pub(super) fn pic_table() -> [extern "C" fn(); 16] {
    [
        irq_32, irq_33, irq_34, irq_35, irq_36, irq_37, irq_38, irq_39, irq_40, irq_41, irq_42,
        irq_43, irq_44, irq_45, irq_46, irq_47,
    ]
}

pub(super) fn gsi_table() -> [extern "C" fn(); 24] {
    [
        gsi_0, gsi_1, gsi_2, gsi_3, gsi_4, gsi_5, gsi_6, gsi_7, gsi_8, gsi_9, gsi_10, gsi_11,
        gsi_12, gsi_13, gsi_14, gsi_15, gsi_16, gsi_17, gsi_18, gsi_19, gsi_20, gsi_21, gsi_22,
        gsi_23,
    ]
}
