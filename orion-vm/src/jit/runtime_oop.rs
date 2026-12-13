//! Runtime OOP del JIT: instancias con TAG_INSTANCE y acts compilados en
//! METHOD_TABLE, llamados por puntero.

use std::cell::RefCell;
use indexmap::IndexMap as HashMap;

use super::runtime::{
    fallar, nombre_tipo,
    alloc_val, cstr_to_str, string_to_cptr, val_to_display, decode_val,
    alloc_dict, dict_mut, dict_ref, is_shared,
    ARG_BUF, TAG_BOOL, TAG_DECIMAL, TAG_DICT, TAG_FLOAT, TAG_INT, TAG_LIST, TAG_NULL, TAG_STR,
};
use crate::value::Value;

pub const TAG_INSTANCE: u8 = 7;

//     Estructura de instancia

/// Instancia de un shape. Apuntada por `OrionVal.data_i`.
pub struct OrionInstance {
    pub shape_name: String,
    pub fields: Vec<(String, i64)>,
    pub parents: Vec<String>,
}

//     TLS de OOP

thread_local! {
    /// Pila de self (soporta llamadas a métodos anidadas).
    pub(crate) static SELF_STACK: RefCell<Vec<i64>> = RefCell::new(Vec::new());
    /// "ShapeName::act_name" → fn_ptr como i64.
    pub(crate) static METHOD_TABLE: RefCell<HashMap<String, i64>> = RefCell::new(HashMap::new());
    /// Campos registrados por shape: "ShapeName" → Vec<field_name>.
    pub(crate) static SHAPE_FIELDS: RefCell<HashMap<String, Vec<String>>> = RefCell::new(HashMap::new());
    /// Padres por shape: "ShapeName" → Vec<parent_name>.
    pub(crate) static SHAPE_PARENTS: RefCell<HashMap<String, Vec<String>>> = RefCell::new(HashMap::new());
}

//     Helpers internos

unsafe fn get_inst(val_ptr: i64) -> &'static OrionInstance {
    let oval = decode_val(val_ptr);
    &*(oval.data_i as *const OrionInstance)
}

unsafe fn get_inst_mut(val_ptr: i64) -> &'static mut OrionInstance {
    let oval = decode_val(val_ptr);
    &mut *(oval.data_i as *mut OrionInstance)
}

fn alloc_instance(inst: OrionInstance) -> i64 {
    alloc_val(TAG_INSTANCE, super::heap::box_instance(inst), 0.0)
}

/// Llama un act compilado (fn ptr) con 0-8 argumentos desde un slice.
unsafe fn call_act_ptr(fn_ptr: i64, args: &[i64]) -> i64 {
    // No `with_callback`: callers keep only stack values (`obj`, the new
    // instance) after the call, and the stack is scanned.
    call_act_ptr_raw(fn_ptr, args)
}

unsafe fn call_act_ptr_raw(fn_ptr: i64, args: &[i64]) -> i64 {
    type F0 = extern "C" fn() -> i64;
    type F1 = extern "C" fn(i64) -> i64;
    type F2 = extern "C" fn(i64, i64) -> i64;
    type F3 = extern "C" fn(i64, i64, i64) -> i64;
    type F4 = extern "C" fn(i64, i64, i64, i64) -> i64;
    type F5 = extern "C" fn(i64, i64, i64, i64, i64) -> i64;
    type F6 = extern "C" fn(i64, i64, i64, i64, i64, i64) -> i64;
    type F7 = extern "C" fn(i64, i64, i64, i64, i64, i64, i64) -> i64;
    type F8 = extern "C" fn(i64, i64, i64, i64, i64, i64, i64, i64) -> i64;
    match args.len() {
        0 => std::mem::transmute::<i64, F0>(fn_ptr)(),
        1 => std::mem::transmute::<i64, F1>(fn_ptr)(args[0]),
        2 => std::mem::transmute::<i64, F2>(fn_ptr)(args[0], args[1]),
        3 => std::mem::transmute::<i64, F3>(fn_ptr)(args[0], args[1], args[2]),
        4 => std::mem::transmute::<i64, F4>(fn_ptr)(args[0], args[1], args[2], args[3]),
        5 => std::mem::transmute::<i64, F5>(fn_ptr)(args[0], args[1], args[2], args[3], args[4]),
        6 => std::mem::transmute::<i64, F6>(fn_ptr)(args[0], args[1], args[2], args[3], args[4], args[5]),
        7 => std::mem::transmute::<i64, F7>(fn_ptr)(args[0], args[1], args[2], args[3], args[4], args[5], args[6]),
        8 => std::mem::transmute::<i64, F8>(fn_ptr)(args[0], args[1], args[2], args[3], args[4], args[5], args[6], args[7]),
        _ => { return fallar(format!("CallMethod: demasiados argumentos (max 8)")) }
    }
}

