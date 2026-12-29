//! ParsaOS kernel module: mmu (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// MMU (EL1, 4K granule) + physical frame allocator — milestone 3.
//
// Design choices (simplicity first, refine later):
// - T0SZ=25 => 39-bit VA, translation starts at level 1, so each L1
//   entry is a 1GB block. Two blocks identity-map everything we touch:
//     L1[0] 0x00000000..0x40000000  Device-nGnRE (GIC, UART, virtio...)
//     L1[1] 0x40000000..0x80000000  Normal WB cacheable (RAM, 512M fitted)
//   Identity mapping means enabling the MMU doesn't move the ground
//   under running code, stack, vectors or page tables themselves.
// - One extra L1 entry (index 64, VA 0x10_0000_0000) points to L2->L3
//   tables so we can map a single 4K page at a high VA as a proof that
//   real page-granular translation works, not just blocks.
// - MAIR: Attr0 = Device-nGnRE (0x04), Attr1 = Normal WB RA/WA (0xFF).
// - Kernel-only RW (AP=00), AF set (no access-flag faults), inner
//   shareable for RAM; device block PXN+UXN, RAM UXN (EL1 may execute).
// - TTBR1 walks disabled (EPD1); no ASIDs. Milestone 10 gives each
//   user process its own L1 table (see the userspace section): the
//   two kernel blocks above are copied in unchanged (AP=00, so EL0
//   cannot touch kernel/MMIO through the identity map) and a user
//   region is added at L1[2] via L2/L3 4K pages with EL0 AP bits.

pub(crate) const PAGE_SIZE: usize = 4096;
pub(crate) const ATTR_DEVICE: u64 = 0; // MAIR index 0
pub(crate) const ATTR_NORMAL: u64 = 1; // MAIR index 1

pub(crate) const DESC_VALID: u64 = 1 << 0;
pub(crate) const DESC_TABLE: u64 = 1 << 1; // table (L1/L2) or page (L3); 0 = block
pub(crate) const DESC_AF: u64 = 1 << 10;
pub(crate) const DESC_SH_INNER: u64 = 0b11 << 8;
pub(crate) const DESC_PXN: u64 = 1 << 53;
pub(crate) const DESC_UXN: u64 = 1 << 54;
/// AP[7:6]: 0b01 = EL1 RW + EL0 RW, 0b11 = EL1 RO + EL0 RO.
/// (0b00, the kernel blocks above, = EL1 RW, EL0 no access.)
pub(crate) const DESC_AP_EL0_RW: u64 = 0b01 << 6;
pub(crate) const DESC_AP_EL0_RO: u64 = 0b11 << 6;

/// Physical address of the kernel's own L1 table (identity-mapped, so
/// also its VA). Kernel tasks run with this in TTBR0; user tasks get
/// their own table and the scheduler swaps TTBR0 on every switch.
pub(crate) fn kernel_ttbr0() -> u64 {
    &raw const L1_TABLE as u64
}

pub(crate) fn block_desc(pa: u64, attr: u64, device: bool) -> u64 {
    let mut d = pa | DESC_VALID | (attr << 2) | DESC_AF;
    if device {
        d |= DESC_PXN | DESC_UXN; // never execute from MMIO
    } else {
        d |= DESC_SH_INNER | DESC_UXN; // RAM: shareable, EL1-exec only
    }
    d
}

pub(crate) fn table_desc(table_pa: u64) -> u64 {
    table_pa | DESC_VALID | DESC_TABLE | DESC_AF
}

pub(crate) fn page_desc(pa: u64) -> u64 {
    pa | DESC_VALID | DESC_TABLE | (ATTR_NORMAL << 2) | DESC_AF | DESC_SH_INNER | DESC_UXN
}

#[repr(C, align(4096))]
pub(crate) struct PageTable(pub(crate) [u64; 512]);

pub(crate) static mut L1_TABLE: PageTable = PageTable([0; 512]);
pub(crate) static mut L2_TABLE: PageTable = PageTable([0; 512]); // for high-VA test page
pub(crate) static mut L3_TABLE: PageTable = PageTable([0; 512]);

