//! The JIT/AOT heap collector (`src/jit/heap.rs`). Each program runs in the
//! interpreter, in the JIT, and in the JIT with `ORION_GC_STRESS=1` (a
//! collection at every safepoint): the three outputs must match. A live
//! object freed too early shows up as a wrong value or a crash under stress.

use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn write_temp(src: &str) -> std::path::PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut p = std::env::temp_dir();
    p.push(format!("orion_gc_{}_{}.orx", std::process::id(), id));
    fs::write(&p, src).expect("write temp file");
    p
}

/// Runs orion with `args` and extra environment; (stdout, stderr, ok).
fn run(args: &[&str], env: &[(&str, &str)]) -> (String, String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_orion"))
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("run orion");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

/// Same output in the interpreter, the JIT and the JIT under stress, and the
/// JIT compiled it to native code.
fn assert_same_under_stress(src: &str) {
    let path = write_temp(src);
    let p = path.to_str().unwrap();
    let (vm, vm_err, vm_ok) = run(&[p], &[]);
    let (jit, jit_err, jit_ok) = run(&["--jit", p], &[]);
    let (stress, stress_err, stress_ok) = run(&["--jit", p], &[("ORION_GC_STRESS", "1")]);
    let _ = fs::remove_file(&path);
    assert!(vm_ok, "interpreter failed:\n{src}\n{vm_err}");
    assert!(jit_ok, "JIT failed:\n{src}\n{jit_err}");
    assert!(stress_ok, "JIT under GC stress failed:\n{src}\n{stress_err}");
    assert!(jit_err.contains("Cranelift nativo"), "not compiled to native:\n{jit_err}");
    assert_eq!(vm, jit, "interpreter and JIT differ:\n{src}");
    assert_eq!(jit, stress, "JIT output changes under GC stress:\n{src}");
}

#[test]
fn gc_strings_lists_dicts_and_instances_survive_collections() {
    assert_same_under_stress(r#"
shape P { x: int, y: int }
keep = []
i = 0
while i < 3000 {
    s = "item " + str(i)
    d = {"k": s, "n": i}
    p = P(i, i + 1)
    if i % 100 == 0 { keep.push([s, d, p]) }
    i = i + 1
}
t = 0
for e in keep { t = t + len(e[0]) + e[1]["n"] + e[2].y }
show t
show keep[29][0]
show keep[29][1]["k"]
"#);
}

#[test]
fn gc_large_strings_stay_alive() {
    // Over 4 KiB: allocated outside the pages and looked up apart.
    assert_same_under_stress(r#"
base = ""
i = 0
while i < 600 {
    base = base + "abcdefghij"
    i = i + 1
}
vivos = []
k = 0
while k < 20 {
    vivos.push(base + str(k))
    k = k + 1
}
j = 0
t = 0
while j < 3000 {
    t = t + len("tmp " + str(j))
    j = j + 1
}
suma = 0
for v in vivos { suma = suma + len(v) }
show suma
show vivos[19].ends_with("19")
show t
"#);
}

#[test]
fn gc_task_results_survive_collections_after_the_tasks() {
    // Task objects live in the task thread's pages; the main thread keeps
    // them and collects once no task runs.
    assert_same_under_stress(r#"
async fn hacer(n) {
    xs = []
    i = 0
    while i < 50 {
        xs.push("t" + str(n) + "-" + str(i))
        i = i + 1
    }
    return xs
}
ts = []
k = 0
while k < 8 {
    ts.push(hacer(k))
    k = k + 1
}
res = []
for t in ts { res.push(await t) }
b = 0
i = 0
while i < 3000 {
    b = b + len("basura " + str(i))
    i = i + 1
}
total = 0
for xs in res {
    for x in xs { total = total + len(x) }
}
show total
show res[7][49]
show b
"#);
}

#[test]
fn gc_a_pool_no_longer_used_is_still_swept() {
    assert_same_under_stress(r#"
fn dicts(n) {
    i = 0
    t = 0
    while i < n {
        d = {"a": i, "b": i + 1}
        t = t + d["a"]
        i = i + 1
    }
    return t
}
show dicts(3000)
t = 0
i = 0
while i < 3000 {
    t = t + len("s" + str(i))
    i = i + 1
}
show t
"#);
}

#[test]
fn gc_collects_inside_an_act() {
    // The whole loop runs inside a method: it must not block collection.
    let src = r#"
shape Trabajo {
    n: int
    act correr() {
        t = 0
        i = 0
        while i < 2000 {
            t = t + len("valor " + str(i))
            i = i + 1
        }
        return t
    }
}
w = Trabajo(1)
show w.correr()
"#;
    assert_same_under_stress(src);
    let path = write_temp(src);
    let (_, err, ok) = run(
        &["--jit", path.to_str().unwrap()],
        &[("ORION_GC_STRESS", "1"), ("ORION_GC_TRACE", "1")],
    );
    let _ = fs::remove_file(&path);
    assert!(ok, "{err}");
    let collections = err.lines().filter(|l| l.starts_with("[gc]")).count();
    assert!(collections > 1000, "only {collections} collections: the act blocks the collector");
}
