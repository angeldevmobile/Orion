//! Writes through a path (`s["k"]["n"] = v`, `c.d["k"] = v`, `s.k.n = v`).
//! Dicts are values, so each changed level has to go back into its parent.
//! Both engines used to drop the write the same way, so the VM-vs-JIT fuzzer
//! could not see it: here the expected output comes from a model.

use std::cell::RefCell;
use std::fs;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn write_temp(src: &str) -> std::path::PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut p = std::env::temp_dir();
    p.push(format!("orion_nested_{}_{}.orx", std::process::id(), id));
    fs::write(&p, src).expect("write temp file");
    p
}

/// stdout without timing lines, and whether the JIT compiled it natively.
fn run(args: &[&str]) -> (String, String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_orion")).args(args).output().expect("run orion");
    let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    let stdout: String = stdout.lines()
        .filter(|l| !l.starts_with("[Orion]") && !l.starts_with("[JIT]"))
        .map(|l| format!("{l}\n"))
        .collect();
    (stdout, String::from_utf8_lossy(&out.stderr).into_owned(), out.status.success())
}

/// Interpreter and JIT (compiled natively) both print `expected`.
fn check(src: &str, expected: &str) -> Result<(), String> {
    let path = write_temp(src);
    let p = path.to_str().unwrap();
    let (vm, vm_err, vm_ok) = run(&[p]);
    let (jit, jit_err, jit_ok) = run(&["--jit", p]);
    let _ = fs::remove_file(&path);
    if !vm_ok { return Err(format!("interpreter failed:\n{vm_err}")); }
    if !jit_ok { return Err(format!("JIT failed:\n{jit_err}")); }
    if jit_err.contains("falling back") { return Err(format!("not compiled natively:\n{jit_err}")); }
    if vm != expected { return Err(format!("interpreter:\n{vm}--- expected ---\n{expected}")); }
    if jit != expected { return Err(format!("JIT:\n{jit}--- expected ---\n{expected}")); }
    Ok(())
}

fn assert_output(src: &str, expected: &str) {
    if let Err(e) = check(src, expected) { panic!("{e}\n--- program ---\n{src}"); }
}

