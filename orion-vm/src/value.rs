use std::fmt;
use std::rc::Rc;
use indexmap::IndexMap;
use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex, Condvar};
use std::sync::atomic::{AtomicBool, Ordering};

/// Estado compartido de una tarea async (`spawn` o `async fn`): Condvar para
/// esperar el resultado y `cancel` para cancelarla de forma cooperativa.
#[derive(Debug)]
pub struct TaskHandle {
    result: Mutex<Option<Result<SendValue, String>>>,
    done:   Condvar,
    cancel: AtomicBool,
}

impl TaskHandle {
    pub fn new() -> Arc<Self> {
        Arc::new(TaskHandle {
            result: Mutex::new(None),
            done:   Condvar::new(),
            cancel: AtomicBool::new(false),
        })
    }

    /// Llamado por el worker cuando la tarea termina: guarda el resultado y
    /// despierta a todos los `await` que estén bloqueados en el Condvar.
    pub fn complete(&self, r: Result<SendValue, String>) {
        let mut guard = self.result.lock().unwrap();
        if guard.is_none() {
            *guard = Some(r);
        }
        self.done.notify_all();
    }

    pub fn wait(&self) -> Result<SendValue, String> {
        let mut guard = self.result.lock().unwrap();
        while guard.is_none() {
            guard = self.done.wait(guard).unwrap();
        }
        guard.clone().unwrap()
    }

    /// ¿Ya terminó la tarea? (no bloquea)
    pub fn is_done(&self) -> bool {
        self.result.lock().unwrap().is_some()
    }

    /// Marca la tarea para cancelación cooperativa.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// ¿Se pidió cancelar esta tarea? Consultado por la sub-VM en su bucle.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Datos internos de una instancia de shape
#[derive(Debug, Clone)]
pub struct InstanceData {
    pub shape_name: String,
    pub fields: IndexMap<String, Value>,
}

thread_local! {
    /// Cola de valores pendientes de destruir (ver `Drop for InstanceData`
    /// y `Drop for ListData`).
    static DROP_QUEUE: RefCell<Vec<Value>> = RefCell::new(Vec::new());
    /// `true` mientras un drop de nivel superior está drenando la cola.
    static DROP_DRAINING: Cell<bool> = Cell::new(false);
}

fn drain_drop_queue() {
    DROP_DRAINING.with(|draining| {
        if draining.get() {
            return; // ya hay un drenador más arriba en la pila
        }
        draining.set(true);
        loop {
            let next = DROP_QUEUE.with(|q| q.borrow_mut().pop());
            match next {
                Some(v) => drop(v),
                None => break,
            }
        }
        draining.set(false);
    });
}

impl Drop for InstanceData {
    fn drop(&mut self) {
        if self.fields.is_empty() {
            return;
        }
        DROP_QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            for (_, v) in self.fields.drain(..) {
                q.push(v);
            }
        });
        drain_drop_queue();
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListData(pub Vec<Value>);

impl std::ops::Deref for ListData {
    type Target = Vec<Value>;
    fn deref(&self) -> &Vec<Value> { &self.0 }
}

impl std::ops::DerefMut for ListData {
    fn deref_mut(&mut self) -> &mut Vec<Value> { &mut self.0 }
}

impl Drop for ListData {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        DROP_QUEUE.with(|q| q.borrow_mut().append(&mut self.0));
        drain_drop_queue();
    }
}

/// Versión thread-safe de Value (sin Rc) para paso entre tareas async
#[derive(Debug, Clone)]
pub enum SendValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Decimal(Decimal),
    Str(String),
    List(Vec<SendValue>),
    Dict(IndexMap<String, SendValue>),
    Ptr(u64),
}

