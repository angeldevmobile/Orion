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
    run_exe(std::path::Path::new(env!("CARGO_BIN_EXE_orion")), args, env, RUN_LIMIT)
}

/// A program is killed past this: a collector waiting forever must fail
/// the test, not hang it.
const RUN_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);
/// `--build` compiles the runtime in release the first time (minutes in CI).
const BUILD_LIMIT: std::time::Duration = std::time::Duration::from_secs(1800);

/// Runs `exe`, killed if it takes more than `limit`.
fn run_exe(exe: &std::path::Path, args: &[&str], env: &[(&str, &str)], limit: std::time::Duration) -> (String, String, bool) {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = Command::new(exe)
        .args(args)
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run orion");
    let read = |mut r: Box<dyn Read + Send>| std::thread::spawn(move || {
        let mut s = String::new();
        let _ = r.read_to_string(&mut s);
        s
    });
    let out = read(Box::new(child.stdout.take().unwrap()));
    let err = read(Box::new(child.stderr.take().unwrap()));
    let t0 = std::time::Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().expect("wait for orion") { break st; }
        if t0.elapsed() > limit {
            let _ = child.kill();
            panic!("{} {:?} took more than {:?}", exe.display(), args, limit);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    (out.join().unwrap(), err.join().unwrap(), status.success())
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

/// Runs `src` in the JIT under stress with the trace on; (stdout, collections).
fn collections_under_stress(src: &str) -> (String, usize) {
    let path = write_temp(src);
    let (out, err, ok) = run(
        &["--jit", path.to_str().unwrap()],
        &[("ORION_GC_STRESS", "1"), ("ORION_GC_TRACE", "1")],
    );
    let _ = fs::remove_file(&path);
    assert!(ok, "{err}");
    (out, err.lines().filter(|l| l.starts_with("[gc]")).count())
}

#[test]
fn gc_collects_while_reads_keep_failing() {
    // A failed read allocates its error: it must be a safepoint too.
    let src = r#"
xs = [1, 2, 3]
d = {"a": 1}
n = 0
i = 0
while i < 2000 {
    attempt { x = xs[10] } handle e { n = n + 1 }
    attempt { y = d["b"] } handle e { n = n + 1 }
    i = i + 1
}
show n
"#;
    assert_same_under_stress(src);
    let (_, collections) = collections_under_stress(src);
    assert!(collections > 1000, "only {collections} collections: failed reads skip the safepoint");
}

#[test]
fn gc_takes_over_the_pages_of_finished_tasks() {
    // Each task leaves its pages behind; the main thread adopts and sweeps
    // them, keeping the results it still holds.
    let src = r#"
async fn hacer(n) {
    xs = []
    i = 0
    while i < 40 {
        xs.push("t" + str(n) + "-" + str(i))
        i = i + 1
    }
    return xs
}
keep = []
k = 0
while k < 60 {
    r = await hacer(k)
    if k % 10 == 0 { keep.push(r) }
    k = k + 1
}
total = 0
for xs in keep {
    for x in xs { total = total + len(x) }
}
show total
show keep[5][39]
"#;
    assert_same_under_stress(src);
    let (_, collections) = collections_under_stress(src);
    assert!(collections > 100, "only {collections} collections: finished tasks block the collector");
}

/// Builds `src` with `--build` and runs the executable under GC stress with
/// tracing; (interpreter stdout, executable stdout, executable stderr).
/// None when there is no system linker.
fn run_aot_under_stress(src: &str) -> Option<(String, String, String)> {
    let dir = std::env::temp_dir().join("orion_gc_aot");
    fs::create_dir_all(&dir).unwrap();
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let orx = dir.join(format!("gc_{}_{}.orx", std::process::id(), id));
    let exe = orx.with_extension(if cfg!(windows) { "exe" } else { "bin" });
    fs::write(&orx, src).unwrap();
    let (vm, vm_err, vm_ok) = run(&[orx.to_str().unwrap()], &[]);
    assert!(vm_ok, "{vm_err}");
    let (b_out, b_err, b_ok) = run_exe(
        std::path::Path::new(env!("CARGO_BIN_EXE_orion")),
        &["--build", orx.to_str().unwrap(), "-o", exe.to_str().unwrap()], &[], BUILD_LIMIT,
    );
    let log = format!("{b_out}{b_err}");
    if !b_ok || !exe.exists() {
        let _ = fs::remove_file(&orx);
        if log.contains("Linker") || log.contains("linker") || log.contains("program not found") {
            eprintln!("aot: no linker available, test skipped");
            return None;
        }
        panic!("orion --build failed:\n{log}");
    }
    assert!(!log.contains("Bytecode:"), "built as a bytecode bundle, not native:\n{log}");
    let (stdout, stderr, ok) = run_exe(&exe, &[], &[("ORION_GC_STRESS", "1"), ("ORION_GC_TRACE", "1")], RUN_LIMIT);
    let _ = fs::remove_file(&orx);
    let _ = fs::remove_file(&exe);
    assert!(ok, "{stderr}");
    let stdout = stdout.replace("\r\n", "\n");
    assert_eq!(vm.replace("\r\n", "\n"), stdout, "executable differs from the interpreter under GC stress");
    Some((vm, stdout, stderr))
}

#[test]
fn gc_aot_executable_collects_and_keeps_live_values() {
    // `--build` enters through `rt_run_main`: same collector, same results.
    let Some((_, _, stderr)) = run_aot_under_stress(r#"
shape P { x: int, y: int }
keep = []
i = 0
while i < 1500 {
    s = "item " + str(i)
    d = {"k": s, "n": i}
    if i % 100 == 0 { keep.push([s, d, P(i, i + 1)]) }
    i = i + 1
}
for e in keep { show e[0] + " " + str(e[1]["n"]) + " " + str(e[2].y) }
"#) else { return };
    let collections = stderr.lines().filter(|l| l.starts_with("[gc]")).count();
    assert!(collections > 1000, "only {collections} collections in the executable");
}

#[test]
fn gc_aot_executable_collects_while_tasks_run() {
    // Workers register, task arguments stay pinned and sleeping or awaiting
    // threads count as stopped in a native executable too.
    let Some((_, _, stderr)) = run_aot_under_stress(r#"
use task
async fn usa(xs, s, d) {
    t = 0
    for x in xs { t = t + len(x) }
    i = 0
    while i < 300 {
        t = t + len("tmp " + str(i))
        if i % 100 == 0 { task.sleep(1) }
        i = i + 1
    }
    return t + len(s) + len(d["k"])
}
ts = []
k = 0
while k < 20 {
    ts.push(usa(["a" + str(k), "bb" + str(k)], "texto " + str(k), {"k": "clave " + str(k)}))
    k = k + 1
}
b = 0
i = 0
while i < 2000 {
    b = b + len("principal " + str(i))
    i = i + 1
}
total = 0
for t in ts { total = total + await t }
show total
show b
"#) else { return };
    let with_tasks = stderr.lines()
        .filter(|l| l.starts_with("[gc]"))
        .filter_map(|l| l.split(" threads").next()?.rsplit(' ').next()?.parse::<usize>().ok())
        .filter(|&n| n >= 2)
        .count();
    assert!(with_tasks > 100, "only {with_tasks} collections while tasks ran in the executable");
}

#[test]
fn gc_collects_while_tasks_run() {
    // Tasks that allocate stop at safepoints, and a sleeping one or a main
    // thread in `await` count as stopped: collections need not wait.
    let src = r#"
use task
async fn guarda(n) {
    xs = []
    i = 0
    while i < 600 {
        xs.push({"n": n, "s": "valor " + str(n * 10000 + i)})
        if i % 200 == 0 { task.sleep(1) }
        i = i + 1
    }
    return xs
}
async fn duerme(ms) {
    task.sleep(ms)
    return "desperte " + str(ms)
}
ts = []
k = 0
while k < 3 {
    ts.push(guarda(k))
    k = k + 1
}
d = duerme(20)
basura = 0
i = 0
while i < 2000 {
    basura = basura + len("principal " + str(i))
    i = i + 1
}
total = 0
for t in ts {
    xs = await t
    for x in xs { total = total + len(x["s"]) + x["n"] }
}
show total
show await d
show basura
"#;
    assert_same_under_stress(src);
    let path = write_temp(src);
    let (_, err, ok) = run(
        &["--jit", path.to_str().unwrap()],
        &[("ORION_GC_STRESS", "1"), ("ORION_GC_TRACE", "1")],
    );
    let _ = fs::remove_file(&path);
    assert!(ok, "{err}");
    let with_tasks = err.lines()
        .filter(|l| l.starts_with("[gc]"))
        .filter_map(|l| l.split(" threads").next()?.rsplit(' ').next()?.parse::<usize>().ok())
        .filter(|&n| n >= 3)
        .count();
    assert!(with_tasks > 100, "only {with_tasks} collections while tasks ran");
}

#[test]
fn gc_a_task_that_never_allocates_does_not_hang() {
    // It never reaches a safepoint: collections are put off ("[gc-wait]"),
    // not waited for, and the main thread goes on. JIT only: the
    // interpreter would take minutes over this loop in a debug build.
    let path = write_temp(r#"
async fn gira(n) {
    t = 0
    i = 0
    while i < n {
        t = t + i % 7
        i = i + 1
    }
    return t
}
g = gira(100000000)
b = 0
i = 0
while i < 3000 {
    b = b + len("principal " + str(i))
    i = i + 1
}
show b
show await g
"#);
    let (out, err, ok) = run(
        &["--jit", path.to_str().unwrap()],
        &[("ORION_GC_STRESS", "1"), ("ORION_GC_TRACE", "1")],
    );
    let _ = fs::remove_file(&path);
    assert!(ok, "{err}");
    assert_eq!(out.lines().filter(|l| !l.starts_with("[Orion]")).collect::<Vec<_>>(), ["40890", "299999995"]);
    assert!(err.contains("[gc-wait]"), "no collection was put off while the task ran");
}

#[test]
fn gc_task_arguments_on_the_heap_survive_until_the_task_runs() {
    // Made just before the call and held by no variable: until the task
    // starts, only the pinned arguments keep them alive.
    assert_same_under_stress(r#"
async fn usa(xs, s, d) {
    t = 0
    for x in xs { t = t + len(x) }
    i = 0
    while i < 200 {
        t = t + len("tmp " + str(i))
        i = i + 1
    }
    return t + len(s) + len(d["k"])
}
ts = []
k = 0
while k < 20 {
    ts.push(usa(["a" + str(k), "bb" + str(k)], "texto " + str(k), {"k": "clave " + str(k)}))
    k = k + 1
}
total = 0
for t in ts { total = total + await t }
show total
"#);
}

#[test]
fn gc_globals_replaced_while_a_task_reads_them() {
    // Globals are shared: they are read when marking, never from a copy a
    // thread saved when it stopped.
    assert_same_under_stress(r#"
async fn lee(n) {
    t = 0
    i = 0
    while i < n {
        t = t + len(cfg + str(i))
        i = i + 1
    }
    return t
}
cfg = "inicio"
g = lee(3000)
k = 0
while k < 3000 {
    cfg = "valor " + str(k)
    k = k + 1
}
show await g > 0
show cfg
"#);
}
