//! Heap of the JIT/AOT: every boxed object and payload is recorded as it is
//! allocated, and a mark-and-sweep collector frees what nothing reaches.
//! Precise on the heap, conservative on the native stack (see BACKLOG.md).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use super::runtime::{OrionVal, JitDict, JitTask, TAG_STR, TAG_LIST, TAG_DICT, TAG_TASK};
use super::runtime_oop::{OrionInstance, TAG_INSTANCE};

/// What a recorded pointer is, which tells the collector how to trace and drop it.
/// Objects and payloads are separate entries: list `push` returns a new
/// `OrionVal` sharing the same `Vec`, so a payload must outlive its first owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `Box<OrionVal>`.
    Val,
    /// `Box<[u8]>` of a string, NUL included; the field is its length, kept
    /// because a string may hold a NUL of its own.
    Bytes(usize),
    /// `Box<Vec<i64>>`.
    List,
    /// `Box<JitDict>`.
    Dict,
    /// `Box<OrionInstance>`.
    Instance,
    /// `Box<Arc<JitTask>>`.
    Task,
}

pub(crate) struct Heap {
    pub(crate) entries: Vec<(usize, Kind)>,
    /// Bytes recorded since the last collection; drives when to collect.
    pub(crate) bytes_since_gc: usize,
    threshold: usize,
}

/// Collect after this many new bytes at least; more if more is live.
const MIN_THRESHOLD: usize = 4 << 20;
/// What the system allocator adds to each small block, plus our registry
/// entry. Without it the count was ~3x below real memory and P6 collected
/// three times in a whole run.
const ALLOC_OVERHEAD: usize = 40;

/// `ORION_GC=0` turns the collector off; `ORION_GC_STRESS=1` collects at every
/// safepoint, which makes a missing root show up at once.
fn first_threshold() -> usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        if std::env::var("ORION_GC").as_deref() == Ok("0") { usize::MAX }
        else if std::env::var("ORION_GC_STRESS").as_deref() == Ok("1") { 0 }
        else { MIN_THRESHOLD }
    })
}

/// `ORION_GC_TRACE=1` prints one line per collection to stderr.
fn trace() -> bool {
    static T: OnceLock<bool> = OnceLock::new();
    *T.get_or_init(|| std::env::var("ORION_GC_TRACE").as_deref() == Ok("1"))
}

thread_local! {
    // Per thread, so recording is a push with no lock. Task threads keep their
    // own; what they leave behind is not freed, which is safe.
    pub(crate) static HEAP: RefCell<Heap> = RefCell::new(Heap {
        entries: Vec::new(), bytes_since_gc: 0, threshold: first_threshold(),
    });
    /// Highest stack address of the running program; 0 = not inside one.
    static STACK_BASE: Cell<usize> = const { Cell::new(0) };
    /// Runtime code calling compiled code back (e.g. `map`): it may hold new
    /// values in its own buffers, out of the collector's sight.
    static CALLBACK_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Set by an allocation past the threshold; the next safepoint collects.
static GC_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Set once a task starts. What a task allocates is recorded on its own
/// thread, so the main thread could not trace a task's result: from then on
/// nothing is collected (the program leaks as before, but stays correct).
pub(crate) static TASKS_STARTED: AtomicBool = AtomicBool::new(false);

/// Records a freshly boxed pointer of `kind` holding about `size` bytes.
#[inline]
pub(crate) fn record(ptr: i64, kind: Kind, size: usize) {
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        h.entries.push((ptr as usize, kind));
        h.bytes_since_gc += size + ALLOC_OVERHEAD;
        if h.bytes_since_gc >= h.threshold {
            GC_REQUESTED.store(true, Ordering::Relaxed);
        }
    });
}

/// Boxes a list's items as a recorded payload; returns the raw pointer.
pub(crate) fn box_list(items: Vec<i64>) -> i64 {
    let size = items.capacity() * 8 + 24;
    let raw = Box::into_raw(Box::new(items)) as i64;
    record(raw, Kind::List, size);
    raw
}