/// Convierte un SendValue de vuelta a Value
pub fn from_send(sv: SendValue) -> Value {
    match sv {
        SendValue::Null        => Value::Null,
        SendValue::Bool(b)     => Value::Bool(b),
        SendValue::Int(n)      => Value::Int(n),
        SendValue::Float(f)    => Value::Float(f),
        SendValue::Decimal(d)  => Value::Decimal(d),
        SendValue::Str(s)      => Value::Str(s),
        SendValue::List(items) => Value::list(items.into_iter().map(from_send).collect()),
        SendValue::Dict(map)   => Value::dict(map.into_iter().map(|(k, v)| (k, from_send(v))).collect()),
        SendValue::Ptr(p)      => Value::Ptr(p),
    }
}

/// Tipos de valor nativos de Orion
#[derive(Debug, Clone)]
pub enum Value {
    Int(i64),
    Float(f64),
    /// Exact base-10 number (`19.99d`): 96-bit mantissa, scale up to 28.
    Decimal(Decimal),
    Str(String),
    Bool(bool),
    List(Rc<RefCell<ListData>>),
    /// By-value semantics, shared until written: a write copies only if shared.
    Dict(Rc<IndexMap<String, Value>>),
    Instance(Rc<RefCell<InstanceData>>),
    Closure { fn_name: String, env: Rc<RefCell<IndexMap<String, Value>>> },
    /// Handle a una tarea asíncrona en curso (parking + cancelación).
    Task(Arc<TaskHandle>),
    /// Puntero opaco de C FFI (dirección de memoria como u64)
    Ptr(u64),
    /// Módulo stdlib nativo cargado con `use`
    Module(String),
    Null,
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Int(a), Value::Int(b))       => a == b,
            (Value::Float(a), Value::Float(b))   => a == b,
            (Value::Decimal(a), Value::Decimal(b)) => a == b,
            (Value::Str(a), Value::Str(b))       => a == b,
            (Value::Bool(a), Value::Bool(b))     => a == b,
            (Value::Null, Value::Null)           => true,
            (Value::List(a), Value::List(b))     => *a.borrow() == *b.borrow(),
            (Value::Dict(a), Value::Dict(b))     => a == b,
            (Value::Ptr(a), Value::Ptr(b))       => a == b,
            (Value::Instance(a), Value::Instance(b))  => Rc::ptr_eq(a, b),
            (Value::Closure { fn_name: a, .. }, Value::Closure { fn_name: b, .. }) => a == b,
            (Value::Task(a), Value::Task(b))            => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(n)    => write!(f, "{}", n),
            Value::Float(n)  => write!(f, "{}", n),
            Value::Decimal(d) => write!(f, "{}", d),
            Value::Str(s)    => write!(f, "{}", s),
            Value::Bool(b)   => write!(f, "{}", if *b { "yes" } else { "no" }),
            Value::Null      => write!(f, "null"),
            Value::Ptr(p)    => write!(f, "<ptr 0x{:x}>", p),
            Value::List(items) => {
                let parts: Vec<String> = items.borrow().iter().map(|v| v.to_string()).collect();
                write!(f, "[{}]", parts.join(", "))
            }
            Value::Dict(map) => {
                let parts: Vec<String> = map.iter()
                    .map(|(k, v)| format!("{}: {}", k, v))
                    .collect();
                write!(f, "{{{}}}", parts.join(", "))
            }
            Value::Instance(inst) => write!(f, "<{} instance>", inst.borrow().shape_name),
            Value::Closure { fn_name, .. } => write!(f, "<fn {}>", fn_name),
            Value::Task(_) => write!(f, "<tarea>"),
            Value::Module(m) => write!(f, "<module {}>", m),
        }
    }
}

impl Value {
    /// Construye una lista nueva a partir de un Vec, envolviéndola en el backing
    /// compartido. Usar SIEMPRE esto en vez de `Value::List(vec)` directo.
    pub fn list(items: Vec<Value>) -> Value {
        Value::List(Rc::new(RefCell::new(ListData(items))))
    }

