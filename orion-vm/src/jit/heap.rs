//! Heap of the JIT/AOT. Objects live in 64 KiB pages that hold blocks of one
//! kind and one size; each thread fills its own pages, so allocating is a
//! bump with no lock. The collector marks what the program still reaches
//! (precise on the heap, conservative on the stack); each page is swept when
//! its pool needs room, its dead blocks going to a free list in the page.

use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::runtime::{OrionVal, JitDict, JitTask, TAG_STR, TAG_LIST, TAG_DICT, TAG_TASK};
use super::runtime_oop::{OrionInstance, TAG_INSTANCE};

/// Pages are aligned to their size: a block's page is its address with the
/// low bits cleared.
pub(crate) const PAGE_SIZE: usize = 64 << 10;
/// Pages taken from the system at once (2 MiB); only touched memory counts.
const PAGES_PER_CHUNK: usize = 32;
const MARK_WORDS: usize = PAGE_SIZE / 16 / 64;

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
    /// Pool the page belongs to, or `NO_POOL` while it is empty and unused.
    pool: u8,
    pub(crate) block_size: u32,
    /// ceil(2^32 / block_size): a block's index is `(offset * magic) >> 32`,
    /// exact for every block start of the page, with no division.
    magic: u32,
    pub(crate) first: usize,
    pub(crate) end: usize,
    /// End of the blocks handed out so far; past it nothing is allocated.
    top: usize,
    /// One bit per block (64 KiB / 16 B = 4096 blocks at most).
    marks: [u64; MARK_WORDS],
}

const NO_POOL: u8 = u8::MAX;

/// First word of a free block; the second links to the next free block.
/// Tracing skips such a block, and a sweep does not drop it twice. No live
/// object starts with it: an `OrionVal` starts with its small tag.
const FREE: usize = 0xF4EE_B10C_F4EE_B10D;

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

/// Where a pool allocates: its page's free list, then its bump range.
/// All zero sends the next allocation to the slow path.
#[derive(Clone, Copy)]
struct Pool { free: usize, bump: usize, end: usize }

const NO_RANGE: Pool = Pool { free: 0, bump: 0, end: 0 };

struct Local {
    pools: [Pool; POOLS],
    /// Unused pages of this thread's last chunk, and its entry in `CHUNKS`.
    next_page: usize,
    chunk_end: usize,
    chunk: usize,
    /// Bytes of pages and large blocks taken since the last collection.
    since_gc: usize,
    /// Live bytes found by the last collection: the next one waits for as
    /// many new bytes, so the work per byte allocated stays constant.
    threshold: usize,
    /// Chunks of this thread: only it sweeps their pages.
    own_chunks: Vec<usize>,
    /// Pages per pool marked by the last collection and not swept yet.
    unswept: [Vec<usize>; POOLS],
    /// Pages swept while looking for an empty one: (page, free list, free blocks).
    ready: [Vec<(usize, usize, usize)>; POOLS],
    /// Pages with no live block, for any pool.
    empty: Vec<usize>,
}