/// Number of entries recorded on this thread (tests and diagnostics).
#[allow(dead_code)]
pub(crate) fn recorded() -> usize {
    HEAP.with(|h| h.borrow().entries.len())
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

/// Safepoint, emitted on every loop back edge.
#[no_mangle]
pub extern "C" fn rt_gc_poll() {
    if GC_REQUESTED.load(Ordering::Relaxed) {
        collect_at_safepoint();
    }
}

#[inline(never)]
fn collect_at_safepoint() {
    let base = STACK_BASE.with(|b| b.get());
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) || base == 0 || CALLBACK_DEPTH.with(|d| d.get()) > 0 || TASKS_STARTED.load(Ordering::Relaxed) {
        return;
    }
    GC_REQUESTED.store(false, Ordering::Relaxed);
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

/// Hash for heap addresses: they are already spread out, so one multiply
/// does; the default SipHash made building the index most of a collection.
#[derive(Default)]
struct AddrHasher(u64);

impl Hasher for AddrHasher {
    fn finish(&self) -> u64 { self.0 }
    fn write(&mut self, _: &[u8]) { unreachable!("only addresses are hashed") }
    fn write_usize(&mut self, n: usize) {
        // Addresses end in zero bits; folding the halves keeps the low bits mixed.
        let x = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = x ^ (x >> 32);
    }
}

type Index = HashMap<usize, u32, BuildHasherDefault<AddrHasher>>;

struct Marker<'a> {
    index: &'a Index,
    marked: Vec<bool>,
    work: Vec<u32>,
}

impl Marker<'_> {
    #[inline]
    fn mark(&mut self, word: usize) {
        if let Some(&i) = self.index.get(&word) {
            if !self.marked[i as usize] {
                self.marked[i as usize] = true;
                self.work.push(i);
            }
        }
    }
}

/// Marks from the roots, then frees every unmarked entry.
unsafe fn collect(stack_low: usize, stack_high: usize) {
    let entries = HEAP.with(|h| std::mem::take(&mut h.borrow_mut().entries));
    let mut index = Index::with_capacity_and_hasher(entries.len(), Default::default());
    index.extend(entries.iter().enumerate().map(|(i, (p, _))| (*p, i as u32)));
    let mut m = Marker { index: &index, marked: vec![false; entries.len()], work: Vec::new() };

    // Roots: the stack (conservatively) and what the runtime keeps aside.
    let mut addr = (stack_low + 7) & !7;
    while addr + 8 <= stack_high {
        m.mark(std::ptr::read_volatile(addr as *const usize));
        addr += 8;
    }
    super::runtime::for_each_root(|v| m.mark(v as usize));

    while let Some(i) = m.work.pop() {
        let (p, kind) = entries[i as usize];
        match kind {
            Kind::Val => {
                let v = &*(p as *const OrionVal);
                if matches!(v.tag, TAG_STR | TAG_LIST | TAG_DICT | TAG_TASK) || v.tag == TAG_INSTANCE {
                    m.mark(v.data_i as usize);
                }
            }
            Kind::List => for &e in (*(p as *const Vec<i64>)).iter() { m.mark(e as usize) },
            Kind::Dict => for &e in (*(p as *const JitDict)).values() { m.mark(e as usize) },
            Kind::Instance => for (_, e) in &(*(p as *const OrionInstance)).fields { m.mark(*e as usize) },
            Kind::Task => if let Some(e) = (*(p as *const std::sync::Arc<JitTask>)).value() { m.mark(e as usize) },
            Kind::Bytes(_) => {}
        }
    }

    let mut keep = Vec::with_capacity(entries.len() / 2);
    let mut live = 0usize;
    for (i, &(p, kind)) in entries.iter().enumerate() {
        if m.marked[i] {
            live += size_of(p, kind) + ALLOC_OVERHEAD;
            keep.push((p, kind));
        } else {
            free(p, kind);
        }
    }
    if trace() {
        eprintln!("[gc] {} entries, {} freed, {} live (~{} KB)",
            entries.len(), entries.len() - keep.len(), keep.len(), live / 1024);
    }
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        // Recorded while collecting: nothing should be, but keep it if so.
        keep.append(&mut h.entries);
        h.entries = keep;
        h.bytes_since_gc = 0;
        if h.threshold != 0 { h.threshold = MIN_THRESHOLD.max(live); }
    });
}

unsafe fn size_of(p: usize, kind: Kind) -> usize {
    match kind {
        Kind::Val => std::mem::size_of::<OrionVal>(),
        Kind::Bytes(n) => n,
        Kind::List => (*(p as *const Vec<i64>)).capacity() * 8 + 24,
        Kind::Dict => (*(p as *const JitDict)).capacity() * 48 + 64,
        Kind::Instance => 64 + (*(p as *const OrionInstance)).fields.len() * 32,
        Kind::Task => 8,
    }
}

unsafe fn free(p: usize, kind: Kind) {
    match kind {
        Kind::Val => drop(Box::from_raw(p as *mut OrionVal)),
        Kind::Bytes(n) => drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(p as *mut u8, n))),
        Kind::List => drop(Box::from_raw(p as *mut Vec<i64>)),
        Kind::Dict => drop(Box::from_raw(p as *mut JitDict)),
        Kind::Instance => drop(Box::from_raw(p as *mut OrionInstance)),
        Kind::Task => drop(Box::from_raw(p as *mut std::sync::Arc<JitTask>)),
    }
}