//     Registro (llamado desde Rust antes de ejecutar)

/// Registra los campos de un shape para que `rt_create_instance` pueda pre-crearlos.
pub fn register_shape_info(shape_name: &str, fields: Vec<String>, parents: Vec<String>) {
    SHAPE_FIELDS.with(|sf| sf.borrow_mut().insert(shape_name.to_string(), fields));
    SHAPE_PARENTS.with(|sp| sp.borrow_mut().insert(shape_name.to_string(), parents));
}

/// Registra el puntero de función de un act compilado.
pub fn register_method(shape_name: &str, act_name: &str, fn_ptr: i64) {
    let key = format!("{}::{}", shape_name, act_name);
    METHOD_TABLE.with(|mt| mt.borrow_mut().insert(key, fn_ptr));
}

//     Registro desde el propio binario (AOT)

/// Separador de los nombres dentro de un literal de campos/padres.
const SEP: char = '\x1f';

fn split_names(s: &str) -> Vec<String> {
    if s.is_empty() { return Vec::new(); }
    s.split(SEP).map(|x| x.to_string()).collect()
}

/// Une nombres en el literal que consume `rt_register_shape`.
pub fn join_names(names: &[String]) -> String {
    names.join(&SEP.to_string())
}

/// `rt_register_shape(name, "campo1\x1fcampo2", "padre1\x1f...")`
#[no_mangle]
pub extern "C" fn rt_register_shape(name_ptr: i64, fields_ptr: i64, parents_ptr: i64) {
    unsafe {
        let name    = cstr_to_str(name_ptr).to_string();
        let fields  = split_names(cstr_to_str(fields_ptr));
        let parents = split_names(cstr_to_str(parents_ptr));
        register_shape_info(&name, fields, parents);
    }
}

/// `rt_register_method(shape, act, fn_ptr)` — el puntero lo provee el linker.
#[no_mangle]
pub extern "C" fn rt_register_method(shape_ptr: i64, act_ptr: i64, fn_ptr: i64) {
    unsafe {
        let shape = cstr_to_str(shape_ptr).to_string();
        let act   = cstr_to_str(act_ptr).to_string();
        register_method(&shape, &act, fn_ptr);
    }
}

//     Instanciación

/// Crea una instancia con todos sus campos en null.
#[no_mangle]
pub extern "C" fn rt_create_instance(shape_name_ptr: i64) -> i64 {
    unsafe {
        let shape_name = cstr_to_str(shape_name_ptr).to_string();
        let field_names = SHAPE_FIELDS.with(|sf| sf.borrow().get(&shape_name).cloned().unwrap_or_default());
        let parents     = SHAPE_PARENTS.with(|sp| sp.borrow().get(&shape_name).cloned().unwrap_or_default());
        let fields = field_names.iter().map(|f| (f.clone(), alloc_val(TAG_NULL, 0, 0.0))).collect();
        alloc_instance(OrionInstance { shape_name, fields, parents })
    }
}

