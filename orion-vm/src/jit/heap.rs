//! Heap of the JIT/AOT. Objects live in 64 KiB pages that hold blocks of one
//! kind and one size; each thread fills its own pages, so allocating is a
//! bump with no lock. Nothing is freed yet: the collector comes next (BACKLOG).

use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::runtime::{OrionVal, JitDict, JitTask};
use super::runtime_oop::OrionInstance;

/// Pages are aligned to their size: a block's page is its address with the
/// low bits cleared.
pub(crate) const PAGE_SIZE: usize = 64 << 10;
/// Pages taken from the system at once (2 MiB); only touched memory counts.
const PAGES_PER_CHUNK: usize = 32;

/// What a page's blocks hold, which tells the collector how to trace them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    /// `OrionVal`.
    Val,
    /// String bytes, NUL included.
    Bytes,
    /// `Vec<i64>` of a list. Separate from its `OrionVal`: list `push` returns
    /// a new value sharing the same `Vec`.
    List,
    Dict,
    Instance,
    /// `Arc<JitTask>`.
    Task,
}

/// Header at the start of every page.
#[repr(C)]
pub(crate) struct Page {
    pub(crate) kind: Kind,
    pub(crate) block_size: u32,
    pub(crate) first: usize,
    pub(crate) end: usize,
    /// One bit per block, for marking (64 KiB / 16 B = 4096 blocks at most).
    pub(crate) marks: [u64; PAGE_SIZE / 16 / 64],
}

/// Blocks start past the header, on a 64-byte line.
const HEADER: usize = (std::mem::size_of::<Page>() + 63) & !63;

/// Block sizes for string bytes. Up to 4 KiB a page wastes at most ~6 %;
/// longer strings get their own allocation.
const CLASSES: [usize; 31] = [
    16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    384, 448, 512, 640, 768, 896, 1024, 1280, 1536, 1792, 2048, 2560, 3072,
    3584, 4096,
];
const MAX_SMALL: usize = 4096;

/// Size class of a string of `n` bytes, by its 8-byte granule.
const CLASS_OF: [u8; MAX_SMALL / 8 + 1] = {
    let mut t = [0u8; MAX_SMALL / 8 + 1];
    let (mut g, mut c) = (0, 0);
    while g <= MAX_SMALL / 8 {
        while CLASSES[c] < g * 8 { c += 1; }
        t[g] = c as u8;
        g += 1;
    }
    t
};

/// Pools of this thread: one per string class, then one per fixed kind.
const VAL: usize = CLASSES.len();
const LIST: usize = VAL + 1;
const DICT: usize = VAL + 2;
const INSTANCE: usize = VAL + 3;
const TASK: usize = VAL + 4;
const POOLS: usize = VAL + 5;

/// Bump range of the page a pool is filling. Empty (0, 0) sends the first
/// allocation to the slow path.
#[derive(Clone, Copy)]
struct Pool { bump: usize, end: usize }

struct Local {
    pools: [Pool; POOLS],
    /// Unused pages of this thread's last chunk.
    next_page: usize,
    chunk_end: usize,
}