    /// Wraps a map as a dict value.
    pub fn dict(map: IndexMap<String, Value>) -> Value {
        Value::Dict(Rc::new(map))
    }

    pub fn type_name(&self) -> String {
        match self {
            Value::Int(_)      => "int".to_string(),
            Value::Float(_)    => "float".to_string(),
            Value::Decimal(_)  => "decimal".to_string(),
            Value::Str(_)      => "string".to_string(),
            Value::Bool(_)     => "bool".to_string(),
            Value::List(_)     => "list".to_string(),
            Value::Dict(_)     => "dict".to_string(),
            Value::Ptr(_)      => "ptr".to_string(),
            Value::Null                => "null".to_string(),
            Value::Instance(i)         => i.borrow().shape_name.clone(),
            Value::Closure { .. }      => "fn".to_string(),
            Value::Task(_)             => "task".to_string(),
            Value::Module(m)           => format!("module<{}>", m),
        }
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Bool(b)   => *b,
            Value::Int(n)    => *n != 0,
            Value::Float(n)  => *n != 0.0,
            Value::Decimal(d) => !d.is_zero(),
            Value::Str(s)    => !s.is_empty(),
            Value::List(v)   => !v.borrow().is_empty(),
            Value::Dict(m)   => !m.is_empty(),
            Value::Ptr(p)    => *p != 0,
            Value::Instance(_)    => true,
            Value::Closure { .. } => true,
            Value::Task(_)        => true,
            Value::Module(_)      => true,
            Value::Null           => false,
        }
    }

    /// Convierte este valor a SendValue para pasar a una tarea async.
    /// Falla si el valor contiene tipos no thread-safe (Instance, Task).
    pub fn to_send(&self) -> Result<SendValue, String> {
        match self {
            Value::Null        => Ok(SendValue::Null),
            Value::Bool(b)     => Ok(SendValue::Bool(*b)),
            Value::Int(n)      => Ok(SendValue::Int(*n)),
            Value::Float(f)    => Ok(SendValue::Float(*f)),
            Value::Decimal(d)  => Ok(SendValue::Decimal(*d)),
            Value::Str(s)      => Ok(SendValue::Str(s.clone())),
            Value::List(items) => {
                let sv: Result<Vec<_>, _> = items.borrow().iter().map(|v| v.to_send()).collect();
                Ok(SendValue::List(sv?))
            }
            Value::Dict(map) => {
                let mut m = IndexMap::new();
                for (k, v) in map.iter() {
                    m.insert(k.clone(), v.to_send()?);
                }
                Ok(SendValue::Dict(m))
            }
            Value::Ptr(p) => Ok(SendValue::Ptr(*p)),
            Value::Closure { fn_name, .. } =>
                Ok(SendValue::Str(fn_name.clone())),
            Value::Module(m) =>
                Ok(SendValue::Str(format!("<module {}>", m))),
            Value::Instance(_) =>
                Err("Cannot pass an instance to an async function".to_string()),
            Value::Task(_) =>
                Err("Cannot pass a task as an async argument".to_string()),
        }
    }

    pub fn add(&self, other: &Value) -> Result<Value, String> {
        match (self, other) {
            (Value::Int(a), Value::Int(b))     => a.checked_add(*b).map(Value::Int)
                .ok_or_else(|| "Desbordamiento aritmético en suma de enteros".to_string()),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a + b)),
            (Value::Int(a), Value::Float(b))   => Ok(Value::Float(*a as f64 + b)),
            (Value::Float(a), Value::Int(b))   => Ok(Value::Float(a + *b as f64)),
            (Value::Decimal(_), Value::Decimal(_) | Value::Int(_)) | (Value::Int(_), Value::Decimal(_)) =>
                decimal_op(self, other, "+", Decimal::checked_add),
            (Value::Decimal(_), Value::Float(_)) | (Value::Float(_), Value::Decimal(_)) =>
                Err(mixed_float("+")),
            (Value::Str(a), Value::Str(b))         => Ok(Value::Str(format!("{}{}", a, b))),
            (Value::Str(a), b)                     => Ok(Value::Str(format!("{}{}", a, b))),
            (a, Value::Str(b))                     => Ok(Value::Str(format!("{}{}", a, b))),
            (Value::List(a), Value::List(b))        => {
                // Concatenación: produce una lista NUEVA e independiente (no muta
                // ninguno de los operandos). Snapshot de ambos backings.
                let mut result = a.borrow().0.clone();
                result.extend(b.borrow().iter().cloned());
                Ok(Value::list(result))
            }
            _ => Err(format!("Cannot add {} + {}", self.type_name(), other.type_name())),
        }
    }

    pub fn sub(&self, other: &Value) -> Result<Value, String> {
        match (self, other) {
            (Value::Int(a), Value::Int(b))     => a.checked_sub(*b).map(Value::Int)
                .ok_or_else(|| "Integer subtraction overflow".to_string()),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a - b)),
            (Value::Int(a), Value::Float(b))   => Ok(Value::Float(*a as f64 - b)),
            (Value::Float(a), Value::Int(b))   => Ok(Value::Float(a - *b as f64)),
            (Value::Decimal(_), Value::Decimal(_) | Value::Int(_)) | (Value::Int(_), Value::Decimal(_)) =>
                decimal_op(self, other, "-", Decimal::checked_sub),
            (Value::Decimal(_), Value::Float(_)) | (Value::Float(_), Value::Decimal(_)) =>
                Err(mixed_float("-")),
            _ => Err(format!("Cannot subtract {} - {}", self.type_name(), other.type_name())),
        }
    }

    pub fn mul(&self, other: &Value) -> Result<Value, String> {
        match (self, other) {
            (Value::Int(a), Value::Int(b))     => a.checked_mul(*b).map(Value::Int)
                .ok_or_else(|| "Desbordamiento aritmético en multiplicación de enteros".to_string()),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a * b)),
            (Value::Int(a), Value::Float(b))   => Ok(Value::Float(*a as f64 * b)),
            (Value::Float(a), Value::Int(b))   => Ok(Value::Float(a * *b as f64)),
            (Value::Decimal(_), Value::Decimal(_) | Value::Int(_)) | (Value::Int(_), Value::Decimal(_)) =>
                decimal_op(self, other, "*", Decimal::checked_mul),
            (Value::Decimal(_), Value::Float(_)) | (Value::Float(_), Value::Decimal(_)) =>
                Err(mixed_float("*")),
            _ => Err(format!("Cannot multiply {} * {}", self.type_name(), other.type_name())),
        }
    }

    pub fn div(&self, other: &Value) -> Result<Value, String> {
        match (self, other) {
            (_, Value::Int(0))   => Err("División por cero".to_string()),
            (_, Value::Float(f)) if *f == 0.0 => Err("División por cero".to_string()),
            (_, Value::Decimal(d)) if d.is_zero() => Err("División por cero".to_string()),
            (Value::Int(a), Value::Int(b))     => Ok(Value::Float(*a as f64 / *b as f64)),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a / b)),
            (Value::Int(a), Value::Float(b))   => Ok(Value::Float(*a as f64 / b)),
            (Value::Float(a), Value::Int(b))   => Ok(Value::Float(a / *b as f64)),
            (Value::Decimal(_), Value::Decimal(_) | Value::Int(_)) | (Value::Int(_), Value::Decimal(_)) =>
                decimal_op(self, other, "/", decimal_div),
            (Value::Decimal(_), Value::Float(_)) | (Value::Float(_), Value::Decimal(_)) =>
                Err(mixed_float("/")),
            _ => Err(format!("Cannot divide {} / {}", self.type_name(), other.type_name())),
        }
    }

    pub fn compare_eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Int(a), Value::Float(b)) => (*a as f64) == *b,
            (Value::Float(a), Value::Int(b)) => *a == (*b as f64),
            (Value::Decimal(_), Value::Int(_) | Value::Float(_))
            | (Value::Int(_) | Value::Float(_), Value::Decimal(_)) =>
                self.order(other) == Some(std::cmp::Ordering::Equal),
            _ => self == other,
        }
    }

    /// Orden de `sort`, `min` y `max`: números entre sí (int y float
    /// mezclados) y strings entre sí. `None` si no se pueden comparar.
    pub fn order(&self, other: &Value) -> Option<std::cmp::Ordering> {
        match (self, other) {
            (Value::Int(a), Value::Int(b))     => Some(a.cmp(b)),
            (Value::Int(a), Value::Float(b))   => (*a as f64).partial_cmp(b),
            (Value::Float(a), Value::Int(b))   => a.partial_cmp(&(*b as f64)),
            (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
            (Value::Decimal(a), Value::Decimal(b)) => Some(a.cmp(b)),
            (Value::Decimal(a), Value::Int(b))     => Some(a.cmp(&Decimal::from(*b))),
            (Value::Int(a), Value::Decimal(b))     => Some(Decimal::from(*a).cmp(b)),
            (Value::Decimal(a), Value::Float(b))   => a.to_f64()?.partial_cmp(b),
            (Value::Float(a), Value::Decimal(b))   => a.partial_cmp(&b.to_f64()?),
            (Value::Str(a), Value::Str(b))     => Some(a.cmp(b)),
            _ => None,
        }
    }

    pub fn compare_lt(&self, other: &Value) -> Result<bool, String> {
        match (self, other) {
            (Value::Int(a), Value::Int(b))     => Ok(a < b),
            (Value::Float(a), Value::Float(b)) => Ok(a < b),
            (Value::Int(a), Value::Float(b))   => Ok((*a as f64) < *b),
            (Value::Float(a), Value::Int(b))   => Ok(*a < (*b as f64)),
            (Value::Decimal(_), _) | (_, Value::Decimal(_)) => self.order(other).map(|o| o.is_lt())
                .ok_or_else(|| format!("Cannot compare {} < {}", self.type_name(), other.type_name())),
            _ => Err(format!("Cannot compare {} < {}", self.type_name(), other.type_name())),
        }
    }
}