/// Crea la instancia y la inicializa con los N args del ARG_BUF: vía on_create
#[no_mangle]
pub extern "C" fn rt_create_instance_and_init(shape_name_ptr: i64, n_args: i64) -> i64 {
    super::heap::poll();
    let inst_ptr = rt_create_instance(shape_name_ptr);
    unsafe {
        let shape_name = cstr_to_str(shape_name_ptr).to_string();
        let oc_key = format!("{}::on_create", shape_name);
        let fn_ptr = METHOD_TABLE.with(|mt| mt.borrow().get(&oc_key).copied());

        let args: Vec<i64> = ARG_BUF.with(|b| {
            let mut buf = b.borrow_mut();
            let take = (n_args as usize).min(buf.len());
            buf.drain(..take).collect()
        });

        if let Some(fp) = fn_ptr {
            SELF_STACK.with(|ss| ss.borrow_mut().push(inst_ptr));
            let r = call_act_ptr(fp, &args);
            SELF_STACK.with(|ss| ss.borrow_mut().pop());
            if r == 0 { return 0; }
        } else if !args.is_empty() {
            // Sin on_create: P(5) rellena los campos declarados en orden.
            let inst = get_inst_mut(inst_ptr);
            if args.len() > inst.fields.len() {
                return fallar(format!("'{}' tiene {} campo(s), recibió {} argumento(s)", shape_name, inst.fields.len(), args.len()))
            }
            for (slot, val) in inst.fields.iter_mut().zip(args) {
                slot.1 = val;
            }
        }
    }
    inst_ptr
}

//     Atributos

/// `obj.attr` — funciona en Instance (campo) y Dict (clave).
#[no_mangle]
pub extern "C" fn rt_get_attr(obj: i64, name_ptr: i64) -> i64 {
    unsafe {
        let oval = decode_val(obj);
        match oval.tag {
            TAG_INSTANCE => {
                let inst = get_inst(obj);
                let name = cstr_to_str(name_ptr);
                for (k, v) in &inst.fields {
                    if k == name { return *v; }
                }
                return fallar(format!("GetAttr '{}': campo no encontrado en '{}'", name, inst.shape_name))
            }
            TAG_DICT => {
                let map = dict_ref(oval.data_i);
                let name = cstr_to_str(name_ptr);
                if let Some(&v) = map.get(name) { return v; }
                // On a native module, ask the module, like the VM (`excel.f`).
                if let Some(marker) = map.get("__native_module__") {
                    let mod_name = val_to_display(&decode_val(*marker));
                    return match crate::modules::call(&mod_name, name, vec![]) {
                        Ok(ev) => super::bridge::eval_to_orion(ev),
                        Err(e) => fallar(e),
                    };
                }
                return fallar(format!("GetAttr '{}': key not found in dict/module", name))
            }
            _ => {
                return fallar(format!("GetAttr: not an instance or a dict (tag={})", oval.tag))
            }
        }
    }
}

/// `obj.attr = val` — muta la instancia en-lugar. Retorna el puntero al objeto (mismo).
#[no_mangle]
pub extern "C" fn rt_set_attr(obj: i64, name_ptr: i64, val: i64) -> i64 {
    super::heap::poll();
    unsafe {
        let oval = decode_val(obj);
        let name = cstr_to_str(name_ptr);
        match oval.tag {
            // Instances are shared: set in place and return the same object.
            TAG_INSTANCE => {
                let inst = get_inst_mut(obj);
                match inst.fields.iter_mut().find(|(k, _)| k == name) {
                    Some((_, v)) => *v = val,
                    None => super::heap::push_field(&mut inst.fields, name.to_string(), val),
                }
                obj
            }
            // Dicts are values: return a new dict, like SetIndex and the VM.
            TAG_DICT => {
                let mut map = dict_ref(oval.data_i).clone();
                map.insert(name.to_string(), val);
                alloc_dict(map)
            }
            _ => fallar(format!("SetAttr: cannot set an attribute on a value of type {}", nombre_tipo(&oval))),
        }
    }
}

/// `d.k = v` stored back into `d`: in place unless the dict is shared.
#[no_mangle]
pub extern "C" fn rt_set_attr_var(obj: i64, name_ptr: i64, val: i64) -> i64 {
    super::heap::poll();
    unsafe {
        let oval = decode_val(obj);
        if oval.tag != TAG_DICT || is_shared(obj) { return rt_set_attr(obj, name_ptr, val); }
        super::heap::dict_insert(dict_mut(oval.data_i), cstr_to_str(name_ptr).to_string(), val);
        obj
    }
}

