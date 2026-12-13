//! Puente JIT ↔ VM para módulos `.orx`: el módulo se ejecuta en una sub-VM, sus
//! constantes pasan a `OrionVal` y sus funciones quedan como marcadores
//! `TAG_VMFN` que se ejecutan en la VM al llamarlos.

use std::cell::RefCell;
use std::rc::Rc;

use indexmap::IndexMap;

use crate::bytecode::{FunctionDef, ShapeDef};
use crate::eval_value::EvalValue;
use crate::instruction::Instruction;
use crate::value::Value;
use crate::vm::VM;

use super::runtime::{
    alloc_val, fallar, cstr_to_str, string_to_cptr, decode_val, OrionVal, TAG_BOOL, TAG_DICT, TAG_FLOAT,
    TAG_INT, TAG_LIST, TAG_NULL, TAG_STR, TAG_DECIMAL, alloc_decimal, decimal_of,
    alloc_dict, dict_ref, val_to_display, JitDict,
};

/// Marcador de una función de módulo `.orx` ejecutable vía VM.
/// `data_i` = índice en `VM_FN_REFS`.
pub const TAG_VMFN: u8 = 12;

/// Contexto compilado de un módulo `.orx`: funciones, shapes y globales.
pub struct ModuleCtx {
    pub functions: IndexMap<String, FunctionDef>,
    pub shapes: IndexMap<String, ShapeDef>,
    pub globals: IndexMap<String, Value>,
}

thread_local! {
    /// Referencias a funciones de módulo: (contexto, nombre de la función).
    static VM_FN_REFS: RefCell<Vec<(Rc<ModuleCtx>, String)>> = RefCell::new(Vec::new());
    /// The VM that runs bridged builtins (see `rt_call_builtin`).
    static BUILTIN_VM: RefCell<Option<VM>> = const { RefCell::new(None) };
}

pub fn load_orx_module_jit(path: &str) -> i64 {
    use crate::codegen::compile;
    use crate::lexer::lex;
    use crate::parser::parse;

    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => return fallar(format!("Could not read '{}': {}", path, e)),
    };
    let bc = match lex(&src).map_err(|e| format!("lex '{}': {:?}", path, e))
        .and_then(|t| parse(t).map_err(|e| format!("parse '{}': {:?}", path, e)))
        .and_then(|a| compile(a).map_err(|e| format!("compile '{}': {:?}", path, e)))
    {
        Ok(bc) => bc,
        Err(e) => return fallar(e),
    };

    let sub_vm = VM::new(
        bc.main.clone(),
        bc.lines.clone(),
        bc.functions.clone(),
        bc.shapes.clone(),
        bc.extern_fns.clone(),
    );
    let globals = sub_vm.into_globals();

    let ctx = Rc::new(ModuleCtx {
        functions: bc.functions.clone(),
        shapes: bc.shapes.clone(),
        globals,
    });

    let mut map = JitDict::new();
    for fname in ctx.functions.keys() {
        map.insert(fname.clone(), make_vmfn(&ctx, fname));
    }
    for (k, v) in &ctx.globals {
        map.insert(k.clone(), value_to_orion(v));
    }
    alloc_dict(map)
}

/// Registra una función de módulo y devuelve un `OrionVal` TAG_VMFN que la apunta.
pub fn make_vmfn(ctx: &Rc<ModuleCtx>, fn_name: &str) -> i64 {
    let idx = VM_FN_REFS.with(|r| {
        let mut v = r.borrow_mut();
        v.push((Rc::clone(ctx), fn_name.to_string()));
        v.len() - 1
    });
    alloc_val(TAG_VMFN, idx as i64, 0.0)
}