/// El menor (`mayor == false`) o el mayor elemento, con el orden de `Value::order`.
/// Una lista vacía da `null`; dos elementos que no se comparan, un error.
pub fn extremo(items: impl IntoIterator<Item = Value>, mayor: bool, nombre: &str) -> Result<Value, String> {
    let mut best: Option<Value> = None;
    for x in items {
        best = Some(match best {
            None => x,
            Some(b) => {
                let ord = x.order(&b).ok_or_else(|| {
                    format!("{}(): cannot compare {} and {}", nombre, x.type_name(), b.type_name())
                })?;
                let gana = if mayor { ord.is_gt() } else { ord.is_lt() };
                if gana { x } else { b }
            }
        });
    }
    Ok(best.unwrap_or(Value::Null))
}

/// Ordena con `Value::order`. Antes de mover nada comprueba que todo se pueda
/// comparar: mezclar, por ejemplo, números y strings es un error.
pub fn ordenar(items: &mut [Value]) -> Result<(), String> {
    for w in items.windows(2) {
        let comparable = matches!(
            (&w[0], &w[1]),
            (Value::Int(_) | Value::Float(_) | Value::Decimal(_), Value::Int(_) | Value::Float(_) | Value::Decimal(_))
            | (Value::Str(_), Value::Str(_))
        );
        if !comparable {
            return Err(format!("sort(): cannot compare {} and {}", w[0].type_name(), w[1].type_name()));
        }
    }
    items.sort_by(|a, b| a.order(b).unwrap_or(std::cmp::Ordering::Equal));
    Ok(())
}

