//! ParsaOS kernel module: heap (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// Kernel heap — milestone 5.
//
// A first-fit free-list allocator over a contiguous run of frames
// (16 MiB), registered as #[global_allocator] so `alloc` works:
// Box, Vec, String, BTreeMap, and the vendored RTL shaping module.
//
// Block layout: every block (free or used) starts with its total size.
// Free blocks also store the next free block address (address-ordered
// list, so freeing coalesces with neighbours). An allocation places a
// 16-byte header (block_start, block_size) immediately before the
// payload, which may be aligned up inside the block; dealloc recovers
// the block from that header, so any Layout alignment works.
//
// Locking: a spinlock with IRQs masked while held (single core; this
// makes alloc-from-IRQ safe against interrupting a held lock).

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::AtomicBool;

pub(crate) const HEAP_FRAMES: usize = 4096; // 4096 * 4K = 16 MiB
pub(crate) const HEAP_MIN_BLOCK: usize = 32;

pub(crate) struct Heap {
    pub(crate) lock: AtomicBool,
    pub(crate) free_head: AtomicU64, // address of first free block, 0 = none
    pub(crate) base: AtomicU64,
    pub(crate) size: AtomicU64,
}

#[global_allocator]
pub(crate) static HEAP: Heap = Heap {
    lock: AtomicBool::new(false),
    free_head: AtomicU64::new(0),
    base: AtomicU64::new(0),
    size: AtomicU64::new(0),
};

pub(crate) struct HeapGuard {
    pub(crate) daif: u64,
}

impl Heap {
    pub(crate) fn lock(&self) -> HeapGuard {
        let daif: u64;
        unsafe {
            asm!("mrs {}, DAIF", out(reg) daif);
            asm!("msr DAIFSet, #2"); // mask IRQs while holding the lock
        }
        while self
            .lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        HeapGuard { daif }
    }
}

impl Drop for HeapGuard {
    fn drop(&mut self) {
        HEAP.lock.store(false, Ordering::Release);
        unsafe { asm!("msr DAIF, {}", in(reg) self.daif) };
    }
}

pub(crate) fn align_up(v: usize, a: usize) -> usize {
    (v + a - 1) & !(a - 1)
}

/// Reserve contiguous frames and seed the free list with one big block.
/// Must run after frame_alloc_init (and after the framebuffer, so its
/// contiguous run is not fragmented). Returns (base, size) or None.
pub(crate) fn heap_init() -> Option<(usize, usize)> {
    let mut base = 0usize;
    for i in 0..HEAP_FRAMES {
        match frame_alloc() {
            Some(pa) => {
                if i == 0 {
                    base = pa;
                } else if pa != base + i * PAGE_SIZE {
                    return None; // not contiguous (should not happen yet)
                }
            }
            None => return None,
        }
    }
    let size = HEAP_FRAMES * PAGE_SIZE;
    unsafe {
        write_volatile(base as *mut u64, size as u64); // block size
        write_volatile((base + 8) as *mut u64, 0); // next = null
    }
    HEAP.base.store(base as u64, Ordering::Relaxed);
    HEAP.size.store(size as u64, Ordering::Relaxed);
    HEAP.free_head.store(base as u64, Ordering::Relaxed);
    Some((base, size))
}

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _guard = self.lock();
        let align = layout.align().max(16);
        let mut prev: usize = 0;
        let mut cur = self.free_head.load(Ordering::Relaxed) as usize;
        while cur != 0 {
            let block_size = read_volatile(cur as *const u64) as usize;
            let next = read_volatile((cur + 8) as *const u64) as usize;
            // Payload starts after a 16-byte header, aligned up.
            let payload = align_up(cur + 16, align);
            let need_end = payload + align_up(layout.size().max(1), 16);
            if need_end <= cur + block_size {
                // Carve [cur, used_end) out of this free block.
                let mut used_end = need_end;
                if cur + block_size - used_end >= HEAP_MIN_BLOCK {
                    // Split: remainder stays a free block.
                    let rem = used_end;
                    let rem_size = cur + block_size - rem;
                    write_volatile(rem as *mut u64, rem_size as u64);
                    write_volatile((rem + 8) as *mut u64, next as u64);
                    if prev == 0 {
                        self.free_head.store(rem as u64, Ordering::Relaxed);
                    } else {
                        write_volatile((prev + 8) as *mut u64, rem as u64);
                    }
                } else {
                    // Take the whole block.
                    used_end = cur + block_size;
                    if prev == 0 {
                        self.free_head.store(next as u64, Ordering::Relaxed);
                    } else {
                        write_volatile((prev + 8) as *mut u64, next as u64);
                    }
                }
                // Header immediately before payload: block start + size.
                write_volatile((payload - 16) as *mut u64, cur as u64);
                write_volatile((payload - 8) as *mut u64, (used_end - cur) as u64);
                return payload as *mut u8;
            }
            prev = cur;
            cur = next;
        }
        core::ptr::null_mut() // OOM: alloc error handler / caller decides
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let _guard = self.lock();
        let payload = ptr as usize;
        let block = read_volatile((payload - 16) as *const u64) as usize;
        let block_size = read_volatile((payload - 8) as *const u64) as usize;
        // Insert address-ordered, coalescing with neighbours.
        let mut prev: usize = 0;
        let mut cur = self.free_head.load(Ordering::Relaxed) as usize;
        while cur != 0 && cur < block {
            prev = cur;
            cur = read_volatile((cur + 8) as *const u64) as usize;
        }
        let mut start = block;
        let mut size = block_size;
        // Merge with following block if adjacent.
        if cur != 0 && block + block_size == cur {
            size += read_volatile(cur as *const u64) as usize;
            cur = read_volatile((cur + 8) as *const u64) as usize;
        }
        // Merge with preceding block if adjacent.
        if prev != 0 {
            let prev_size = read_volatile(prev as *const u64) as usize;
            if prev + prev_size == block {
                start = prev;
                size += prev_size;
                write_volatile(start as *mut u64, size as u64);
                write_volatile((start + 8) as *mut u64, cur as u64);
                return;
            }
        }
        write_volatile(start as *mut u64, size as u64);
        write_volatile((start + 8) as *mut u64, cur as u64);
        if prev == 0 {
            self.free_head.store(start as u64, Ordering::Relaxed);
        } else {
            write_volatile((prev + 8) as *mut u64, start as u64);
        }
    }
}