/// Invoca una función de módulo (marcador TAG_VMFN) con los args dados (OrionVal*).
/// Devuelve el resultado convertido a OrionVal.
pub fn call_vmfn(idx: i64, args: &[i64]) -> i64 {
    let (ctx, fn_name) = match VM_FN_REFS.with(|r| r.borrow().get(idx as usize).cloned()) {
        Some(r) => r,
        None => return fallar(format!("JIT: invalid module function reference ({})", idx)),
    };

    let vm_args: Vec<Value> = args.iter().map(|&p| orion_to_value(p)).collect();

    match VM::call_named(
        ctx.functions.clone(),
        ctx.shapes.clone(),
        ctx.globals.clone(),
        &fn_name,
        vm_args,
    ) {
        Ok(v) => value_to_orion(&v),
        Err(e) => fallar(e),
    }
}

//     Conversión OrionVal → Value

pub fn orion_to_value(ptr: i64) -> Value {
    unsafe {
        let v: &OrionVal = &decode_val(ptr);
        match v.tag {
            TAG_NULL => Value::Null,
            TAG_INT => Value::Int(v.data_i),
            TAG_FLOAT => Value::Float(v.data_f),
            TAG_DECIMAL => Value::Decimal(decimal_of(v)),
            TAG_BOOL => Value::Bool(v.data_i != 0),
            TAG_STR => Value::Str(cstr_to_str(v.data_i).to_string()),
            TAG_LIST => {
                let items = &*(v.data_i as *const Vec<i64>);
                Value::list(items.iter().map(|&p| orion_to_value(p)).collect())
            }
            TAG_DICT => {
                let entries = dict_ref(v.data_i);

                if let Some(marca) = entries.get("__native_module__") {
                    return Value::Module(val_to_display(&decode_val(*marca)));
                }

                let mut map: IndexMap<String, Value> = IndexMap::new();
                for (k, p) in entries {
                    // Las funciones de módulo (TAG_VMFN) no se convierten a Value.
                    if decode_val(*p).tag == TAG_VMFN {
                        continue;
                    }
                    map.insert(k.clone(), orion_to_value(*p));
                }
                Value::dict(map)
            }
            _ => Value::Null,
        }
    }
}

//     Conversión Value → OrionVal

pub fn value_to_orion(v: &Value) -> i64 {
    match v {
        Value::Null => alloc_val(TAG_NULL, 0, 0.0),
        Value::Int(n) => alloc_val(TAG_INT, *n, 0.0),
        Value::Float(f) => alloc_val(TAG_FLOAT, 0, *f),
        Value::Decimal(d) => alloc_decimal(*d),
        Value::Bool(b) => alloc_val(TAG_BOOL, if *b { 1 } else { 0 }, 0.0),
        Value::Str(s) => alloc_val(TAG_STR, string_to_cptr(s.clone()), 0.0),
        Value::List(items) => {
            let elems: Vec<i64> = items.borrow().iter().map(value_to_orion).collect();
            let raw = super::heap::box_list(elems);
            alloc_val(TAG_LIST, raw, 0.0)
        }
        Value::Dict(map) => {
            alloc_dict(map.iter().map(|(k, val)| (k.clone(), value_to_orion(val))).collect())
        }
        // A module returned by a module (`excel.f`) stays usable as a module.
        Value::Module(name) => crate::jit::runtime::native_module_val(name),
        // Cierres, instancias, etc. no se puentean.
        _ => alloc_val(TAG_NULL, 0, 0.0),
    }
}

//     OrionVal ↔ EvalValue (stdlib modules)

/// Same as `value_to_eval(orion_to_value(p))` in one pass: going through
/// `Value` doubled the cost of passing 100k rows to csv/json/excel.
pub fn orion_to_eval(ptr: i64) -> EvalValue {
    unsafe {
        let v = decode_val(ptr);
        match v.tag {
            TAG_INT => EvalValue::Int(v.data_i),
            TAG_FLOAT => EvalValue::Float(v.data_f),
            TAG_DECIMAL => EvalValue::Decimal(decimal_of(&v)),
            TAG_BOOL => EvalValue::Bool(v.data_i != 0),
            TAG_STR => EvalValue::Str(cstr_to_str(v.data_i).to_string()),
            TAG_LIST => EvalValue::List((*(v.data_i as *const Vec<i64>)).iter().map(|&p| orion_to_eval(p)).collect()),
            TAG_DICT => {
                let map = dict_ref(v.data_i);
                if let Some(marca) = map.get("__native_module__") {
                    return EvalValue::Module(val_to_display(&decode_val(*marca)));
                }
                let mut m = IndexMap::with_capacity(map.len());
                for (k, &p) in map {
                    if decode_val(p).tag == TAG_VMFN { continue; }
                    m.insert(k.clone(), orion_to_eval(p));
                }
                EvalValue::Dict(m)
            }
            _ => EvalValue::Null,
        }
    }
}