//     IsInstance

/// `obj is ShapeName` → bool.
#[no_mangle]
pub extern "C" fn rt_is_instance(obj: i64, shape_name_ptr: i64) -> i64 {
    unsafe {
        let oval = decode_val(obj);
        if oval.tag != TAG_INSTANCE {
            return alloc_val(TAG_BOOL, 0, 0.0);
        }
        let inst = get_inst(obj);
        let target = cstr_to_str(shape_name_ptr);
        let matches = inst.shape_name == target || inst.parents.iter().any(|p| p == target);
        alloc_val(TAG_BOOL, if matches { 1 } else { 0 }, 0.0)
    }
}

//     Self TLS

/// Empuja self al stack de frames (se llama al iniciar un método de instancia).
#[no_mangle]
pub extern "C" fn rt_push_self(inst_ptr: i64) {
    SELF_STACK.with(|ss| ss.borrow_mut().push(inst_ptr));
}

/// Elimina el self del top del stack (se llama al salir de un método).
#[no_mangle]
pub extern "C" fn rt_pop_self() {
    SELF_STACK.with(|ss| { ss.borrow_mut().pop(); });
}

/// Devuelve el self activo (instrucción PushSelf / `me`).
#[no_mangle]
pub extern "C" fn rt_get_current_self() -> i64 {
    SELF_STACK.with(|ss| ss.borrow().last().copied().unwrap_or_else(|| alloc_val(TAG_NULL, 0, 0.0)))
}

/// Lee un campo del self activo — usado para inicializar vars de campo en act bodies.
#[no_mangle]
pub extern "C" fn rt_get_self_field(name_ptr: i64) -> i64 {
    let self_ptr = SELF_STACK.with(|ss| ss.borrow().last().copied());
    match self_ptr {
        Some(p) => rt_get_attr(p, name_ptr),
        None    => alloc_val(TAG_NULL, 0, 0.0),
    }
}

/// Escribe un campo en el self activo — sincronización en `StoreVar` de campo.
#[no_mangle]
pub extern "C" fn rt_set_self_field(name_ptr: i64, val: i64) {
    let self_ptr = SELF_STACK.with(|ss| ss.borrow().last().copied());
    if let Some(p) = self_ptr {
        rt_set_attr(p, name_ptr, val);
    }
}

//     Dispatch de métodos

/// Dispatch unificado: Str / List / Dict builtins + Instance acts.
/// Los N args ya están en ARG_BUF (empujados por el compilador con rt_push_arg).
#[no_mangle]
pub extern "C" fn rt_call_method(obj: i64, name_ptr: i64, n_args: i64) -> i64 {
    super::heap::poll();
    unsafe {
        let n = n_args as usize;
        let args: Vec<i64> = ARG_BUF.with(|b| {
            let mut buf = b.borrow_mut();
            let take = n.min(buf.len());
            buf.drain(..take).collect()
        });
        let oval = decode_val(obj);
        match oval.tag {
            TAG_STR      => call_method_str(oval.data_i, name_ptr, &args),
            TAG_LIST     => call_method_list(oval.data_i, name_ptr, &args),
            TAG_DICT     => call_method_dict(oval.data_i, name_ptr, &args),
            TAG_INSTANCE => call_method_instance(obj, name_ptr, &args),
            _ => {
                return fallar(format!("CallMethod: tipo no soportado (tag={})", oval.tag))
            }
        }
    }
}

//     Métodos builtin de String