/// Largest free block / total free bytes, for the self-test report.
pub(crate) fn heap_free_stats() -> (usize, usize) {
    let _guard = HEAP.lock();
    let mut total = 0usize;
    let mut largest = 0usize;
    let mut cur = HEAP.free_head.load(Ordering::Relaxed) as usize;
    while cur != 0 {
        let size = unsafe { read_volatile(cur as *const u64) as usize };
        total += size;
        largest = largest.max(size);
        cur = unsafe { read_volatile((cur + 8) as *const u64) as usize };
    }
    (total, largest)
}

/// Heap self-test: Box, Vec growth (realloc path), String formatting,
/// BTreeMap, alignment, free/coalesce recovery, and the vendored RTL
/// shaping module running in-kernel on «سلام دنیا».
pub(crate) fn heap_self_test(uart: &mut Uart) -> bool {
    use alloc::boxed::Box;
    use alloc::collections::BTreeMap;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    let mut ok = true;

    let b = Box::new(0x5041_5253_414F_5305u64);
    if *b != 0x5041_5253_414F_5305 {
        ok = false;
    }

    let mut v: Vec<u64> = Vec::new();
    for i in 0..10_000u64 {
        v.push(i * i);
    }
    let sum: u64 = v.iter().sum();
    let expect: u64 = (0..10_000u64).map(|i| i * i).sum();
    if sum != expect || v.len() != 10_000 {
        let _ = writeln!(uart, "  heap Vec test mismatch");
        ok = false;
    }

    let mut s = String::from("Parsa");
    s.push_str("OS");
    let formatted = format!("{} heap {} MiB", s, HEAP.size.load(Ordering::Relaxed) / (1024 * 1024));
    if formatted != "ParsaOS heap 16 MiB" {
        let _ = writeln!(uart, "  heap String test mismatch: {}", formatted);
        ok = false;
    }

    let mut map: BTreeMap<u32, String> = BTreeMap::new();
    for i in 0..100u32 {
        map.insert(i, format!("v{}", i));
    }
    if map.get(&42).map(|x| x.as_str()) != Some("v42") || map.len() != 100 {
        let _ = writeln!(uart, "  heap BTreeMap test mismatch");
        ok = false;
    }

    // Alignment: a 256-byte-aligned allocation must honour it.
    #[repr(align(256))]
    struct Aligned([u8; 64]);
    let a = Box::new(Aligned([7; 64]));
    if (&*a as *const Aligned as usize) % 256 != 0 || a.0[63] != 7 {
        let _ = writeln!(uart, "  heap alignment test mismatch");
        ok = false;
    }
    drop(a);
    drop(map);
    drop(v);
    drop(b);

    // After freeing everything, coalescing should restore ~the whole
    // heap as one free block.
    let (total_free, largest) = heap_free_stats();
    let heap_size = HEAP.size.load(Ordering::Relaxed) as usize;
    let _ = writeln!(
        uart,
        "  heap: {} MiB, free after tests {} bytes (largest block {})",
        heap_size / (1024 * 1024),
        total_free,
        largest
    );
    if largest < heap_size - 64 * 1024 {
        let _ = writeln!(uart, "  heap coalescing looks broken");
        ok = false;
    }

    // Vendored RTL shaping in-kernel (needs alloc::vec::Vec).
    let seen = rtl::line("سلام دنیا");
    let mut cps = String::new();
    for (i, s) in seen.iter().enumerate() {
        if i > 0 {
            cps.push(' ');
        }
        cps.push_str(&format!("U+{:04X}", s.ch as u32));
    }
    let _ = writeln!(uart, "  rtl in-kernel «سلام دنیا» visual order: {}", cps);
    // Visual order must be a permutation ending (leftmost) with the
    // final form of alef of دنیا... simply: non-empty, all RTL, and the
    // lam-alef ligature of سلام present (U+FEFB..U+FEFC range).
    if seen.is_empty()
        || !seen.iter().all(|s| s.rtl || s.ch == ' ')
        || !seen.iter().any(|s| ('\u{FEFB}'..='\u{FEFC}').contains(&s.ch))
    {
        let _ = writeln!(uart, "  rtl in-kernel test mismatch");
        ok = false;
    }

    ok
}