/// Same as `value_to_orion(&eval_to_value(e))` in one pass.
pub fn eval_to_orion(e: EvalValue) -> i64 {
    match e {
        EvalValue::Int(n) => alloc_val(TAG_INT, n, 0.0),
        EvalValue::Float(f) => alloc_val(TAG_FLOAT, 0, f),
        EvalValue::Decimal(d) => alloc_decimal(d),
        EvalValue::Bool(b) => alloc_val(TAG_BOOL, b as i64, 0.0),
        EvalValue::Str(s) => alloc_val(TAG_STR, string_to_cptr(s), 0.0),
        EvalValue::Module(name) => crate::jit::runtime::native_module_val(&name),
        EvalValue::List(items) => {
            // Not `into_iter().collect()`: it would reuse the EvalValue buffer
            // (~10x bigger) for the i64s, and JIT lists are never freed.
            let mut elems: Vec<i64> = Vec::with_capacity(items.len());
            for item in items { elems.push(eval_to_orion(item)); }
            alloc_val(TAG_LIST, super::heap::box_list(elems), 0.0)
        }
        EvalValue::Dict(map) => alloc_dict(map.into_iter().map(|(k, v)| (k, eval_to_orion(v))).collect()),
        _ => alloc_val(TAG_NULL, 0, 0.0),
    }
}

//     Builtins vía puente VM

pub fn is_jit_builtin(name: &str) -> bool {
    matches!(name,
        // conversión / tipos
        "str" | "int" | "float" | "decimal" | "bool" | "type" |
        // numéricos
        "abs" | "sqrt" | "floor" | "ceil" | "round" | "pow" | "factorial" |
        "min" | "max" | "sum" |
        // secuencias (lectura)
        "len" | "range" | "first" | "last" | "contains" | "is_empty" |
        "get" | "slice" | "join" | "keys" | "values" | "has_key" | "repeat" |
        // secuencias (mutan su 1er argumento in-place)
        "push" | "append" | "pop" | "reverse" | "sort" |
        // strings
        "upper" | "lower" | "trim" | "replace" | "split" | "lines" |
        "starts_with" | "ends_with" |
        // tests: fail through the bridge's error path, like any builtin
        "assert" | "assert_eq" | "assert_ne"
    )
}

/// assert_eq / assert_ne on the JIT's own values: converting them to `Value`
/// turned instances into null, so two different instances compared equal.
/// Same strict equality and messages as the VM.
fn assert_jit(name: &str, args: &[i64]) -> i64 {
    use super::runtime::{fallar, jit_vals_strict_eq, val_to_display};
    if args.len() < 2 {
        return fallar(format!("{name}() expects 2 arguments"));
    }
    let show = |p: i64| val_to_display(&unsafe { decode_val(p) });
    let eq = unsafe { jit_vals_strict_eq(args[0], args[1]) };
    if name == "assert_eq" && !eq {
        let header = args.get(2).map(|&m| format!("{} — ", show(m))).unwrap_or_default();
        return fallar(format!("assert_eq: {}esperado: {}\n  obtenido: {}", header, show(args[1]), show(args[0])));
    }
    if name == "assert_ne" && eq {
        return fallar(format!("assert_ne: expected different values, both are: {}", show(args[0])));
    }
    alloc_val(TAG_NULL, 0, 0.0)
}

/// True si el builtin muta in-place su primer argumento (una lista).
fn mutates_first_arg(name: &str) -> bool {
    matches!(name, "push" | "append" | "pop" | "reverse" | "sort")
}