/// Applies a checked decimal operation; an `int` operand is promoted exactly.
fn decimal_op(a: &Value, b: &Value, op: &str, f: fn(Decimal, Decimal) -> Option<Decimal>)
    -> Result<Value, String>
{
    let (x, y) = (as_decimal(a).unwrap_or_default(), as_decimal(b).unwrap_or_default());
    f(x, y).map(Value::Decimal)
        .ok_or_else(|| format!("Decimal overflow in {} {} {}", x, op, y))
}

/// Division without spurious trailing zeros (`10d / 4` gave `2.50`): an exact
/// result keeps scale(a) - scale(b), like Python's Decimal (`20.00d / 4` = `5.00`).
fn decimal_div(x: Decimal, y: Decimal) -> Option<Decimal> {
    let mut q = x.checked_div(y)?.normalize();
    let ideal = x.scale().saturating_sub(y.scale());
    if q.scale() < ideal { q.rescale(ideal); }
    Some(q)
}

/// `int` and `decimal` as an exact decimal; anything else is `None`.
pub fn as_decimal(v: &Value) -> Option<Decimal> {
    match v {
        Value::Decimal(d) => Some(*d),
        Value::Int(n)     => Some(Decimal::from(*n)),
        _ => None,
    }
}

/// Decimal from a float through its shortest text form, so 0.1 gives 0.1.
pub fn decimal_from_f64(f: f64) -> Result<Decimal, String> {
    if !f.is_finite() {
        return Err(format!("decimal(): {} has no decimal value", f));
    }
    parse_decimal(&format!("{}", f))
        .or_else(|_| Decimal::from_f64(f).ok_or(()))
        .map_err(|_| format!("decimal(): {} is out of range", f))
}