/// VA where the allocator self-test maps one frame (64GB, L1 index 64).
pub(crate) const TEST_VA: usize = 0x10_0000_0000;

pub(crate) fn mmu_init() {
    unsafe {
        let l1 = &raw mut L1_TABLE.0;
        let l2 = &raw mut L2_TABLE.0;
        let l3 = &raw mut L3_TABLE.0;
        (*l1)[0] = block_desc(0x0000_0000, ATTR_DEVICE, true);
        (*l1)[1] = block_desc(0x4000_0000, ATTR_NORMAL, false);
        // Milestone 29: QEMU virt's PCIe ECAM window sits at
        // 0x40_1000_0000 (L1 index 256); map its 1 GiB block as Device
        // so the xHCI driver can scan PCIe config space.
        (*l1)[256] = block_desc(0x40_0000_0000, ATTR_DEVICE, true);
        (*l1)[TEST_VA >> 30] = table_desc(l2 as u64);
        (*l2)[0] = table_desc(l3 as u64);
        // L3[0] filled in later by map_test_page(), once a frame is allocated.

        // MAIR_EL1: Attr0 Device-nGnRE, Attr1 Normal WB RA/WA.
        asm!("msr MAIR_EL1, {}", in(reg) 0xFF04u64);
        // TCR_EL1: T0SZ=25 (39-bit VA), WB RA/WA walks, inner shareable,
        // 4K granule (TG0=0), EPD1=1 (no TTBR1), IPS=40-bit PA.
        let tcr: u64 = 25 | (1 << 8) | (1 << 10) | (0b11 << 12) | (1 << 23) | (0b010 << 32);
        asm!("msr TCR_EL1, {}", in(reg) tcr);
        asm!("msr TTBR0_EL1, {}", in(reg) l1 as u64);

        // Make table writes visible, drop stale TLB entries, then enable.
        asm!("dsb sy");
        asm!("tlbi vmalle1");
        asm!("dsb sy");
        asm!("isb");

        let mut sctlr: u64;
        asm!("mrs {}, SCTLR_EL1", out(reg) sctlr);
        sctlr |= (1 << 0) | (1 << 2) | (1 << 12); // M (MMU) | C (D-cache) | I (I-cache)
        // SPAN=0: exception entry must not set PAN, because the write
        // syscall copies from a validated user buffer at EL1 (the user
        // pages are AP-accessible to EL1; PAN would block that copy).
        // Honest limitation: a future copy_from_user should toggle PAN
        // around the copy instead of leaving it off kernel-wide.
        sctlr &= !(1 << 23); // SPAN
        asm!("msr SCTLR_EL1, {}", in(reg) sctlr);
        asm!("isb");
    }
}

/// Map `frame_pa` at TEST_VA (4K page, Normal WB) and flush the TLB.
pub(crate) fn map_test_page(frame_pa: usize) {
    unsafe {
        let l3 = &raw mut L3_TABLE.0;
        (*l3)[0] = page_desc(frame_pa as u64);
        asm!("dsb sy");
        asm!("tlbi vmalle1is");
        asm!("dsb sy");
        asm!("isb");
    }
}

// ---------------------------------------------------------------------
// Physical frame allocator: bitmap over RAM beyond the kernel image.
// Region starts at the first 4K boundary after __stack_top and covers
// FRAME_COUNT frames (32MiB) — well inside QEMU virt's 512MiB at
// 0x40000000. First-fit allocation; frames are identity-mapped, so a
// frame's physical address is also its kernel virtual address.

pub(crate) const FRAME_COUNT: usize = 8192; // 8192 * 4K = 32MiB
pub(crate) static mut FRAME_BITMAP: [u64; FRAME_COUNT / 64] = [0; FRAME_COUNT / 64];
pub(crate) static mut FRAME_BASE: usize = 0;

extern "C" {
    static __stack_top: u8;
}