thread_local! {
    static LOCAL: UnsafeCell<Local> = const { UnsafeCell::new(Local {
        pools: [Pool { bump: 0, end: 0 }; POOLS], next_page: 0, chunk_end: 0,
    }) };
    /// Highest stack address of the running program; 0 = not inside one.
    static STACK_BASE: Cell<usize> = const { Cell::new(0) };
    /// Runtime code calling compiled code back (e.g. `map`): it may hold new
    /// values in its own buffers, out of the collector's sight.
    static CALLBACK_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Every chunk and large block, as (start, end): the collector looks up
/// stack words here, and it keeps them reachable for LeakSanitizer.
static CHUNKS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static LARGE: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Set by an allocation past the threshold; the next safepoint collects.
static GC_FLAG: AtomicBool = AtomicBool::new(false);
/// Set once a task starts. A task's objects sit in its own thread's pages,
/// which the main thread does not trace: from then on nothing is collected.
pub(crate) static TASKS_STARTED: AtomicBool = AtomicBool::new(false);

/// Block size of a fixed-kind pool.
const fn fixed_size(pool: usize) -> usize {
    let n = match pool {
        VAL => std::mem::size_of::<OrionVal>(),
        LIST => std::mem::size_of::<Vec<i64>>(),
        DICT => std::mem::size_of::<JitDict>(),
        INSTANCE => std::mem::size_of::<OrionInstance>(),
        _ => std::mem::size_of::<Arc<JitTask>>(),
    };
    let n = (n + 7) & !7;
    if n < 16 { 16 } else { n }
}

/// A free block of `pool`, `size` bytes long.
#[inline(always)]
fn alloc_in(pool: usize, size: usize, kind: Kind) -> usize {
    LOCAL.with(|l| unsafe {
        let p = &mut (*l.get()).pools[pool];
        let a = p.bump;
        if a + size <= p.end {
            p.bump = a + size;
            a
        } else {
            refill(&mut *l.get(), pool, size, kind)
        }
    })
}

/// Gives `pool` a new page and returns its first block.
#[cold]
#[inline(never)]
fn refill(l: &mut Local, pool: usize, size: usize, kind: Kind) -> usize {
    if l.next_page == l.chunk_end {
        let bytes = PAGE_SIZE * PAGES_PER_CHUNK;
        let layout = std::alloc::Layout::from_size_align(bytes, PAGE_SIZE).unwrap();
        let start = unsafe { std::alloc::alloc(layout) } as usize;
        if start == 0 { std::alloc::handle_alloc_error(layout) }
        CHUNKS.lock().unwrap().push((start, start + bytes));
        l.next_page = start;
        l.chunk_end = start + bytes;
    }
    let page = l.next_page;
    l.next_page += PAGE_SIZE;
    let first = page + HEADER;
    let end = first + (PAGE_SIZE - HEADER) / size * size;
    unsafe {
        (page as *mut Page).write(Page {
            kind, block_size: size as u32, first, end, marks: [0; PAGE_SIZE / 16 / 64],
        });
    }
    l.pools[pool] = Pool { bump: first + size, end };
    first
}

/// Stores an `OrionVal` on the heap.
#[inline]
pub(crate) fn box_val(v: OrionVal) -> i64 {
    let p = alloc_in(VAL, fixed_size(VAL), Kind::Val) as *mut OrionVal;
    unsafe { p.write(v) };
    p as i64
}

/// Stores a list's items on the heap; returns the raw pointer.
pub(crate) fn box_list(items: Vec<i64>) -> i64 {
    let p = alloc_in(LIST, fixed_size(LIST), Kind::List) as *mut Vec<i64>;
    unsafe { p.write(items) };
    p as i64
}

pub(crate) fn box_dict(map: JitDict) -> i64 {
    let p = alloc_in(DICT, fixed_size(DICT), Kind::Dict) as *mut JitDict;
    unsafe { p.write(map) };
    p as i64
}

pub(crate) fn box_instance(inst: OrionInstance) -> i64 {
    let p = alloc_in(INSTANCE, fixed_size(INSTANCE), Kind::Instance) as *mut OrionInstance;
    unsafe { p.write(inst) };
    p as i64
}

pub(crate) fn box_task(task: Arc<JitTask>) -> i64 {
    let p = alloc_in(TASK, fixed_size(TASK), Kind::Task) as *mut Arc<JitTask>;
    unsafe { p.write(task) };
    p as i64
}

/// Copies a string's bytes and a closing NUL to the heap.
pub(crate) fn alloc_str(s: &[u8]) -> i64 {
    let n = s.len() + 1;
    let p = if n <= MAX_SMALL {
        let c = CLASS_OF[(n + 7) >> 3] as usize;
        alloc_in(c, CLASSES[c], Kind::Bytes)
    } else {
        let layout = std::alloc::Layout::from_size_align(n, 8).unwrap();
        let p = unsafe { std::alloc::alloc(layout) } as usize;
        if p == 0 { std::alloc::handle_alloc_error(layout) }
        LARGE.lock().unwrap().push((p, p + n));
        p
    } as *mut u8;
    unsafe {
        std::ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
        *p.add(s.len()) = 0;
    }
    p as i64
}

/// Runs a compiled program's main, marking where its stack begins.
pub(crate) fn run_main(f: extern "C" fn()) {
    let marker = 0usize;
    let base = std::hint::black_box(&marker) as *const usize as usize;
    STACK_BASE.with(|b| b.set(base + std::mem::size_of::<usize>()));
    f();
    STACK_BASE.with(|b| b.set(0));
}

/// AOT executables enter here: `main` passes the program's main.
#[no_mangle]
pub extern "C" fn rt_run_main(f: i64) {
    let f: extern "C" fn() = unsafe { std::mem::transmute(f as usize) };
    run_main(f);
}

/// Wraps runtime code that calls compiled code back.
pub(crate) fn with_callback<R>(f: impl FnOnce() -> R) -> R {
    CALLBACK_DEPTH.with(|d| d.set(d.get() + 1));
    let r = f();
    CALLBACK_DEPTH.with(|d| d.set(d.get() - 1));
    r
}

/// Safepoint: called first thing by every runtime function that compiled
/// code calls and that may allocate. A loop that allocates goes through one,
/// and compiled code needs no check of its own (one cost 4-10 % in tight
/// loops). Must not be called once the runtime holds values of its own.
#[inline(always)]
pub(crate) fn poll() {
    if GC_FLAG.load(Ordering::Relaxed) { collect_at_safepoint() }
}

#[cold]
#[inline(never)]
fn collect_at_safepoint() {
    GC_FLAG.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_string_size_gets_a_class_that_fits() {
        for n in 1..=MAX_SMALL {
            let c = CLASS_OF[(n + 7) >> 3] as usize;
            assert!(CLASSES[c] >= n, "{n} bytes in class {}", CLASSES[c]);
            assert!(c == 0 || CLASSES[c - 1] < n, "{n} bytes: a smaller class fits");
        }
    }

    #[test]
    fn blocks_stay_inside_their_page() {
        let mut last = 0;
        for i in 0..20_000 {
            let s = "x".repeat(i % 300);
            let p = alloc_str(s.as_bytes()) as usize;
            let page = unsafe { &*((p & !(PAGE_SIZE - 1)) as *const Page) };
            assert_eq!(page.kind, Kind::Bytes);
            assert!(p >= page.first && p + s.len() < page.end);
            assert!((p - page.first) % page.block_size as usize == 0);
            assert_ne!(p, last);
            last = p;
        }
        let big = "y".repeat(10_000);
        let p = alloc_str(big.as_bytes());
        assert_eq!(unsafe { super::super::runtime::cstr_to_str(p) }, big);
    }
}