unsafe fn call_method_str(data_i: i64, name_ptr: i64, args: &[i64]) -> i64 {
    let s = cstr_to_str(data_i).to_string();
    let name = cstr_to_str(name_ptr);
    match name {
        "len"        => alloc_val(TAG_INT, s.chars().count() as i64, 0.0),
        "is_empty"   => alloc_val(TAG_BOOL, if s.trim().is_empty() { 1 } else { 0 }, 0.0),
        "trim"       => alloc_val(TAG_STR, string_to_cptr(s.trim().to_string()), 0.0),
        "trim_start" => alloc_val(TAG_STR, string_to_cptr(s.trim_start().to_string()), 0.0),
        "trim_end"   => alloc_val(TAG_STR, string_to_cptr(s.trim_end().to_string()), 0.0),
        "lower"      => alloc_val(TAG_STR, string_to_cptr(s.to_lowercase()), 0.0),
        "upper"      => alloc_val(TAG_STR, string_to_cptr(s.to_uppercase()), 0.0),
        "reverse"    => alloc_val(TAG_STR, string_to_cptr(s.chars().rev().collect()), 0.0),
        "contains" => {
            let needle = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            alloc_val(TAG_BOOL, if s.contains(&needle as &str) { 1 } else { 0 }, 0.0)
        }
        "starts_with" => {
            let prefix = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            alloc_val(TAG_BOOL, if s.starts_with(&prefix as &str) { 1 } else { 0 }, 0.0)
        }
        "ends_with" => {
            let suffix = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            alloc_val(TAG_BOOL, if s.ends_with(&suffix as &str) { 1 } else { 0 }, 0.0)
        }
        "split" => {
            let sep = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            let parts: Vec<i64> = s.split(&sep as &str)
                .map(|p| alloc_val(TAG_STR, string_to_cptr(p.to_string()), 0.0))
                .collect();
            let raw = super::heap::box_list(parts);
            alloc_val(TAG_LIST, raw, 0.0)
        }
        "lines" => {
            let parts: Vec<i64> = s.lines()
                .map(|p| alloc_val(TAG_STR, string_to_cptr(p.to_string()), 0.0))
                .collect();
            alloc_val(TAG_LIST, super::heap::box_list(parts), 0.0)
        }
        "replace" => {
            let from = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            let to   = args.get(1).map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            alloc_val(TAG_STR, string_to_cptr(s.replace(&from as &str, &to)), 0.0)
        }
        // Same rule and message as the VM (a non-int used to count as 1).
        "repeat" => match args.first().map(|&p| decode_val(p)) {
            Some(v) if v.tag == TAG_INT && v.data_i >= 0 =>
                alloc_val(TAG_STR, string_to_cptr(s.repeat(v.data_i as usize)), 0.0),
            _ => fallar("string.repeat() expects a non-negative int"),
        },
        "slice" => {
            let start = args.first().map(|&p| { let v = decode_val(p); if v.tag == TAG_INT { v.data_i as usize } else { 0 } }).unwrap_or(0);
            let end   = args.get(1).map(|&p| { let v = decode_val(p); if v.tag == TAG_INT { v.data_i as usize } else { s.chars().count() } }).unwrap_or(s.chars().count());
            let sliced: String = s.chars().skip(start).take(end.saturating_sub(start)).collect();
            alloc_val(TAG_STR, string_to_cptr(sliced), 0.0)
        }
        "index_of" | "find" => {
            let needle = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            let idx = s.find(&needle as &str).map(|i| i as i64).unwrap_or(-1);
            alloc_val(TAG_INT, idx, 0.0)
        }
        "to_int" | "parse_int" => {
            alloc_val(TAG_INT, s.trim().parse::<i64>().unwrap_or(0), 0.0)
        }
        "to_float" | "parse_float" => {
            alloc_val(TAG_FLOAT, 0, s.trim().parse::<f64>().unwrap_or(0.0))
        }
        _ => {
            return fallar(format!("String has no method '{}'", name))
        }
    }
}

//     Métodos builtin de List

/// El orden de `Value::order` (value.rs) sobre valores del JIT: números entre
/// sí, int y float mezclados, y strings entre sí.
unsafe fn orden(a: i64, b: i64) -> Option<std::cmp::Ordering> {
    let (x, y) = (decode_val(a), decode_val(b));
    match (x.tag, y.tag) {
        (TAG_INT, TAG_INT)     => Some(x.data_i.cmp(&y.data_i)),
        (TAG_INT, TAG_FLOAT)   => (x.data_i as f64).partial_cmp(&y.data_f),
        (TAG_FLOAT, TAG_INT)   => x.data_f.partial_cmp(&(y.data_i as f64)),
        (TAG_FLOAT, TAG_FLOAT) => x.data_f.partial_cmp(&y.data_f),
        (TAG_STR, TAG_STR)     => Some(cstr_to_str(x.data_i).cmp(cstr_to_str(y.data_i))),
        // Decimals (alone or mixed) use the VM's order, so both engines agree.
        (TAG_DECIMAL, _) | (_, TAG_DECIMAL) => {
            use super::bridge::orion_to_value;
            orion_to_value(a).order(&orion_to_value(b))
        }
        _ => None,
    }
}