/// Builtins de lista sobre el `Vec` del JIT, sin copiarlo a la VM (eso hacía
/// cada `push` O(n)). Misma semántica que `VM::call_builtin`.
/// str/int/float/round on ints, floats and strings, as `VM::call_builtin` does
/// them; anything else (decimals, bad types) goes to the VM for its message.
fn conversion_directa(name: &str, v: &OrionVal, args: &[i64]) -> Option<i64> {
    let num = || match v.tag { TAG_INT => Some(v.data_i as f64), TAG_FLOAT => Some(v.data_f), _ => None };
    match (name, args.len(), v.tag) {
        ("str", 1, TAG_INT | TAG_FLOAT | TAG_STR | TAG_BOOL | TAG_NULL) =>
            Some(alloc_val(TAG_STR, string_to_cptr(val_to_display(v)), 0.0)),
        ("int", 1, TAG_INT) => Some(args[0]),
        ("int", 1, TAG_FLOAT) => Some(alloc_val(TAG_INT, v.data_f as i64, 0.0)),
        ("int", 1, TAG_STR) => {
            let s = unsafe { cstr_to_str(v.data_i) };
            Some(match s.parse::<i64>() {
                Ok(n) => alloc_val(TAG_INT, n, 0.0),
                Err(_) => fallar(format!("Cannot convert '{}' to int", s)),
            })
        }
        ("float", 1, TAG_INT | TAG_FLOAT) => Some(alloc_val(TAG_FLOAT, 0, num()?)),
        ("float", 1, TAG_STR) => {
            let s = unsafe { cstr_to_str(v.data_i) };
            Some(match s.parse::<f64>() {
                Ok(f) => alloc_val(TAG_FLOAT, 0, f),
                Err(_) => fallar(format!("Cannot convert '{}' to float", s)),
            })
        }
        ("round", 1, TAG_INT | TAG_FLOAT) => Some(alloc_val(TAG_INT, num()?.round() as i64, 0.0)),
        ("round", 2, TAG_INT | TAG_FLOAT) => {
            let d = unsafe { decode_val(args[1]) };
            let digits = match d.tag { TAG_INT => d.data_i, TAG_FLOAT => d.data_f as i64, _ => 0 };
            let factor = 10_f64.powi(digits as i32);
            Some(alloc_val(TAG_FLOAT, 0, (num()? * factor).round() / factor))
        }
        _ => None,
    }
}