pub(crate) fn frame_alloc_init() -> usize {
    let top = unsafe { &__stack_top as *const u8 as usize };
    let base = (top + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    unsafe { FRAME_BASE = base };
    base
}

pub(crate) fn frame_alloc() -> Option<usize> {
    unsafe {
        let bitmap = &raw mut FRAME_BITMAP;
        for (i, word) in (*bitmap).iter_mut().enumerate() {
            if *word != u64::MAX {
                let bit = word.trailing_ones() as usize;
                *word |= 1 << bit;
                return Some(FRAME_BASE + (i * 64 + bit) * PAGE_SIZE);
            }
        }
        None
    }
}

pub(crate) fn frame_free(pa: usize) {
    unsafe {
        debug_assert!(pa >= FRAME_BASE && (pa - FRAME_BASE) % PAGE_SIZE == 0);
        let idx = (pa - FRAME_BASE) / PAGE_SIZE;
        debug_assert!(idx < FRAME_COUNT);
        let bitmap = &raw mut FRAME_BITMAP;
        (*bitmap)[idx / 64] &= !(1 << (idx % 64));
    }
}

pub(crate) fn frames_used() -> usize {
    unsafe {
        let bitmap = &raw const FRAME_BITMAP;
        (*bitmap).iter().map(|w| w.count_ones() as usize).sum()
    }
}

/// Boot self-test: alloc 4 frames, pattern write/read, free one,
/// realloc (first-fit must return the freed frame), map one frame at
/// TEST_VA and read/write it through the high virtual address.
/// Returns true only if every check passes.
pub(crate) fn allocator_self_test(uart: &mut Uart) -> bool {
    let mut ok = true;
    let mut frames = [0usize; 4];
    for (i, f) in frames.iter_mut().enumerate() {
        match frame_alloc() {
            Some(pa) => *f = pa,
            None => {
                let _ = writeln!(uart, "  frame alloc {} FAILED (out of frames)", i);
                return false;
            }
        }
    }
    // Distinct pattern per frame, first and last word.
    for (i, &pa) in frames.iter().enumerate() {
        let magic = 0xA5A5_0000_0000_0000u64 | (i as u64 + 1);
        unsafe {
            write_volatile(pa as *mut u64, magic);
            write_volatile((pa + PAGE_SIZE - 8) as *mut u64, magic ^ 0xFFFF_FFFF);
        }
    }
    for (i, &pa) in frames.iter().enumerate() {
        let magic = 0xA5A5_0000_0000_0000u64 | (i as u64 + 1);
        let (a, b) = unsafe {
            (
                read_volatile(pa as *const u64),
                read_volatile((pa + PAGE_SIZE - 8) as *const u64),
            )
        };
        if a != magic || b != magic ^ 0xFFFF_FFFF {
            let _ = writeln!(uart, "  frame {} pattern mismatch: {:#x} {:#x}", i, a, b);
            ok = false;
        }
    }
    // Free frame 1; first-fit realloc must hand the same frame back.
    frame_free(frames[1]);
    match frame_alloc() {
        Some(pa) if pa == frames[1] => {}
        other => {
            let _ = writeln!(uart, "  realloc mismatch: got {:?}, want {:#x}", other, frames[1]);
            ok = false;
        }
    }

    // High-VA mapping proof: map frame 0 at TEST_VA, write via VA,
    // read back via identity PA (and vice versa).
    map_test_page(frames[0]);
    let magic = 0x5041_5253_414F_5301u64; // "PARSAOS\x01"
    unsafe {
        write_volatile(TEST_VA as *mut u64, magic);
        let via_pa = read_volatile(frames[0] as *const u64);
        let via_va = read_volatile(TEST_VA as *const u64);
        if via_pa != magic || via_va != magic {
            let _ = writeln!(uart, "  high-VA test mismatch: pa={:#x} va={:#x}", via_pa, via_va);
            ok = false;
        } else {
            let _ = writeln!(
                uart,
                "  high-VA page {:#x} -> frame {:#x}: write/read OK",
                TEST_VA, frames[0]
            );
        }
    }

    for &pa in &frames {
        frame_free(pa);
    }
    if frames_used() != 0 {
        let _ = writeln!(uart, "  frames still used after free-all: {}", frames_used());
        ok = false;
    }
    ok
}