unsafe fn comparables(a: i64, b: i64) -> bool {
    let num = |t: u8| t == TAG_INT || t == TAG_FLOAT || t == TAG_DECIMAL;
    let (x, y) = (decode_val(a).tag, decode_val(b).tag);
    (num(x) && num(y)) || (x == TAG_STR && y == TAG_STR)
}

/// Como `value::extremo`: el menor o el mayor; lista vacía, null.
unsafe fn extremo(items: &[i64], mayor: bool, nombre: &str) -> i64 {
    let mut best: Option<i64> = None;
    for &x in items {
        let Some(b) = best else { best = Some(x); continue };
        let Some(ord) = orden(x, b) else {
            return fallar(format!("{}(): cannot compare {} and {}",
                nombre, nombre_tipo(&decode_val(x)), nombre_tipo(&decode_val(b))));
        };
        if (mayor && ord.is_gt()) || (!mayor && ord.is_lt()) { best = Some(x); }
    }
    best.unwrap_or_else(|| alloc_val(TAG_NULL, 0, 0.0))
}

unsafe fn call_method_list(data_i: i64, name_ptr: i64, args: &[i64]) -> i64 {
    let items = &mut *(data_i as *mut Vec<i64>);
    let name  = cstr_to_str(name_ptr);
    match name {
        "len"      => alloc_val(TAG_INT, items.len() as i64, 0.0),
        "is_empty" => alloc_val(TAG_BOOL, if items.is_empty() { 1 } else { 0 }, 0.0),
        "first"    => items.first().copied().unwrap_or_else(|| alloc_val(TAG_NULL, 0, 0.0)),
        "last"     => items.last().copied().unwrap_or_else(|| alloc_val(TAG_NULL, 0, 0.0)),
        "push" | "append" => {
            let item = args.first().copied().unwrap_or_else(|| alloc_val(TAG_NULL, 0, 0.0));
            super::heap::push_item(items, item);
            alloc_val(TAG_LIST, data_i, 0.0)
        }
        "reverse" => {
            items.reverse();
            alloc_val(TAG_LIST, data_i, 0.0)
        }
        "contains" => {
            // Same equality as the VM: `["18"].contains(18)` is no.
            if let Some(&item_ptr) = args.first() {
                let found = items.iter().any(|&p| super::runtime::jit_vals_strict_eq(p, item_ptr));
                alloc_val(TAG_BOOL, if found { 1 } else { 0 }, 0.0)
            } else {
                alloc_val(TAG_BOOL, 0, 0.0)
            }
        }
        "join" => {
            let sep = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            let joined = items.iter().map(|&p| val_to_display(&decode_val(p))).collect::<Vec<_>>().join(&sep);
            alloc_val(TAG_STR, string_to_cptr(joined), 0.0)
        }
        "sum" => {
            // Same as the VM's list.sum(): exact for int and decimal (it summed
            // in f64 and skipped decimals), non-numbers skipped.
            use super::bridge::{orion_to_value, value_to_orion};
            let mut total = Value::Int(0);
            for &p in items.iter() {
                if matches!(decode_val(p).tag, TAG_INT | TAG_FLOAT | TAG_DECIMAL) {
                    match total.add(&orion_to_value(p)) {
                        Ok(t) => total = t,
                        Err(e) => return fallar(format!("sum(): {}", e)),
                    }
                }
            }
            value_to_orion(&total)
        }
        "sort" => {
            for w in items.windows(2) {
                if !comparables(w[0], w[1]) {
                    return fallar(format!("sort(): cannot compare {} and {}",
                        nombre_tipo(&decode_val(w[0])), nombre_tipo(&decode_val(w[1]))));
                }
            }
            items.sort_by(|&a, &b| orden(a, b).unwrap_or(std::cmp::Ordering::Equal));
            alloc_val(TAG_LIST, data_i, 0.0)
        }
        "min" => extremo(items, false, "min"),
        "max" => extremo(items, true, "max"),
        "pop" => {
            items.pop().unwrap_or_else(|| alloc_val(TAG_NULL, 0, 0.0))
        }
        _ => { return fallar(format!("List has no method '{}'", name)) }
    }
}