fn builtin_directo(name: &str, args: &[i64]) -> Option<i64> {
    let primero = *args.first()?;
    let v = unsafe { decode_val(primero) };
    let null = || alloc_val(TAG_NULL, 0, 0.0);
    if let Some(r) = conversion_directa(name, &v, args) { return Some(r); }
    match (v.tag, name, args.len()) {
        (TAG_STR, "len", 1) => {
            let n = unsafe { cstr_to_str(v.data_i) }.len();
            Some(alloc_val(TAG_INT, n as i64, 0.0))
        }
        // Dict reads on the JIT's map: through the VM they copied the dict.
        (TAG_DICT, _, _) => {
            let map = unsafe { dict_ref(v.data_i) };
            match (name, args.len()) {
                ("len", 1) => Some(alloc_val(TAG_INT, map.len() as i64, 0.0)),
                ("has_key" | "contains", 2) => {
                    let key = val_to_display(&unsafe { decode_val(args[1]) });
                    Some(alloc_val(TAG_BOOL, map.contains_key(&key) as i64, 0.0))
                }
                ("keys", 1) => {
                    let keys: Vec<i64> = map.keys()
                        .map(|k| alloc_val(TAG_STR, string_to_cptr(k.clone()), 0.0)).collect();
                    Some(alloc_val(TAG_LIST, super::heap::box_list(keys), 0.0))
                }
                ("values", 1) => {
                    let vals: Vec<i64> = map.values().copied().collect();
                    Some(alloc_val(TAG_LIST, super::heap::box_list(vals), 0.0))
                }
                _ => None,
            }
        }
        (TAG_LIST, _, _) => {
            let items = unsafe { &mut *(v.data_i as *mut Vec<i64>) };
            match (name, args.len()) {
                ("len", 1) => Some(alloc_val(TAG_INT, items.len() as i64, 0.0)),
                ("push" | "append", 2) => { super::heap::push_item(items, args[1]); Some(primero) }
                // Como la VM: devuelve [elemento, lista].
                ("pop", 1) => {
                    let item = items.pop().unwrap_or_else(null);
                    let par = super::heap::box_list(vec![item, primero]);
                    Some(alloc_val(TAG_LIST, par, 0.0))
                }
                ("first", 1) => Some(items.first().copied().unwrap_or_else(null)),
                ("last", 1) => Some(items.last().copied().unwrap_or_else(null)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `math.f(args)` through the VM's math functions, on the helper VM.
pub fn call_math(fname: &str, args: &[i64]) -> i64 {
    let vm_args: Vec<Value> = args.iter().map(|&p| orion_to_value(p)).collect();
    let vm = BUILTIN_VM.with(|c| c.borrow_mut().take()).unwrap_or_else(|| VM::new(
        vec![Instruction::Halt], vec![0], IndexMap::new(), IndexMap::new(), IndexMap::new()));
    let r = vm.call_math_builtin(fname, vm_args);
    BUILTIN_VM.with(|c| *c.borrow_mut() = Some(vm));
    match r {
        Ok(v) => value_to_orion(&v),
        Err(e) => fallar(e),
    }
}

#[no_mangle]
pub extern "C" fn rt_call_builtin(name_ptr: i64, argc: i64) -> i64 {
    super::heap::poll();
    let name = unsafe { cstr_to_str(name_ptr) };
    let argc = argc as usize;
    // Up to 8 arguments are copied to the stack: a Vec per call cost one
    // malloc and free, more than `push` itself.
    let mut small = [0i64; 8];
    let big: Vec<i64>;
    let arg_ptrs: &[i64] = if argc <= small.len() {
        super::runtime::ARG_BUF.with(|b| {
            let mut b = b.borrow_mut();
            small[..argc].copy_from_slice(&b[..argc]);
            b.drain(..argc);
        });
        &small[..argc]
    } else {
        big = super::runtime::drain_arg_buf(argc);
        &big
    };
    if name == "assert_eq" || name == "assert_ne" { return assert_jit(name, &arg_ptrs); }
    if let Some(r) = builtin_directo(name, &arg_ptrs) { return r; }
    let name = name.to_string();
    let vm_args: Vec<Value> = arg_ptrs.iter().map(|&p| orion_to_value(p)).collect();

    let list_handle: Option<Value> = if mutates_first_arg(&name) {
        match vm_args.first() {
            Some(v @ Value::List(_)) => Some(v.clone()),
            _ => None,
        }
    } else {
        None
    };

    // One helper VM per thread: building one per call cost ~1 µs, more than most builtins.
    // Taken out while in use, so a builtin that calls back in gets a fresh one.
    let mut vm = BUILTIN_VM.with(|c| c.borrow_mut().take()).unwrap_or_else(|| VM::new(
        vec![Instruction::Halt],
        vec![0],
        IndexMap::new(),
        IndexMap::new(),
        IndexMap::new(),
    ));
    let result = vm.call_builtin(&name, vm_args);
    BUILTIN_VM.with(|c| *c.borrow_mut() = Some(vm));

    // Write-back: reflejar la mutación en el OrionVal-lista original.
    if let Some(Value::List(rc)) = list_handle {
        let first_ptr = arg_ptrs[0];
        unsafe {
            let ov = decode_val(first_ptr);
            if ov.tag == TAG_LIST {
                let new_elems: Vec<i64> = rc.borrow().iter().map(value_to_orion).collect();
                *(ov.data_i as *mut Vec<i64>) = new_elems;
            }
        }
    }

    match result {
        Ok(Some(v)) => value_to_orion(&v),
        Ok(None) => alloc_val(TAG_NULL, 0, 0.0),
        Err(e) => fallar(e),
    }
}