#[test]
fn nested_dict_writes_reach_the_variable() {
    assert_output(r#"
s = {"k": {"n": 1}}
s["k"]["n"] = 9
show s
p = [{"x": 1}]
p[0]["x"] = 5
show p
t = {"a": {"b": {"c": 1}}}
t["a"]["b"]["c"] = 2
t["a"]["b"]["new"] = 3
show t
s.k.n = 2
show s
s.k["n"] = 3
show s
s["k"].n = 4
show s
m = [[{"v": 1}]]
m[0][0]["v"] = 2
m[0][0].w = 3
show m
fn f() {
    d = {"k": {"n": 1}}
    d["k"]["n"] = 7
    return d
}
show f()
"#, "{k: {n: 9}}\n[{x: 5}]\n{a: {b: {c: 2, new: 3}}}\n{k: {n: 2}}\n{k: {n: 3}}\n{k: {n: 4}}\n[[{v: 2, w: 3}]]\n{k: {n: 7}}\n");
}

#[test]
fn nested_writes_keep_dicts_as_values() {
    // A copy taken before or after the write keeps its own value; a list is
    // shared, so the change shows through every name that holds it.
    assert_output(r#"
s = {"k": {"n": 1}}
s["k"]["n"] = 2
a = s["k"]
a["n"] = 50
s["k"]["n"] = 3
show s
show a
fn change(d) {
    d["n"] = 99
    return d
}
show change(s["k"])
show s
l = [{"x": 1}]
q = l
x = l[0]
l[0]["x"] = 9
x["x"] = 4
show q
show x
for d in l { d["x"] = 0 }
show l
"#, "{k: {n: 3}}\n{n: 50}\n{n: 99}\n{k: {n: 3}}\n[{x: 9}]\n{x: 4}\n[{x: 9}]\n");
}

#[test]
fn nested_writes_through_fields_and_me() {
    assert_output(r#"
shape C {
    d
    items
    act put(v) {
        me.d["k"]["n"] = v
        d["k"]["m"] = v + 1
        return d
    }
}
c = C({"k": {"n": 0}}, [{"x": 0}])
show c.put(5)
show c.d
c.d["k"]["n"] = 8
c.items[0]["x"] = 6
show c.d
show c.items
"#, "{k: {n: 5, m: 6}}\n{k: {n: 5, m: 6}}\n{k: {n: 8, m: 6}}\n[{x: 6}]\n");
}

#[test]
fn nested_write_evaluates_each_index_once() {
    assert_output(r#"
fn key() {
    show "key"
    return "k"
}
s = {"k": {"n": 1}}
s[key()]["n"] = 8
show s
attempt {
    s["zz"]["n"] = 1
} handle e {
    show e
}
show s
"#, "key\n{k: {n: 8}}\nKey 'zz' not found\n{k: {n: 8}}\n");
}

#[test]
fn a_list_on_the_path_is_not_written_back() {
    // The value removes the list the path went through: the write lands in
    // the removed list and `m` keeps what is left.
    assert_output(r#"
m = [[1], [2]]
m[-1][0] = m.pop()[0] + 5
show m
"#, "[[1]]\n");
}

#[test]
fn nothing_above_a_list_is_written_back() {
    // The list changed in place, so the dict above it did not: it must not go
    // back into `m`, which no longer has that slot.
    assert_output(r#"
m = [{"l": [1]}]
m[0]["l"][0] = m.pop()["l"][0] + 5
show m
g = {"l": [{"x": 1}]}
g["l"][0]["x"] = 2
show g
"#, "[]\n{l: [{x: 2}]}\n");
}

#[test]
fn a_constant_dict_is_not_changed() {
    assert_output(r#"
const d = {"k": {"n": 1}}
attempt { d["k"]["n"] = 2 } handle e { show e }
show d
const e1 = {"k": 1}
attempt { e1["k"] = 2 } handle e { show e }
show e1
"#, "Cannot reassign 'd': it is a constant\n{k: {n: 1}}\nCannot reassign 'e1': it is a constant\n{k: 1}\n");
}

#[test]
fn a_method_writing_into_a_global_dict() {
    assert_output(r#"
g = {"k": {"n": 1}}
shape S {
    x
    act change() {
        g["k"]["n"] = 2
        return g
    }
}
s = S(1)
attempt { show s.change() } handle e { show e }
show g
"#, "Cannot change the global dict 'g' inside a function: pass it as an argument and return it\n{k: {n: 1}}\n");
}

#[test]
fn a_nested_write_into_a_global_from_a_function() {
    // A list or instance read from a global changes in place; a dict would
    // need storing back into the global, which is an error in both engines.
    assert_output(r#"
m = [[0]]
fn put() {
    m[0][0] = 1
}
put()
show m
shape B { d }
b = B({"k": {"n": 0}})
fn put_field() {
    b.d["k"]["n"] = 2
}
put_field()
show b.d
g = {"a": {"n": 1}}
fn change() {
    g["a"]["n"] = 2
}
attempt { change() } handle e { show e }
show g
fn with_param(d) {
    d["a"]["n"] = 3
    return d
}
show with_param(g)
show g
"#, "[[1]]\n{k: {n: 2}}\nCannot change the global dict 'g' inside a function: pass it as an argument and return it\n{a: {n: 1}}\n{a: {n: 3}}\n{a: {n: 1}}\n");
}

//  Model-based fuzzing

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self { Rng(seed | 1) }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u32) -> u32 { (self.next() % n as u64) as u32 }
    fn chance(&mut self, num: u32, den: u32) -> bool { self.below(den) < num }
}

/// Orion's semantics: a dict is a value (cloned with its parent), a list is
/// shared (the `Rc` is cloned, not the items).
#[derive(Clone)]
enum M {
    Int(i64),
    Dict(Vec<(String, M)>),
    List(Rc<RefCell<Vec<M>>>),
}

#[derive(Clone)]
enum Key { S(String), I(usize) }

impl M {
    fn show(&self) -> String {
        match self {
            M::Int(n) => n.to_string(),
            M::Dict(es) => format!("{{{}}}", es.iter().map(|(k, v)| format!("{k}: {}", v.show())).collect::<Vec<_>>().join(", ")),
            M::List(l) => format!("[{}]", l.borrow().iter().map(M::show).collect::<Vec<_>>().join(", ")),
        }
    }
    fn literal(&self) -> String {
        match self {
            M::Int(n) => n.to_string(),
            M::Dict(es) => format!("{{{}}}", es.iter().map(|(k, v)| format!("\"{k}\": {}", v.literal())).collect::<Vec<_>>().join(", ")),
            M::List(l) => format!("[{}]", l.borrow().iter().map(M::literal).collect::<Vec<_>>().join(", ")),
        }
    }
    fn has_list(&self) -> bool {
        match self {
            M::Int(_) => false,
            M::Dict(es) => es.iter().any(|(_, v)| v.has_list()),
            M::List(_) => true,
        }
    }
    fn keys(&self) -> Vec<Key> {
        match self {
            M::Int(_) => vec![],
            M::Dict(es) => es.iter().map(|(k, _)| Key::S(k.clone())).collect(),
            M::List(l) => (0..l.borrow().len()).map(Key::I).collect(),
        }
    }
    fn child(&self, k: &Key) -> M {
        match (self, k) {
            (M::Dict(es), Key::S(k)) => es.iter().find(|(n, _)| n == k).unwrap().1.clone(),
            (M::List(l), Key::I(i)) => l.borrow()[*i].clone(),
            _ => unreachable!(),
        }
    }
    fn set(&mut self, path: &[Key], v: M) {
        match (self, &path[0]) {
            (M::Dict(es), Key::S(k)) => match es.iter_mut().find(|(n, _)| n == k) {
                Some(e) if path.len() == 1 => e.1 = v,
                Some(e) => e.1.set(&path[1..], v),
                None => es.push((k.clone(), v)),
            },
            (M::List(l), Key::I(i)) => {
                let mut items = l.borrow_mut();
                if path.len() == 1 { items[*i] = v } else { items[*i].set(&path[1..], v) }
            }
            _ => unreachable!(),
        }
    }
    fn is_container(&self) -> bool { !matches!(self, M::Int(_)) }
}

struct Gen {
    rng: Rng,
    lines: Vec<String>,
    expected: String,
    roots: Vec<(String, M)>,
    copies: u32,
}

impl Gen {
    fn tree(&mut self, depth: u32) -> M {
        if depth == 0 || self.rng.chance(1, 3) {
            return M::Int(self.rng.below(120) as i64 - 20);
        }
        let n = 1 + self.rng.below(3);
        if self.rng.chance(1, 2) {
            let mut es: Vec<(String, M)> = Vec::new();
            for _ in 0..n {
                let k = format!("k{}", self.rng.below(5));
                let v = self.tree(depth - 1);
                if !es.iter().any(|(n, _)| *n == k) { es.push((k, v)); }
            }
            M::Dict(es)
        } else {
            M::List(Rc::new(RefCell::new((0..n).map(|_| self.tree(depth - 1)).collect())))
        }
    }

    fn container(&mut self) -> M {
        loop {
            let t = self.tree(3);
            if t.is_container() { return t; }
        }
    }

    /// A path from `m` to a key of one of its containers.
    fn path(&mut self, m: &M) -> Vec<Key> {
        let mut path = Vec::new();
        let mut cur = m.clone();
        loop {
            let keys = cur.keys();
            if let M::Dict(_) = cur {
                if self.rng.chance(1, 5) {
                    path.push(Key::S(format!("k{}", self.rng.below(6))));
                    return path;
                }
            }
            let k = keys[self.rng.below(keys.len() as u32) as usize].clone();
            let child = cur.child(&k);
            path.push(k);
            if child.is_container() && !child.keys().is_empty() && self.rng.chance(2, 3) {
                cur = child;
            } else {
                return path;
            }
        }
    }

    fn text(&mut self, root: &str, path: &[Key]) -> String {
        let mut s = root.to_string();
        for k in path {
            match k {
                Key::S(k) if self.rng.chance(1, 3) => s += &format!(".{k}"),
                Key::S(k) => s += &format!("[\"{k}\"]"),
                Key::I(i) => s += &format!("[{i}]"),
            }
        }
        s
    }

    fn show(&mut self, expr: &str, m: &M) {
        self.lines.push(format!("show {expr}"));
        self.expected += &m.show();
        self.expected.push('\n');
    }

    fn op(&mut self) {
        let r = self.rng.below(self.roots.len() as u32) as usize;
        let (name, m) = self.roots[r].clone();
        let path = self.path(&m);
        match self.rng.below(10) {
            0..=5 => {
                // Write an int, a new structure, or a node read from a root.
                let (v, text) = match self.rng.below(4) {
                    0 => { let t = self.tree(2); let l = t.literal(); (t, l) }
                    1 => {
                        let s = self.rng.below(self.roots.len() as u32) as usize;
                        let (sname, src) = self.roots[s].clone();
                        let p = self.path(&src);
                        let (node, taken) = existing(&src, &p);
                        // A node with a list could end up inside that list: a cycle.
                        if node.has_list() { (M::Int(7), "7".to_string()) } else { let t = self.text(&sname, &taken); (node, t) }
                    }
                    _ => { let n = self.rng.below(1000) as i64; (M::Int(n), n.to_string()) }
                };
                let target = self.text(&name, &path);
                self.lines.push(format!("{target} = {text}"));
                self.roots[r].1.set(&path, v);
            }
            6..=7 => {
                // A copy: a dict keeps its value, a list stays shared.
                let (node, taken) = existing(&m, &path);
                if node.is_container() && !node.keys().is_empty() {
                    self.copies += 1;
                    let cp = format!("cp{}", self.copies);
                    let src = self.text(&name, &taken);
                    self.lines.push(format!("{cp} = {src}"));
                    self.roots.push((cp, node));
                }
            }
            _ => {
                let expr = name.clone();
                self.show(&expr, &m);
            }
        }
    }

    fn program(seed: u64, in_fn: bool, with_field: bool) -> (String, String) {
        let mut g = Gen { rng: Rng::new(seed), lines: Vec::new(), expected: String::new(), roots: Vec::new(), copies: 0 };
        let r0 = g.container();
        g.lines.push(format!("r0 = {}", r0.literal()));
        g.roots.push(("r0".into(), r0));
        if with_field {
            let f = g.container();
            g.lines.push(format!("o = H({})", f.literal()));
            g.roots.push(("o.r".into(), f));
        }
        let n = 6 + g.rng.below(12);
        for _ in 0..n { g.op(); }
        for (name, m) in g.roots.clone() { g.show(&name, &m); }
        let mut src = String::from("shape H {\n    r\n}\n");
        if in_fn {
            src += "fn body() {\n";
            for l in &g.lines { src += &format!("    {l}\n"); }
            src += "}\nbody()\n";
        } else {
            for l in &g.lines { src += &format!("{l}\n"); }
        }
        (src, g.expected)
    }
}

/// The node at the part of `path` that exists in `m`, and that part.
fn existing(m: &M, path: &[Key]) -> (M, Vec<Key>) {
    let mut node = m.clone();
    let mut taken = Vec::new();
    for k in path {
        if !node.keys().iter().any(|x| same(x, k)) { break; }
        node = node.child(k);
        taken.push(k.clone());
    }
    (node, taken)
}

fn same(a: &Key, b: &Key) -> bool {
    match (a, b) {
        (Key::S(x), Key::S(y)) => x == y,
        (Key::I(x), Key::I(y)) => x == y,
        _ => false,
    }
}

/// Raise with `ORION_FUZZ_N=2000 cargo test --test nested_assign`.
#[test]
fn nested_assign_fuzz_matches_the_model() {
    let n: u64 = std::env::var("ORION_FUZZ_N").ok().and_then(|s| s.parse().ok()).unwrap_or(80);
    let base: u64 = std::env::var("ORION_FUZZ_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0xD1C7);
    for i in 0..n {
        let seed = base.wrapping_add(i).wrapping_mul(0x100000001B3);
        let (src, expected) = Gen::program(seed, i % 2 == 1, (i / 2) % 2 == 1);
        if let Err(e) = check(&src, &expected) {
            panic!("iteration {i} (seed {seed:#x}, ORION_FUZZ_SEED={base}):\n{e}\n--- program ---\n{src}");
        }
    }
}