//     Métodos builtin de Dict

unsafe fn call_method_dict(data_i: i64, name_ptr: i64, args: &[i64]) -> i64 {
    use super::bridge::{call_vmfn, eval_to_orion, orion_to_eval, TAG_VMFN};
    let entries = dict_ref(data_i);
    let name    = cstr_to_str(name_ptr);

    if let Some(marker) = entries.get("__native_module__") {
        let mod_name = val_to_display(&decode_val(*marker));
        let eval_args: Vec<crate::eval_value::EvalValue> = args.iter().map(|&p| orion_to_eval(p)).collect();
        return match crate::modules::call(&mod_name, name, eval_args) {
            Ok(ev) => eval_to_orion(ev),
            Err(e) => { return fallar(format!("{}.{}: {}", mod_name, name, e)) }
        };
    }

    // Una función definida en el dict (namespace de paquete `.orx`) tiene
    // prioridad sobre los métodos nativos de dict del mismo nombre.
    if let Some(v) = entries.get(name) {
        let v = decode_val(*v);
        if v.tag == TAG_VMFN {
            return call_vmfn(v.data_i, args);
        }
        // `math.sqrt(x)`: the VM's math code (the JIT's math had only constants).
        if v.tag == TAG_STR {
            if let Some(f) = cstr_to_str(v.data_i).strip_prefix("__math__") {
                return super::bridge::call_math(f, args);
            }
        }
    }

    match name {
        "len"      => alloc_val(TAG_INT, entries.len() as i64, 0.0),
        "is_empty" => alloc_val(TAG_BOOL, if entries.is_empty() { 1 } else { 0 }, 0.0),
        "keys"     => {
            let keys: Vec<i64> = entries.iter()
                .map(|(k, _)| alloc_val(TAG_STR, string_to_cptr(k.clone()), 0.0))
                .collect();
            let raw = super::heap::box_list(keys);
            alloc_val(TAG_LIST, raw, 0.0)
        }
        "values"   => {
            let vals: Vec<i64> = entries.iter().map(|(_, v)| *v).collect();
            let raw = super::heap::box_list(vals);
            alloc_val(TAG_LIST, raw, 0.0)
        }
        "contains" | "has_key" => {
            let key = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            let found = entries.contains_key(&key);
            alloc_val(TAG_BOOL, if found { 1 } else { 0 }, 0.0)
        }
        "get" => {
            let key = args.first().map(|&p| val_to_display(&decode_val(p))).unwrap_or_default();
            entries.get(&key).copied()
                .unwrap_or_else(|| alloc_val(TAG_NULL, 0, 0.0))
        }
        _ => { return fallar(format!("Dict has no method '{}'", name)) }
    }
}

//     Dispatch de acts de instancia

unsafe fn call_method_instance(obj: i64, name_ptr: i64, args: &[i64]) -> i64 {
    let inst      = get_inst(obj);
    let method    = cstr_to_str(name_ptr);
    let key       = format!("{}::{}", inst.shape_name, method);
    let fn_ptr    = METHOD_TABLE.with(|mt| mt.borrow().get(&key).copied());
    match fn_ptr {
        Some(fp) => {
            SELF_STACK.with(|ss| ss.borrow_mut().push(obj));
            let result = call_act_ptr(fp, args);
            SELF_STACK.with(|ss| { ss.borrow_mut().pop(); });
            result
        }
        None => {
            return fallar(format!("Método '{}' no encontrado en '{}'", method, inst.shape_name))
        }
    }
}