thread_local! {
    static LOCAL: UnsafeCell<Local> = const { UnsafeCell::new(Local {
        pools: [NO_RANGE; POOLS], next_page: 0, chunk_end: 0, chunk: 0,
        since_gc: 0, threshold: 0, own_chunks: Vec::new(),
        unswept: [const { Vec::new() }; POOLS], ready: [const { Vec::new() }; POOLS], empty: Vec::new(),
    }) };
    /// Highest stack address of the running program; 0 = not inside one.
    static STACK_BASE: Cell<usize> = const { Cell::new(0) };
    /// Runtime code calling compiled code back (e.g. `map`): it may hold new
    /// values in its own buffers, out of the collector's sight.
    static CALLBACK_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// A chunk of pages; `used` is the end of the pages handed out, past which
/// the memory holds no header yet. Bit `i` of `released`: page `i` went back
/// to the system and must not be touched.
#[derive(Clone, Copy)]
struct Chunk { start: usize, used: usize, released: u32 }

const _: () = assert!(PAGES_PER_CHUNK <= 32);

/// Empty pages kept ready after a collection; the rest go back to the system.
const KEEP_EMPTY: usize = 16;

/// Every chunk and large block: the collector looks stack words up here,
/// and it keeps them reachable for LeakSanitizer.
static CHUNKS: Mutex<Vec<Chunk>> = Mutex::new(Vec::new());
static LARGE: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
/// Empty pages whose memory went back to the system, for any thread: task
/// workers reuse them instead of taking new chunks.
static RELEASED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Set by an allocation past the threshold; the next safepoint collects.
static GC_FLAG: AtomicBool = AtomicBool::new(false);
/// Tasks running on other threads. While any runs nothing is collected: it
/// may hold the main thread's objects where the collector cannot see them.
static RUNNING_TASKS: AtomicUsize = AtomicUsize::new(0);

/// What finished tasks leave behind: chunks for the main thread to sweep,
/// unused pages of retired workers, and bytes they allocated.
static ORPHANS: Mutex<(Vec<usize>, Vec<usize>)> = Mutex::new((Vec::new(), Vec::new()));
static ORPHAN_BYTES: AtomicUsize = AtomicUsize::new(0);
/// Live bytes found by the last collection, for the tasks' threshold.
static LAST_LIVE: AtomicUsize = AtomicUsize::new(0);

/// Counts a task as running until dropped, even if the task panics.
pub(crate) struct TaskRunning(());

impl TaskRunning {
    pub(crate) fn start() -> Self {
        RUNNING_TASKS.fetch_add(1, Ordering::SeqCst);
        TaskRunning(())
    }
}

impl Drop for TaskRunning {
    fn drop(&mut self) {
        // Runs on the task's thread: its pages pass to the main thread before
        // the task stops counting. The worker keeps its chunk's unused pages.
        LOCAL.with(|l| unsafe {
            let l = &mut *l.get();
            sync_tops();
            l.pools = [NO_RANGE; POOLS];
            let bytes = std::mem::take(&mut l.since_gc);
            ORPHANS.lock().unwrap().0.append(&mut l.own_chunks);
            let total = ORPHAN_BYTES.fetch_add(bytes, Ordering::SeqCst) + bytes;
            if total >= LAST_LIVE.load(Ordering::Relaxed).max(MIN_THRESHOLD) {
                GC_FLAG.store(true, Ordering::Relaxed);
            }
        });
        RUNNING_TASKS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Drop for Local {
    /// A retiring worker hands its chunk's unused pages to the main thread.
    fn drop(&mut self) {
        if self.next_page == self.chunk_end { return; }
        let mut pages = Vec::new();
        while self.next_page < self.chunk_end {
            pages.push(new_page(self));
        }
        let mut o = ORPHANS.lock().unwrap();
        o.0.append(&mut self.own_chunks);
        o.1.append(&mut pages);
    }
}

/// The page each pool of this thread is filling ends at its bump pointer.
fn sync_tops() {
    LOCAL.with(|l| unsafe {
        for p in (*l.get()).pools.iter().filter(|p| p.end != 0) {
            (*page_of(p.end - 1)).top = p.bump;
        }
    });
}

/// Collect after this many new bytes at least; more if more is live.
const MIN_THRESHOLD: usize = 8 << 20;

struct Config { off: bool, stress: bool, trace: bool }

/// `ORION_GC=0` turns the collector off; `ORION_GC_STRESS=1` collects at every
/// safepoint, which makes a missing root show up at once; `ORION_GC_TRACE=1`
/// prints one line per collection.
fn config() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(|| {
        let on = |k: &str, v: &str| std::env::var(k).as_deref() == Ok(v);
        Config { off: on("ORION_GC", "0"), stress: on("ORION_GC_STRESS", "1"), trace: on("ORION_GC_TRACE", "1") }
    })
}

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

const fn magic(block_size: usize) -> u32 {
    ((1u64 << 32) / block_size as u64 + 1) as u32
}

#[inline(always)]
fn page_of(addr: usize) -> *mut Page {
    (addr & !(PAGE_SIZE - 1)) as *mut Page
}

/// A free block of `pool`, `size` bytes long.
#[inline(always)]
fn alloc_in(pool: usize, size: usize, kind: Kind) -> usize {
    LOCAL.with(|l| unsafe {
        let p = &mut (*l.get()).pools[pool];
        let f = p.free;
        if f != 0 {
            p.free = *((f + 8) as *const usize);
            return f;
        }
        let a = p.bump;
        if a + size <= p.end {
            p.bump = a + size;
            a
        } else {
            refill(&mut *l.get(), pool, size, kind)
        }
    })
}

/// Finds `pool` room: a page swept now, an empty page, or a new one.
#[cold]
#[inline(never)]
fn refill(l: &mut Local, pool: usize, size: usize, kind: Kind) -> usize {
    let old = l.pools[pool];
    if old.end != 0 {
        unsafe { (*page_of(old.end - 1)).top = old.bump };
    }
    loop {
        let (page, free, n) = if let Some(r) = l.ready[pool].pop() {
            r
        } else if let Some(page) = l.unswept[pool].pop() {
            match unsafe { sweep(page) } {
                Some((free, n)) => (page, free, n),
                None => { l.empty.push(page); continue; }
            }
        } else {
            break;
        };
        let p = unsafe { &*(page as *const Page) };
        if free != 0 || p.top + size <= p.end {
            grew(l, n * size + (p.end - p.top));
            l.pools[pool] = Pool { free, bump: p.top, end: p.end };
            return take(l, pool, size);
        }
    }
    if l.empty.is_empty() {
        // Sweep the other pools now, which they would do anyway before the
        // next collection: their empty pages can serve this one.
        for q in 0..POOLS {
            while let Some(page) = l.unswept[q].pop() {
                match unsafe { sweep(page) } {
                    Some((free, n)) => l.ready[q].push((page, free, n)),
                    None => l.empty.push(page),
                }
            }
        }
    }
    let page = if let Some(page) = l.empty.pop() {
        page
    } else if let Some(page) = RELEASED.lock().unwrap().pop() {
        os::reuse(page);
        set_released(page, false);
        page
    } else {
        new_page(l)
    };
    let first = page + HEADER;
    let end = first + (PAGE_SIZE - HEADER) / size * size;
    unsafe {
        (page as *mut Page).write(Page {
            kind, pool: pool as u8, block_size: size as u32, magic: magic(size), first, end,
            top: first, marks: [0; MARK_WORDS],
        });
    }
    grew(l, end - first);
    l.pools[pool] = Pool { free: 0, bump: first, end };
    take(l, pool, size)
}

/// A block of `pool`, which has room.
#[inline]
fn take(l: &mut Local, pool: usize, size: usize) -> usize {
    let p = &mut l.pools[pool];
    if p.free != 0 {
        let f = p.free;
        p.free = unsafe { *((f + 8) as *const usize) };
        f
    } else {
        p.bump += size;
        p.bump - size
    }
}

/// A page never used, from this thread's chunk; takes a new chunk if needed.
fn new_page(l: &mut Local) -> usize {
    if l.next_page == l.chunk_end {
        let bytes = PAGE_SIZE * PAGES_PER_CHUNK;
        let start = os::chunk(bytes);
        let mut chunks = CHUNKS.lock().unwrap();
        l.chunk = chunks.len();
        chunks.push(Chunk { start, used: start, released: 0 });
        l.own_chunks.push(start);
        l.next_page = start;
        l.chunk_end = start + bytes;
    }
    let page = l.next_page;
    l.next_page += PAGE_SIZE;
    // The header is written before a collection can see the page: no
    // safepoint between here and the caller's write.
    unsafe { (page as *mut Page).write(Page {
        kind: Kind::Bytes, pool: NO_POOL, block_size: 16, magic: magic(16), first: page + HEADER,
        end: page + HEADER, top: page + HEADER, marks: [0; MARK_WORDS],
    }) };
    CHUNKS.lock().unwrap()[l.chunk].used = l.next_page;
    page
}

/// Records whether `page` went back to the system.
fn set_released(page: usize, released: bool) {
    let mut chunks = CHUNKS.lock().unwrap();
    let c = chunks.iter_mut().find(|c| (c.start..c.start + PAGE_SIZE * PAGES_PER_CHUNK).contains(&page)).unwrap();
    let bit = 1u32 << ((page - c.start) / PAGE_SIZE);
    if released { c.released |= bit } else { c.released &= !bit }
}

/// Memory of the system for chunks, and giving pages back. Windows: chunks
/// from `VirtualAlloc`, aligned to 64 KiB by the system, pages decommitted.
/// Elsewhere: chunks from the Rust allocator, so LeakSanitizer still sees
/// the buffers inside them, and `madvise` drops a page's memory.
mod os {
    use super::PAGE_SIZE;

    #[cfg(windows)]
    #[link(name = "kernel32")]
    extern "system" {
        fn VirtualAlloc(addr: *mut u8, size: usize, kind: u32, protect: u32) -> *mut u8;
        fn VirtualFree(addr: *mut u8, size: usize, kind: u32) -> i32;
    }
    #[cfg(windows)]
    const MEM_COMMIT: u32 = 0x1000;
    #[cfg(windows)]
    const MEM_RESERVE: u32 = 0x2000;
    #[cfg(windows)]
    const MEM_DECOMMIT: u32 = 0x4000;
    #[cfg(windows)]
    const PAGE_READWRITE: u32 = 0x04;

    #[cfg(unix)]
    extern "C" {
        fn madvise(addr: *mut u8, len: usize, advice: i32) -> i32;
    }
    /// Same value on Linux and macOS.
    #[cfg(unix)]
    const MADV_DONTNEED: i32 = 4;

    fn fail(bytes: usize) -> ! {
        std::alloc::handle_alloc_error(std::alloc::Layout::from_size_align(bytes, PAGE_SIZE).unwrap())
    }

    pub(super) fn chunk(bytes: usize) -> usize {
        #[cfg(windows)]
        let p = unsafe { VirtualAlloc(std::ptr::null_mut(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        #[cfg(not(windows))]
        let p = unsafe { std::alloc::alloc(std::alloc::Layout::from_size_align(bytes, PAGE_SIZE).unwrap()) } as usize;
        if p == 0 || p % PAGE_SIZE != 0 { fail(bytes) }
        p
    }

    /// Gives an empty page's memory back; `reuse` before touching it again.
    pub(super) fn release(page: usize) {
        #[cfg(windows)]
        unsafe { VirtualFree(page as *mut u8, PAGE_SIZE, MEM_DECOMMIT) };
        #[cfg(unix)]
        unsafe { madvise(page as *mut u8, PAGE_SIZE, MADV_DONTNEED) };
        #[cfg(not(any(windows, unix)))]
        let _ = page;
    }

    pub(super) fn reuse(page: usize) {
        #[cfg(windows)]
        if unsafe { VirtualAlloc(page as *mut u8, PAGE_SIZE, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
            fail(PAGE_SIZE)
        }
        #[cfg(not(windows))]
        let _ = page;
    }
}

/// Frees the unmarked blocks of a marked page into its free list, lowest
/// address first; returns the list and its length. `None`: no block is live,
/// the whole page is free.
unsafe fn sweep(page: usize) -> Option<(usize, usize)> {
    let p = &mut *(page as *mut Page);
    let bs = p.block_size as usize;
    let n = (p.top - p.first) / bs;
    let mut head = 0;
    let mut freed = 0;
    let mut live = false;
    for b in (0..n).rev() {
        if p.marks[b / 64] & (1 << (b % 64)) != 0 { live = true; continue; }
        let a = p.first + b * bs;
        let w = a as *mut usize;
        if *w != FREE { drop_block(p.kind, a); }
        *w = FREE;
        *w.add(1) = head;
        head = a;
        freed += 1;
    }
    if live { return Some((head, freed)); }
    p.pool = NO_POOL;
    p.top = p.first;
    None
}

/// Runs the destructor of a dead block: lists, dicts and instances own
/// buffers of the system allocator.
unsafe fn drop_block(kind: Kind, a: usize) {
    match kind {
        Kind::List => std::ptr::drop_in_place(a as *mut Vec<i64>),
        Kind::Dict => std::ptr::drop_in_place(a as *mut JitDict),
        Kind::Instance => std::ptr::drop_in_place(a as *mut OrionInstance),
        Kind::Task => std::ptr::drop_in_place(a as *mut Arc<JitTask>),
        Kind::Val | Kind::Bytes => {}
    }
}

/// Counts new heap bytes and asks for a collection past the threshold.
#[inline]
fn grew(l: &mut Local, bytes: usize) {
    l.since_gc += bytes;
    if l.since_gc >= l.threshold.max(MIN_THRESHOLD) || config().stress {
        GC_FLAG.store(true, Ordering::Relaxed);
    }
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
    buffers_grew(list_bytes(&items));
    let p = alloc_in(LIST, fixed_size(LIST), Kind::List) as *mut Vec<i64>;
    unsafe { p.write(items) };
    p as i64
}

pub(crate) fn box_dict(map: JitDict) -> i64 {
    buffers_grew(dict_bytes(&map));
    let p = alloc_in(DICT, fixed_size(DICT), Kind::Dict) as *mut JitDict;
    unsafe { p.write(map) };
    p as i64
}

pub(crate) fn box_instance(inst: OrionInstance) -> i64 {
    buffers_grew(instance_bytes(&inst));
    let p = alloc_in(INSTANCE, fixed_size(INSTANCE), Kind::Instance) as *mut OrionInstance;
    unsafe { p.write(inst) };
    p as i64
}

// What a container keeps in the system allocator, outside its block. It
// counts toward the next collection and toward what is live, or a program
// of large lists would collect too seldom.
fn list_bytes(v: &Vec<i64>) -> usize { v.capacity() * 8 }
fn dict_bytes(d: &JitDict) -> usize { d.capacity() * 56 + d.keys().map(String::capacity).sum::<usize>() }
fn instance_bytes(i: &OrionInstance) -> usize { i.fields.capacity() * 32 }

/// `items.push(item)`, counting the buffer's growth toward the next collection.
#[inline]
pub(crate) fn push_item(items: &mut Vec<i64>, item: i64) {
    let cap = items.capacity();
    items.push(item);
    if items.capacity() != cap { buffers_grew((items.capacity() - cap) * 8) }
}

/// `map.insert(key, val)` on a boxed dict, counting a new key and the growth.
pub(crate) fn dict_insert(map: &mut JitDict, key: String, val: i64) {
    let cap = map.capacity();
    let key_bytes = key.capacity();
    if map.insert(key, val).is_none() {
        buffers_grew(key_bytes + map.capacity().saturating_sub(cap) * 56);
    }
}

/// A field added to a boxed instance, counting the growth.
pub(crate) fn push_field(fields: &mut Vec<(String, i64)>, name: String, val: i64) {
    let cap = fields.capacity();
    fields.push((name, val));
    if fields.capacity() != cap { buffers_grew((fields.capacity() - cap) * 32) }
}

#[inline]
fn buffers_grew(bytes: usize) {
    if bytes != 0 {
        LOCAL.with(|l| grew(unsafe { &mut *l.get() }, bytes));
    }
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
        LOCAL.with(|l| grew(unsafe { &mut *l.get() }, n));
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

/// Wraps runtime code that calls compiled code back while it holds values
/// only in its own buffers (e.g. results collected so far): no collection
/// until it returns. Not needed when it only keeps values on the stack.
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
    if config().off || !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        GC_FLAG.store(false, Ordering::Relaxed);
        return;
    }
    // Blocked for now: the request stays for a later safepoint.
    let base = STACK_BASE.with(|b| b.get());
    if base == 0 || CALLBACK_DEPTH.with(|d| d.get()) > 0 || RUNNING_TASKS.load(Ordering::SeqCst) > 0 {
        return;
    }
    // Under stress the flag stays set: every safepoint collects.
    if !config().stress { GC_FLAG.store(false, Ordering::Relaxed); }
    // Callee-saved registers may hold values of the frames above: spill them
    // here, inside the scanned range.
    let regs = std::hint::black_box(spill_registers());
    let low = &regs as *const _ as usize;
    unsafe { collect(low, base) };
    std::hint::black_box(&regs);
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn spill_registers() -> [usize; 8] {
    let mut r = [0usize; 8];
    unsafe {
        std::arch::asm!(
            "mov [{p}], rbx", "mov [{p} + 8], rbp", "mov [{p} + 16], rdi", "mov [{p} + 24], rsi",
            "mov [{p} + 32], r12", "mov [{p} + 40], r13", "mov [{p} + 48], r14", "mov [{p} + 56], r15",
            p = in(reg) r.as_mut_ptr(), options(nostack, preserves_flags),
        );
    }
    r
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn spill_registers() -> [usize; 12] {
    let mut r = [0usize; 12];
    unsafe {
        std::arch::asm!(
            "stp x19, x20, [{p}]", "stp x21, x22, [{p}, #16]", "stp x23, x24, [{p}, #32]",
            "stp x25, x26, [{p}, #48]", "stp x27, x28, [{p}, #64]", "stp x29, x30, [{p}, #80]",
            p = in(reg) r.as_mut_ptr(), options(nostack, preserves_flags),
        );
    }
    r
}

// Unknown architecture: no register spill, so `collect_at_safepoint` never collects.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn spill_registers() -> [usize; 0] {
    []
}

/// Marking state of one collection.
struct Marker {
    /// One bit per 64 KiB from `pages_lo` to `pages_hi`: set for pages in use.
    /// Empty when the chunks lie too far apart; `chunks` is searched then.
    page_map: Vec<u64>,
    chunks: Vec<Chunk>,
    pages_lo: usize,
    pages_hi: usize,
    /// Large blocks sorted by address, and their address range.
    large: Vec<(usize, usize)>,
    large_marks: Vec<bool>,
    large_lo: usize,
    large_hi: usize,
    work: Vec<usize>,
    live_blocks: usize,
    live_bytes: usize,
}

impl Marker {
    /// Marks `w` if it is the start of a heap block not marked yet.
    #[inline]
    fn mark(&mut self, w: usize) {
        if w.wrapping_sub(self.pages_lo) < self.pages_hi - self.pages_lo && self.in_page(w) {
            unsafe { self.mark_in_page(w) };
        } else if w.wrapping_sub(self.large_lo) < self.large_hi - self.large_lo {
            // Also between chunks: a large block may lie there.
            self.mark_large(w);
        }
    }

    /// Whether `w` lies in a page in use.
    #[inline]
    fn in_page(&self, w: usize) -> bool {
        if !self.page_map.is_empty() {
            let i = (w - self.pages_lo) / PAGE_SIZE;
            return self.page_map[i / 64] & (1 << (i % 64)) != 0;
        }
        let i = self.chunks.partition_point(|c| c.start <= w);
        if i == 0 { return false; }
        let c = &self.chunks[i - 1];
        w < c.used && c.released & (1 << ((w - c.start) / PAGE_SIZE)) == 0
    }

    #[inline]
    unsafe fn mark_in_page(&mut self, w: usize) {
        let page = &mut *page_of(w);
        if w < page.first || w >= page.top { return; }
        let off = w - page.first;
        let bs = page.block_size as usize;
        let b = ((off as u64 * page.magic as u64) >> 32) as usize;
        if b * bs != off { return; }
        let (word, bit) = (b / 64, 1u64 << (b % 64));
        if page.marks[word] & bit != 0 { return; }
        page.marks[word] |= bit;
        self.live_blocks += 1;
        self.live_bytes += bs;
        if page.kind != Kind::Bytes { self.work.push(w); }
    }

    fn mark_large(&mut self, w: usize) {
        if let Ok(i) = self.large.binary_search_by_key(&w, |l| l.0) {
            if !self.large_marks[i] {
                self.large_marks[i] = true;
                self.live_bytes += self.large[i].1 - w;
            }
        }
    }

    /// Marks everything reachable from what is on the work list. Objects go
    /// through a short queue and are fetched from memory when they enter it,
    /// so a cache miss overlaps with the work on the ones before.
    unsafe fn trace(&mut self) {
        const AHEAD: usize = 8;
        let mut queue = [0usize; AHEAD];
        let (mut head, mut len) = (0, 0);
        loop {
            while len < AHEAD {
                let Some(p) = self.work.pop() else { break };
                prefetch(p);
                queue[(head + len) % AHEAD] = p;
                len += 1;
            }
            if len == 0 { break; }
            let p = queue[head];
            head = (head + 1) % AHEAD;
            len -= 1;
            self.scan(p);
        }
    }

    unsafe fn scan(&mut self, p: usize) {
        // A free block a stack word happened to point at.
        if *(p as *const usize) == FREE { return; }
        {
            match (*page_of(p)).kind {
                Kind::Val => {
                    let v = &*(p as *const OrionVal);
                    if matches!(v.tag, TAG_STR | TAG_LIST | TAG_DICT | TAG_TASK) || v.tag == TAG_INSTANCE {
                        self.mark(v.data_i as usize);
                    }
                }
                Kind::List => {
                    let v = &*(p as *const Vec<i64>);
                    self.live_bytes += list_bytes(v);
                    for &e in v.iter() { self.mark(e as usize) }
                }
                Kind::Dict => {
                    let d = &*(p as *const JitDict);
                    self.live_bytes += dict_bytes(d);
                    for &e in d.values() { self.mark(e as usize) }
                }
                Kind::Instance => {
                    let i = &*(p as *const OrionInstance);
                    self.live_bytes += instance_bytes(i);
                    for (_, e) in &i.fields { self.mark(*e as usize) }
                }
                Kind::Task => if let Some(e) = (*(p as *const Arc<JitTask>)).value() { self.mark(e as usize) },
                Kind::Bytes => {}
            }
        }
    }
}

#[inline(always)]
fn prefetch(p: usize) {
    #[cfg(target_arch = "x86_64")]
    unsafe { std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(p as *const i8) };
    #[cfg(not(target_arch = "x86_64"))]
    let _ = p;
}

/// Marks from the roots: the stack between `stack_low` and `stack_high`
/// (conservatively) and what the runtime keeps aside. Then frees dead large
/// blocks and leaves every page of this thread to be swept by its pool.
unsafe fn collect(stack_low: usize, stack_high: usize) {
    let t0 = std::time::Instant::now();
    sync_tops();
    // Finished tasks' chunks become this thread's, before `CHUNKS` is read:
    // a page handed over is always below its chunk's `used`.
    LOCAL.with(|l| {
        let l = &mut *l.get();
        let mut o = ORPHANS.lock().unwrap();
        for c in o.0.drain(..) {
            if !l.own_chunks.contains(&c) { l.own_chunks.push(c) }
        }
        l.empty.append(&mut o.1);
        ORPHAN_BYTES.store(0, Ordering::SeqCst);
    });
    let mut chunks: Vec<Chunk> = CHUNKS.lock().unwrap().clone();
    chunks.sort_unstable_by_key(|c| c.start);
    let pages_lo = chunks.first().map_or(0, |c| c.start);
    let pages_hi = chunks.iter().map(|c| c.used).max().unwrap_or(0);
    // A bitmap over the chunks' span, up to 512 KiB (32 GiB of addresses).
    let words = (pages_hi - pages_lo) / PAGE_SIZE / 64 + 1;
    let mut page_map = if words <= 1 << 16 { vec![0u64; words] } else { Vec::new() };
    // Pages the last collection marked and no pool swept since: sweep them
    // now, or a pool no longer used would keep its dead objects forever.
    LOCAL.with(|l| {
        let l = &mut *l.get();
        for q in 0..POOLS {
            while let Some(page) = l.unswept[q].pop() {
                match sweep(page) {
                    Some((free, n)) => l.ready[q].push((page, free, n)),
                    None => l.empty.push(page),
                }
            }
        }
    });
    for c in &chunks {
        for p in (c.start..c.used).step_by(PAGE_SIZE) {
            if c.released & (1 << ((p - c.start) / PAGE_SIZE)) != 0 { continue; }
            (*(p as *mut Page)).marks = [0; MARK_WORDS];
            if !page_map.is_empty() {
                let i = (p - pages_lo) / PAGE_SIZE;
                page_map[i / 64] |= 1 << (i % 64);
            }
        }
    }
    let mut large = std::mem::take(&mut *LARGE.lock().unwrap());
    large.sort_unstable();
    let large_lo = large.first().map_or(0, |l| l.0);
    let large_hi = large.iter().map(|l| l.1).max().unwrap_or(0);
    let mut m = Marker {
        page_map, chunks: chunks.clone(), pages_lo, pages_hi, large_marks: vec![false; large.len()], large, large_lo, large_hi,
        work: Vec::new(), live_blocks: 0, live_bytes: 0,
    };

    let mut addr = (stack_low + 7) & !7;
    while addr + 8 <= stack_high {
        m.mark(std::ptr::read_volatile(addr as *const usize));
        addr += 8;
    }
    super::runtime::for_each_root(|v| m.mark(v as usize));
    m.trace();

    // Large blocks: freed at once.
    let (mut kept, mut freed_large) = (Vec::with_capacity(m.large.len()), 0);
    for (&(a, e), &live) in m.large.iter().zip(&m.large_marks) {
        if live {
            kept.push((a, e));
        } else {
            std::alloc::dealloc(a as *mut u8, std::alloc::Layout::from_size_align(e - a, 8).unwrap());
            freed_large += 1;
        }
    }
    LARGE.lock().unwrap().append(&mut kept);

    let (pages, released) = LOCAL.with(|l| {
        let l = &mut *l.get();
        l.pools = [NO_RANGE; POOLS];
        for q in 0..POOLS {
            l.unswept[q].clear();
            l.ready[q].clear();
        }
        let mut pages = 0;
        for c in chunks.iter().filter(|c| l.own_chunks.contains(&c.start)) {
            for p in (c.start..c.used).step_by(PAGE_SIZE) {
                if c.released & (1 << ((p - c.start) / PAGE_SIZE)) != 0 { continue; }
                let pool = (*(p as *const Page)).pool;
                if pool != NO_POOL { l.unswept[pool as usize].push(p); }
                pages += 1;
            }
        }
        // Pages empty since before this collection: no use for them in a
        // whole cycle. Past a small reserve, their memory goes back.
        let mut released = RELEASED.lock().unwrap();
        while l.empty.len() > KEEP_EMPTY {
            let p = l.empty.pop().unwrap();
            os::release(p);
            set_released(p, true);
            released.push(p);
        }
        l.since_gc = 0;
        l.threshold = m.live_bytes;
        LAST_LIVE.store(m.live_bytes, Ordering::Relaxed);
        (pages, released.len())
    });
    if config().trace {
        eprintln!("[gc] {} pages ({} released), {} live blocks, {} KB live, {} large freed, {} us",
            pages, released, m.live_blocks, m.live_bytes / 1024, freed_large, t0.elapsed().as_micros());
    }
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
    fn magic_gives_the_index_of_every_block() {
        let fixed = [fixed_size(VAL), fixed_size(LIST), fixed_size(DICT), fixed_size(INSTANCE), fixed_size(TASK)];
        for bs in CLASSES.iter().copied().chain(fixed) {
            let m = magic(bs) as u64;
            for k in 0..=(PAGE_SIZE / bs) {
                assert_eq!(((k * bs) as u64 * m) >> 32, k as u64, "block {k} of {bs} bytes");
            }
        }
    }

    #[test]
    fn blocks_stay_inside_their_page() {
        let mut last = 0;
        for i in 0..20_000 {
            let s = "x".repeat(i % 300);
            let p = alloc_str(s.as_bytes()) as usize;
            let page = unsafe { &*page_of(p) };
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