/// Parses `"19.99"`, `"-3"` or `"1.5e3"`.
pub fn parse_decimal(s: &str) -> Result<Decimal, String> {
    let t = s.trim();
    t.parse::<Decimal>()
        .or_else(|_| Decimal::from_scientific(t))
        .map_err(|_| format!("decimal(): '{}' is not a valid decimal number", s))
}

pub fn mixed_float(op: &str) -> String {
    format!("Cannot mix decimal and float in '{}': convert one side with decimal(x) or float(x)", op)
}

/// `d ** n` by squaring; a negative `n` gives `1 / d ** -n`.
pub fn decimal_pow(d: Decimal, n: i64) -> Result<Decimal, String> {
    let overflow = || format!("Decimal overflow in {} ** {}", d, n);
    let (mut base, mut e, mut acc) = (d, n.unsigned_abs(), Decimal::ONE);
    while e > 0 {
        if e & 1 == 1 { acc = acc.checked_mul(base).ok_or_else(overflow)?; }
        e >>= 1;
        if e > 0 { base = base.checked_mul(base).ok_or_else(overflow)?; }
    }
    if n < 0 {
        // acc is also zero when d ** -n underflowed: the true result is too big.
        if acc.is_zero() {
            return Err(if d.is_zero() { "División por cero".to_string() } else { overflow() });
        }
        acc = Decimal::ONE.checked_div(acc).ok_or_else(overflow)?;
    }
    Ok(acc)
}

/// `%` with a decimal operand (the other one decimal or int).
pub fn decimal_rem(a: &Value, b: &Value) -> Result<Value, String> {
    match (a, b) {
        (Value::Decimal(_) | Value::Int(_), Value::Decimal(_) | Value::Int(_)) => {
            let (x, y) = (as_decimal(a).unwrap_or_default(), as_decimal(b).unwrap_or_default());
            if y.is_zero() { return Err("Modulo by zero".to_string()); }
            x.checked_rem(y).map(Value::Decimal).ok_or_else(|| "Decimal overflow in %".to_string())
        }
        (Value::Decimal(_), Value::Float(_)) | (Value::Float(_), Value::Decimal(_)) => Err(mixed_float("%")),
        _ => Err("Modulo only supports integers and decimals".to_string()),
    }
}
