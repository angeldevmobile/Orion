# Backlog

Cosas encontradas y no arregladas todavía, con el motivo por el que importan.
Lo que se arregla sale de aquí y entra en [`CHANGELOG.md`](CHANGELOG.md).

## Prioridades: los trabajos grandes pendientes

Acordado el 2026-10-04: primero publicar lo hecho (v0.1.10) y las tareas
pequeñas; después, estos, en este orden. Cada uno tiene su entrada abajo.

1. **Rendimiento del intérprete** ("El intérprete va unas 30 veces por detrás
   del JIT"). Empezar **perfilando** con `samply` sobre `bench/jit/bucle_int.orx`
   (perfil `profiling` = release con símbolos) y atacar lo que salga: reducir
   `Value` de 72 a ~32 bytes, locales por índice, o el bucle de `step`. No
   cambiar nada a ciegas: FxHash se esperaba mayor y dio un 10-20 %.
2. **JIT por niveles** (más adelante, y solo si el punto 1 no basta):
   interpretar al arrancar y compilar con Cranelift las funciones calientes.
   Usar `--jit` por defecto tal cual no vale: los errores pierden la línea y
   la traza, y compilar todo el programa antes de ejecutarlo cuesta más que
   ejecutar un script corto.
3. ~~**Liberar strings y listas en el JIT**~~ (2026-12-12, PR #12): un
   recolector mark-and-sweep sobre páginas propias; ver "JIT: los objetos
   del heap no se liberan".

## Priorities: a serious web stack that scales

Agreed on 2026-10-24 after reviewing the `comercio` demo: half of its code
exists to make up for things the language lacks. Work order:

1. ~~**Autoescape in `template`** and `template.escape`~~ (done, see
   CHANGELOG).
2. ~~**A `decimal` type**~~ (done, see CHANGELOG). What's left: "JSON: a
   decimal goes out as a double".
3. **Errors with fields** ("Errors are plain text").
4. **A router without boilerplate** ("What every web app rewrites on top of
   `router`").
5. **Interactive transactions** ("`db.transaction` no deja decidir...").
6. **Migrations** and **API tests from Orion**.
7. **`serve` at scale** (threads, SSE/WebSocket, sessions, JIT in handlers):
   goes together with the big performance items above.

## JSON: a decimal goes out as a double

`json.forge` (and every JSON response) writes a `decimal` as a JSON number
through `f64`. For money that is exact (`19.99` stays `19.99`), but beyond
about 15 significant digits the last ones are lost, and the scale is not kept
(`19.90` goes out as `19.9`). `serde_json` can only write exact numbers with
its `arbitrary_precision` feature, which changes number handling for the
whole crate graph. Path: write decimals with our own serializer in
`json.forge`, or an option to emit them as strings.

## Errors are plain text

The whole runtime propagates `Result<_, String>` and `handle err` receives a
string. To know what failed you have to search inside the message: the demo
does `str(err).contains("SQLSTATE 23514")` in three places. Rewording a
message silently breaks that code.

Path: an error value with fields (`err.message`, `err.kind`, `err.code`,
`err.detail`, `err.line`) that still prints as the message in `show` and
`str(err)`, so existing code keeps working. `db` fills `code` with the
SQLSTATE, `net` with the status, and Orion code raises with `error("...")`
or `error({ ... })`.

## The type checker knows builtins that don't exist

`typechecker::is_builtin` lists 35 global functions the runtime doesn't
have: `print`, `list`, `dict`, `items`, `remove`, `map`, `filter`,
`reduce`, `zip`, `enumerate`, `find`, `format`, `parse`, `sleep`,
`parse_int`, `parse_float`, `to_int`, `to_float`, `sign`, `clamp`, `hypot`,
`sin`, `cos`, `tan`, `exp`, `log`, `log2`, `log10`, `degrees`, `radians`,
`rand`, `randint`, `index_of`, `trim_start`, `trim_end`. Many exist as a
method (`s.index_of(x)`) or in `math`. `orion check` gives no warning and
the program fails when it runs ("Function 'zip' is not defined"). Path:
keep only real builtins in the list (a test that calls each one, like
`builtins_registry_sync` does for modules), or add the useful ones.

Also: `math.sqrt("x")` says `Expected a number, found Str("x")`, Rust's
debug text; it should say `math.sqrt(): expects a number, got str`.

## A nested dict write copies the inner dict

`s["k"]["n"] = v` now works (see CHANGELOG), but each write copies the whole
inner dict: in the interpreter the outer dict still holds it, and in the JIT
`rt_set_index` always copies. 600,000 writes into a two-key inner dict take
434 ms with `--jit`, against 83 ms for `d["n"] = v`; with a large inner dict
it is quadratic. Path: in the VM, one instruction that walks the path with
`Rc::make_mut` (no copy while nothing else holds the inner dict). In the JIT
the shared bit is not enough yet: copying a dict (copy on write, list `+`,
`sort`...) leaves its children pointed to from two places without marking
them, so writing in place would leak into the copy.

## `x[i] += v` can't be written

`+=` and the other compound operators only take a name: `s["k"] += 1` and
`p.x += 1` are a syntax error, "Expected an identifier in compound
assignment", reported on the next line instead of this one. Path: parse them
as `x[i] = x[i] + v` evaluating `x` and `i` once (the path assignment in
`codegen.rs` already does that).

## A global assigned inside a function: the engines disagree

```orion
cont = 0
fn sube() {
    cont = cont + 1
    return cont
}
show sube()   -- interpreter 1, JIT "Cannot add null + int"
show cont     -- 0
```

The interpreter reads the global and writes a new local; the JIT makes
`cont` a local from the start, so it reads null. The same goes for
`l[0] = v` on a global list inside a function: it works in the interpreter
and fails in the JIT ("SetIndex: unsupported type"), because the write-back
`StoreVar l` makes `l` local. A nested path (`l[0][1] = v`) writes back with
`WriteBackVar`, which does not make the name local: a global list changes,
and a global dict is an error in both engines. Found while testing nested
writes (2026-12-13). Decide the rule (Python's: a name assigned in a
function is local, so both should fail; or a write reaches the global) and
make both engines follow it, with a differential test.

## What every web app rewrites on top of `router`

All of `comercio/backend/base/http.orx` is code any API repeats: reading the
JSON body without crashing (`cuerpo`), typed fields and parameters with a
default (`campo`, `campo_entero`, `texto`, `entero`, `id_ruta`) and building
the JSON response (`json_resp`). Also:

- **No route groups with their own middleware.** `solo_admin` has to check
  `req["path"].starts_with("/api/admin")` by hand, because middlewares are
  global.
- **Handlers are passed as strings** (`router.get(r, "/x", "api_x")`). The
  function itself also works (`pasarela/main.orx` does it), but with a string
  a typo only fails when a request arrives. Document the function as the
  canonical form and warn at startup when a name doesn't exist.
- **`session` stores data in process memory**: with several instances behind
  a load balancer it doesn't work. It needs a shared backend (Postgres or
  Redis).

Path: `req.json()`, `req.param("id", int)`, `req.query("limit", 0)`,
`router.json(status, value)`, `router.group(r, "/api/admin", [middlewares])`.

## No schema migrations

Each demo creates its schema with a growing list of `CREATE ... IF NOT
EXISTS` and `ALTER ... ADD COLUMN IF NOT EXISTS`. There is no version: a
change that can't be written idempotently (renaming a column, moving data)
has nowhere to go. Path: `db.migrate(url, "migrations/")` with numbered
files, a version table and an advisory lock so several instances don't
migrate at once.

## An API can't be tested from Orion

The `comercio` concurrency test is bash with `curl` and `python`. It needs an
`orion test` that finds `test_*` functions, an `assert` that shows both
values, and a client that calls the router without opening a port.

## `serve`: fixed threads and handlers without the JIT

`serve_http` starts as many threads as CPUs (between 2 and 16) and each one
handles a request from start to finish. An SSE or WebSocket connection holds
a whole thread while it lasts: with 16 live clients the server stops
answering. And handlers run in the interpreter (`VM::new` per thread), about
30 times slower than the JIT. Path: a configurable thread count now; later,
long connections that don't hold a thread (async I/O) and compiling hot
handlers with the tiered JIT.

## Dependencias con avisos de seguridad (`cargo audit`, 2026-10-03)

Quedan 7 avisos tras actualizar las compatibles (ver CHANGELOG). Ninguno
alcanzable hoy, salvo `rsa`:

- **`rsa` 0.9** (media, Marvin): canal lateral de tiempo al descifrar o
  firmar. Sin versión corregida; avisado en el README y en `crypto2_mod.rs`.
  Afecta a `crypto2.rsa_decrypt` / `rsa_sign` en un servidor expuesto.
- **`lopdf` 0.31** (alta): desbordamiento de pila al **leer** un PDF muy
  anidado. Llega por `printpdf` 0.6, que solo lo usa para escribir; Orion lee
  con el `lopdf` 0.42 directo. Para quitarlo hay que pasar a `printpdf` 0.12,
  cuya API es otra: reescribir `pdf_layout.rs` (936 líneas). Encaja con la
  entrada "PDF: la fuente la tiene que elegir quien escribe el documento".
- **`quick-xml` 0.30 y 0.39**: solo en las dependencias de GUI de Linux
  (wayland, zbus) y en tiempo de compilación.
- **`rkyv` 0.7**: dependencia opcional de `rust_decimal` que no se compila.

Repasar `cargo audit` antes de cada release.

## JIT: los objetos del heap no se liberan

Los números ya no van al heap y la aritmética va en línea (ver CHANGELOG):
`bucle_int` pasó de 2,06 s y 1241 MB a 0,13 s y 12 MB. Queda:

- **Los strings, listas, dicts e instancias nunca se liberan.** Un bucle que
  construye strings o listas temporales sigue perdiendo memoria. (Dicts no
  longer copy on each write, see CHANGELOG, but the copies made when a dict
  is shared are still never freed.)

Plan (cada paso se mide con `bench/jit/run_jit.ps1` contra el binario
anterior en `orion-vm/target/base/`):

1. ~~Valores inmediatos~~ (hecho, 2026-10-03).
2. ~~Ruta rápida en línea~~ (hecho, 2026-10-04).
3. ~~Valores vivos entre bloques~~ (hecho, 2026-10-04; el ternario ya
   compila).
4. **Liberar objetos del heap** (strings, listas): conteo de referencias o un
   arena por llamada.

   **Decided (2026-12-03): a mark-and-sweep collector for the JIT/AOT heap,
   precise on the heap and conservative on the stack.** Refcounting would
   touch most of `compiler.rs` and slow the loops; an arena per call frees
   nothing in a script's top-level loop, the common case.
   - Baseline (v0.1.12, `bench/jit/mem_*.orx`, 1M temporaries): the
     interpreter stays at ~9 MB; the JIT grows to 103-242 MB (strings
     241.6 MB, lists 103.1, dicts 202.8, instances 241.4).
   - Objects and payloads are separate entries in the registry, each with its
     own mark: list `push`/`reverse`/`sort` return a new `OrionVal` sharing
     the same `Vec` (`runtime_oop.rs` `call_method_list`), and `rt_make_str`
     points at literal bytes that are not on the heap. A payload is freed only
     when no live object reaches it; anything unregistered is never freed.
   - Roots: the native stack from the JIT/AOT entry to the current frame and
     the callee-saved registers (scanned conservatively), the globals table
     (`rt_store_global`), `ARG_BUF`, the pending error and values held by
     the bridge. Collection pauses while task threads are alive.
   - First prototype (commit 2a55fe8): a registry of every allocation plus
     a per-collection address index. Memory fell to 21-26 MB, but the JIT was
     15-77 % slower and P1/P5 used *more* memory: the side tables grow with
     the live heap, and each dead object went back through `free()`.
   - **Redesign (2026-12-12): Orion's own allocator** (`jit/heap.rs`).
     64 KiB pages aligned to their size, each holding blocks of one kind
     (`OrionVal`, list `Vec`, dict, instance, task, string bytes) and one
     size; strings use 31 classes up to 4 KiB, longer ones get their own
     block. Each thread bumps through its own pages, with no lock. A block's
     page is its address with the low bits cleared, so the collector needs no
     index; each page header has a mark bitmap.
   - Safepoints: `heap::poll()` at the entry of the ~30 runtime functions
     compiled code calls that may allocate (arithmetic slow paths,
     `rt_make_str`, `rt_get_index`, `rt_call_builtin`...). Compiled code has
     no check of its own: one on each loop back edge cost 4-10 % in tight
     loops, because it changed the loop's register allocation. `poll()` must
     not be called once a runtime function holds values in its own buffers.
   - Steps, each measured against `target/base/orion.exe`:
     1. ~~Allocator alone, no freeing~~ (2026-12-12). Same output on P1-P8
        (both loads). JIT vs v0.1.12: `mem_*` 11-36 % faster and 7-25 %
        less memory (strings 242 -> 182 MB); P1-P8 2-16 % faster and up to
        13 % less memory; AOT P1-P8 the same; loops without allocation
        unchanged (within noise).
     2. ~~Mark~~ (2026-12-12): roots = the stack from `run_main` down plus
        the spilled callee-saved registers (conservative) and
        `runtime::for_each_root`; tracing by page kind. A word is a block if
        its 64 KiB page is set in a page bitmap built per collection, it is
        below the page's `top` and on a block start (index by a magic
        multiply, no division); objects go through an 8-entry prefetch
        queue. 12-17 ns per live block (from 25). Collects when the heap grew
        by as much as was live (8 MB at least): P1-P8 do 2-4 collections,
        0-7 % of their time; all still faster than v0.1.12 (noisy machine).
        Same output on P1-P8, and under `ORION_GC_STRESS=1` (20,127
        collections in P1 short). Marks are cleared after each collection
        until the sweep uses them.
     3. ~~Sweep~~ (2026-12-12): lazy, a page when its pool needs room. Dead
        blocks are dropped (list/dict/instance buffers go back to the system)
        and linked into a free list inside the page, no `free()`; a free block
        starts with a `FREE` word, so tracing skips it and no block is dropped
        twice. Pages with no live block serve any pool; dead large strings
        are freed at once. JIT vs v0.1.12: `mem_*` 104-242 MB -> 20-30 MB
        (the interpreter: 10 MB) and still faster; P6 88 -> 40 MB; P1-P8 the
        same or faster except within noise. Same output on P1-P8 (both
        loads) and, under `ORION_GC_STRESS=1`, on the 64 `.orx` of tests,
        demo and bench/jit (differences only from randomness, clocks,
        network, AI answers, and `lista` with 1M items timing out).
        Empty pages go back to the system (2026-12-12): at each collection,
        the pages empty for a whole cycle past a 16-page reserve are
        decommitted (`VirtualFree` on Windows, chunks from `VirtualAlloc`;
        `madvise(MADV_DONTNEED)` elsewhere, chunks still from the Rust
        allocator so LeakSanitizer sees the buffers inside). `Chunk.released`
        keeps the collector off them; a page is recommitted when reused. A
        program that keeps 23 MB live and then only makes temporaries gave
        334 pages (21 MB) back. Peak memory is unchanged by this; long-running
        processes (servers) are what gain.
     4. ~~CI~~ (2026-12-12): CI runs on develop and runs `tests/jit_gc.rs`
        (ASan does not: JIT code is not instrumented). Review fixes: a large string between chunks was freed while
        live; container buffers count toward collection; the page bitmap
        falls back to a chunk search past 512 KiB; leftover unswept pages
        are swept at each collection; tasks block collection only while
        running (and publish their pages' `top` when done); acts no longer
        block it. `tests/jit_gc.rs` runs each case in the interpreter, the
        JIT and the JIT under `ORION_GC_STRESS=1`, and one `--build`
        executable under stress. Second review: a blocked collection keeps
        its request; dict keys and growth by `push`, `d[k] = v` and new
        fields count; failed reads are safepoints; finished tasks hand their
        pages to the main thread, and workers reuse released pages (3000
        awaited tasks: 2087 -> 28 MB, 9.6 -> 6.6 s).
     5. ~~Collect while tasks run~~ (2026-12-12): a collection stops every
        thread of compiled code at its next safepoint; a thread in `await`,
        `task.sleep` or `timewarp.wait` counts as stopped. Each thread sweeps
        its own pages when it resumes. Four tasks making 1.6M temporary
        strings: 1144 -> 49 MB. Known: a task in a loop that allocates
        nothing never reaches a safepoint, so collections are put off
        (after 5 ms) until it allocates or ends; other waits (sockets,
        channels, files) count as running the same way.
     6. Later: precise roots from Cranelift stack maps; generations.

Afecta a `jit/compiler.rs`, `jit/runtime.rs`, `jit/runtime_oop.rs`,
`jit/bridge.rs` y al backend AOT (`--build`), que comparte el generador.

## AOT: `--build` is only ahead-of-time when the JIT can compile everything

`--build` has two paths. If the whole program is JIT-eligible,
`jit/aot_backend.rs` emits the native code into the object file (real AOT).
If a single instruction is not (`jit::first_unsupported` says which), it
embeds the bytecode as JSON and, at start-up, `orion_rt_exec` (`lib.rs`)
deserializes it and JIT-compiles it: a packaged JIT that pays parsing plus a
full compile on every run. The thesis compares interpreter, JIT and AOT, so
its programs must take the first path.

Coverage survey (2026-11-07, `--jit` over the repo's tests, benches and
demos without network or GUI): 15 of 35 compiled natively. After fixing list
`+` list, `x.field = v`, bitwise operators, `assert*`, decimals in
`min`/`max`/`sort`, `list.sum()` and submodules (see CHANGELOG): 32 of 35
(the `demo/` scripts run from the repo root). The other three:
`reporte_cli` (see "`exit()` does not exist"), and dynamic calls through a
variable, which the JIT does not compile yet: `s = "greet"` then `s(2)` in
`spec_examples`, and `x |> f` (emitted as `__call__`) in `test_sintaxis_nueva`. Still pending:

- ~~Confirm the native path end to end~~ (done, 2026-11-07): `hola.orx` and
  `bench/jit/fib.orx` build with `Code: native (Cranelift)`. Median of 10
  runs, wall time: `hola` 83 ms interpreter, 83 ms JIT, 12.5 ms AOT; `fib`
  2050 / 97 / 25 ms. JIT and AOT compute at the same speed; the gap was
  start-up, ~68 ms of it the unload of `opengl32.dll` at exit, now
  delay-loaded (see CHANGELOG): `hola` is 22 ms interpreter, 25 ms JIT.
- **Unsupported instructions**: `CallSuper`, `AiAsk`/`AiLearn`/`AiSense`,
  `ServeHTTP`, `Breakpoint`. Only `CallSuper` matters for backend scripts.
- **Builtins outside the JIT list** (`bridge::is_jit_builtin`) still force the
  fallback; check new ones with the survey.
- **Memory**: needs "JIT: los objetos del heap no se liberan" (above) so the
  three modes compare fairly.

## `>` and `>=` say yes when one side is NaN

`n = float("nan")`: `n > 1.0`, `1.0 > n`, `n >= 1.0` and `1.0 >= n` all give
`yes`; IEEE says every ordering with NaN is false (`<=` already gives `no`).
Both engines agree, so the differential fuzzer can't see it. The VM builds
`>` as `!(a < b) && !(a == b)` and `>=` as `!(a < b)` (`vm.rs`, `Gt`/`GtEq`),
and the JIT was aligned to match, including its inline float path.

Path: `a > b` as `b < a` and `a >= b` as `b < a || a == b` in the VM, the
same in `numeric_cmp` and the inline path of the JIT; keep the error text of
mixed-type comparisons (`Cannot compare str < int`) as it is today. Measure
`bench/jit` before and after, since comparisons are on the hot path.

## The differential fuzzer: what it covers

`tests/differential_fuzz.rs` (2026-11-07): ints, floats, strings, bools,
decimals, bitwise operators, lists, dicts (`d.k = v`, copies by value),
instances, and error messages inside `attempt`. It fails if the JIT falls
back to the interpreter. 2000 programs: no divergence, 71% ran to the end.
Not covered yet: closures and dynamic calls (the JIT doesn't compile them),
string methods, module calls, errors raised inside functions, NaN and
infinities. A bug both engines share is invisible to it: nested collections
are covered by `tests/nested_assign.rs` (2026-12-13), which checks reads,
writes and copies through paths against a model of Orion's semantics.

## A method that calls another method of `me` loses or misses field writes

```orion
shape C {
    x
    act poner(n) { x = n }
    act via_metodo(n) { me.poner(n)  return x }
}
c = C(1)
show c.via_metodo(7)   -- 1 in both engines; should be 7
show c.x               -- interpreter 1 (the write is lost), JIT 7
```

Both engines copy the fields of `me` into locals when an act starts. The
interpreter writes its copy back when the outer act returns, overwriting what
the inner act stored; the JIT keeps reading its stale copy. Found while
checking the PR #10 review. Path: one source of truth for fields (read and
write the instance, or reload the copies after every call on `me`), the same
in both engines, with a differential test; measure acts in `bench/jit`.

## PDF: thousands separators go through `f64`

`pdf_layout.rs` rounds a decimal exactly but then formats it from an `f64`
(`con_separadores`), so amounts with more than ~15 significant digits lose
their last digits in money and number columns. Path: group the digits of the
decimal's own text, like `format_number` in `formato_mod.rs`.

## `exit()` does not exist as a global function

`demo/reporte_cli.orx` calls `exit(1)`, but Orion only has `process.exit`, so
both engines fail with "Function 'exit' is not defined" when that branch
runs. Decide whether a global `exit(code)` belongs in the language (most
scripting languages have one) or fix the demo to use `process.exit`.

## JIT: los builtins menos usados copian la lista y crean una VM

`rt_call_builtin` (`jit/bridge.rs`) convierte todos los argumentos a `Value`,
crea un `VM::new` por llamada y, si el builtin muta la lista, la vuelve a
convertir entera reservando valores nuevos. `len`, `push`, `pop`, `first` y
`last` ya van directos (`builtin_directo`); el resto (`sort`, `reverse`,
`contains`, `slice`, `join`, `sum`...) sigue costando O(n) por llamada y
dejando memoria sin liberar. Camino: llevarlos a `builtin_directo` según
aparezcan en bucles calientes, y no crear una VM por llamada.

## Un canal no se entera de que su productor murió

El error de una tarea `spawn` ya se escribe en stderr (ver CHANGELOG), pero
si el productor falla antes de `chan.cerrar`, el consumidor sigue esperando
en `chan.recibir` para siempre: el programa queda colgado, ahora al menos
con el error a la vista. Camino: que un canal cuyo productor muere se cierre
con ese error y `chan.recibir` lo lance.

## Los mensajes de error mezclan español e inglés

El SPEC fija el inglés como idioma canónico, pero el runtime dice
"División por cero" y "Desbordamiento aritmético en suma de enteros" junto a
"Index 5 out of range" y "Modulo by zero" (`value.rs`, `vm.rs`, y sus copias
en `jit/runtime.rs`, que repiten el texto para que los dos motores coincidan).
Se nota en la documentación, que es en inglés: un `show e` en un `handle`
imprime el mensaje tal cual. Encontrado el 2026-10-04 al escribir Learn
Orion. Camino: pasar todos a inglés en un solo cambio (intérprete y JIT a la
vez, con los tests diferenciales que comparan los mensajes) y anotarlo en el
CHANGELOG, porque quien compare el texto de un error lo notará.

## `append(lista, x)` no se puede escribir

`append` es palabra reservada (`append "ruta" with texto`), así que el
builtin `append(xs, v)` da error de sintaxis aunque la VM y el JIT lo
implementan. Solo funciona `xs.append(v)`. O se quita el builtin, o el parser
acepta `append(` como llamada.

## El intérprete va unas 30 veces por detrás del JIT

`orion archivo.orx` usa el intérprete: un bucle de 10 millones de sumas tarda
unos 3,5 s (unos 27 ns por instrucción) frente a 0,08 s con `--jit`. Ya hecho
(ver CHANGELOG): cuerpos `Arc`, despacho por referencia, lotes de
instrucciones calientes y FxHash para las variables.

Pasar de SipHash a FxHash solo dio un 10-20 %, así que buscar la variable no
es lo que más cuesta. Sospechosos, sin medir todavía:

- **`Value` ocupa 72 bytes** (medido): `Dict` guarda el `IndexMap` dentro, sin
  `Box`. Cada `push`, `pop` y `LoadVar` mueve 72 bytes aunque sea un entero.
  Con `Dict(Box<IndexMap>)` bajaría a unos 32. Son 419 sitios que tocan
  `Value::Dict(`.
- Cada operación devuelve `Result<Value, String>`, también de 72+ bytes.
- `LoadVar` clona el valor; el bucle de `step` vuelve a pedir el frame, la
  línea y el código en cada instrucción.

Antes del siguiente cambio grande, perfilar (por ejemplo con `samply`) para
saber cuál de estos pesa. A más largo plazo: locales por índice, o un JIT por
niveles que compile solo las funciones calientes.

## `db.transaction` no deja decidir dentro de la transacción

Recibe una **lista fija** de sentencias y las ejecuta todas: no hay forma de
leer un valor a mitad y ramificar en Orion. Un checkout del tipo "mira el
stock, y si no alcanza aborta" no se puede escribir tal cual.

En la demo `comercio` se resolvió apoyándose en un `CHECK (stock >= 0)` que
aborta la sentencia, lo cual además es mejor diseño. Pero no todo caso se deja
expresar en SQL puro: por ejemplo, cobrar a una pasarela externa entre dos
escrituras.

It doesn't return what the statements produce either: after checkout,
`comercio` queries "the user's latest order" again instead of using the
`RETURNING id`, and with two simultaneous checkouts by the same user it can
return the other one. For the same reason `pagos.aplicar` and
`admin.cancelar` are huge CTEs.

Camino razonable: una transacción interactiva con `db.begin(url)` que devuelva
un handle y permita `query`/`exec`/`commit`/`rollback` sobre esa misma
conexión, dejando la lista de sentencias como atajo para el caso sencillo.

## En macOS el navegador sobrevive a un `kill`

`browser` ata el navegador a la vida del proceso con un *job object* en
Windows y `PR_SET_PDEATHSIG` en Linux. macOS no tiene equivalente directo, así
que ahí un proceso muerto de golpe sigue dejando el navegador vivo, que es
justo lo que esta función existe para evitar.

Camino posible: un hilo que vigile al padre por `kqueue` (`NOTE_EXIT`) y mate
al navegador, o que el proceso hijo compruebe periódicamente si su padre
cambió de PID.

## PDF: la fuente la tiene que elegir quien escribe el documento

Todo lo que genera `pdf` (report, build, create, template, stamp, watermark)
usa **Helvetica, fija en el código**. Es una de las 14 fuentes base de PDF, y
por eso no hace falta incrustar nada, pero tiene dos consecuencias:

- El documento no puede llevar la tipografía de una marca ni de un cliente.
  Una factura o un informe corporativo salen siempre con la misma letra.
- Helvetica base solo cubre Latin-1 (WinAnsi). Chino, árabe, cirílico,
  griego o un simple "≥" no se pueden escribir: salen como "?".

Lo que hace falta: que el developer elija la fuente por opciones, por
documento y por bloque. Por ejemplo `{ "font": "fuentes/Inter.ttf" }` para
una TTF/OTF propia, que se incrusta subconjuntada (solo los glifos usados,
para que el archivo no pese la fuente entera), o el nombre de una de las 14
base (`"Times-Roman"`, `"Courier"`). Con variantes para negrita y cursiva
(`font_bold`, `font_italic`) y un valor por defecto que siga siendo Helvetica.

Hay que tocar dos cosas que hoy dependen de la fuente fija:

- **La medición del texto.** `pdf_layout.rs` mide con las tablas AFM de
  Helvetica (`HELV`, `HELV_BOLD`). Con una fuente propia hay que medir con sus
  anchos reales (tabla `hmtx` de la TTF), o las columnas, la alineación a la
  derecha y los recortes con "…" saldrán mal.
- **La codificación.** Hoy el texto va en WinAnsi. Una TTF incrustada necesita
  una fuente Type0 con codificación Identity-H y un mapa ToUnicode, para que
  se pueda escribir cualquier carácter y para que copiar el texto del PDF
  siga funcionando.

`printpdf` 0.6 ya sabe incrustar TTF (`add_external_font`); el subconjuntado
está detrás de su feature `font_subsetting`.

## PDF: lo que todavía no se puede hacer con un PDF existente

Hoy se puede unir, quitar, reordenar, rotar y extraer páginas, estampar
texto e imágenes encima, poner marca de agua, cambiar metadatos y extraer el
texto. Falta, por orden de utilidad:

1. **Formularios (AcroForm).** Leer los campos de un PDF y rellenarlos:
   solicitudes, contratos, impresos oficiales. Es lo más pedido en la
   práctica.
2. **Fuentes propias** (ver la entrada anterior).
3. **Dividir en varios archivos y recortar páginas** (`split`, CropBox).
   `paginate` solo saca un rango a un archivo.
4. **Cifrado:** proteger con contraseña y abrir un PDF protegido.
5. **Enlaces, marcadores (índice) y anotaciones.**
6. **Comprimir las imágenes** de un PDF que pesa demasiado.
7. **Firma digital** con certificado. Una imagen de firma se puede estampar
   ya, pero no tiene validez legal.
8. **Cambiar o borrar texto que ya está en el PDF.** Lo más difícil: un PDF no
   guarda párrafos, sino trozos de texto colocados en coordenadas, a menudo
   con fuentes recortadas a los glifos que usaban. Aunque se haga, será
   limitado; para corregir un documento suele ser mejor regenerarlo.

## Principio: el diseño lo decide el developer, Orion lo aplica

Todo módulo que genere algo visible (PDF, Excel, correo, gráficos,
imágenes) tiene que dejar que el developer elija **colores, fuentes, tamaños,
márgenes, bordes, espaciados y textos fijos**, y Orion tiene que aplicarlos
tal cual. Un valor por defecto está bien para que lo sencillo salga en una
línea; un valor que no se pueda cambiar, no. Si algo se ve de una forma, tiene
que haber una opción para que se vea de otra.

Hoy no se cumple del todo. Valores fijos en el código:

- **pdf** (`pdf_layout.rs`, `pdf_edit.rs`): la fuente (Helvetica, ver más
  abajo); el color y el tamaño del pie, del encabezado y del número de página
  (gris 0.45, 7.5 pt); el color y el grosor de las rayas de la tabla (gris
  0.35) y de los bordes; el tamaño y el color del subtítulo de `report` (9.5
  pt, gris 0.4); los tamaños por defecto de título (18 / 16) y encabezado
  (13), que se pueden cambiar por bloque pero no para todo el documento; el
  interlineado de `fields`; y el relleno interior de las celdas.
- **excel** (`excel_mod.rs`): la cabecera de `write` y `write_multi` (azul
  0x2D5F8A con texto blanco, sin opción); el ancho de columna de 18; el color
  de las filas alternas (0xF2F7FC) y de la fila de totales (0xE0E0E0); el
  tamaño del título (14 pt); la palabra **"TOTAL"**, fija y en español, en la
  fila de totales; y la línea de meta de los gráficos (rojo 0xE74C3C). Las
  paletas de gráficos (`"orion"`, `"ocean"`…) sí se pueden elegir, y también
  una lista de colores propia.
- **Textos fijos en un idioma**: "Página {page} de {pages}" en PDF (se puede
  cambiar con `page_format`) y "TOTAL" en Excel (no se puede). Todo texto que
  Orion pinte por su cuenta tiene que poder cambiarse, porque el documento
  puede ir en cualquier idioma.

Además de exponer cada valor, conviene un **tema**: un dict con los colores,
fuentes y tamaños de la marca, que se define una vez y se pasa a cualquier
documento (`{ "theme": marca }`) en vez de repetir las mismas diez opciones
en cada llamada.

## Documentos con diseño: un vocabulario de estilo común

Cada módulo que genera archivos describe el diseño a su manera. En `excel`
los colores de cabecera van en español dentro de `cabecera`
(`{ "fondo": …, "texto": … }`); en `pdf`, como `header_bg` y
`header_color`. Quien aprende uno no sabe usar el otro, y una misma tabla no
se puede mandar a Excel y a PDF con la misma configuración.

Lo que hace falta: los mismos nombres y valores en `pdf`, `excel` y lo que
venga: `font`, `size`, `bold`, `italic`, `color`, `background`, `align`,
`border`, `format` (`"money"`, `"percent:1"`…), y `columns` con la misma
forma. Una tabla con su `columns` debería ir a Excel o a PDF sin tocarla.
Los nombres en español siguen como alias, igual que en el resto del lenguaje.

La fuente elegida por el developer (entrada anterior) forma parte de esto:
vale para PDF y para Excel.

## Excel: los estilos solo llegan a una hoja

`excel.write_styled` tiene casi todo (colores, formato numérico, formato
condicional, totales, gráficos…), pero escribe **una sola hoja**.
`excel.write_multi` escribe varias, pero **sin ningún estilo**: ni formato de
moneda. Un informe real tiene varias hojas (resumen, detalle por día, por
producto…), y hoy tiene que elegir entre estructura y formato. Es lo que le
pasa al informe de ventas de la demo `comercio`.

Camino razonable: que `write_multi` acepte, por hoja, la misma configuración
que `write_styled`.

## HTML y CSS en el backend: plantillas, PDF y correo

En Java es habitual diseñar un PDF o un correo con HTML y CSS (Thymeleaf o
FreeMarker para la plantilla, OpenHTMLtoPDF o Flying Saucer para el PDF,
JavaMail para el envío). Orion tiene las tres piezas; las plantillas (con
autoescape, `extends` e `include`) y el correo (`mail.send`, v0.1.8) ya
están; falta:

- **HTML a PDF.** Existe `browser.pdf`, que usa la impresión de Chrome, pero
  hace falta abrir un navegador, escribir el HTML a un archivo y navegar a
  él: no hay un `pdf.from_html(html, ruta, opts)` de un paso. Y exige Chrome
  instalado en el servidor, que en una imagen Docker mínima no está.
- **Correo (`mail`).** Resuelto en `mail.send(opciones)`: varios
  destinatarios, CC y CCO, adjuntos, texto y HTML alternativos y cualquier
  SMTP. Falta solo **imágenes incrustadas** (`cid:`, el logo dentro del
  cuerpo), que hoy obligan a enlazar la imagen desde fuera.

Lo que hace falta, por orden:

1. Imágenes incrustadas en `mail.send` (`inline: [{ruta, cid}]`).
2. `pdf.from_html(html, ruta, opts)`: de HTML a PDF en un paso. Primero sobre
   Chrome, que ya está. Un motor de HTML/CSS propio en Rust, sin navegador,
   es mucho más trabajo, y solo compensa si pesa no poder instalar Chrome en
   el servidor.

## Los errores salen con colores ANSI aunque no haya terminal

El intérprete pinta sus errores con secuencias de color (`[31;1m…`)
siempre, también cuando stderr va a un archivo, a una tubería o a otro
programa. No mira si la salida es una terminal ni respeta `NO_COLOR`.

Quien lee la salida desde otro programa recibe texto con basura: el
playground de la documentación (`Orion-Documentation/playground-api`) tiene
que avisar en su README de que `stderr` "llega con secuencias de color ANSI"
y cada cliente web tiene que limpiarlas. En los logs de un contenedor pasa lo
mismo.

Lo que hace falta: color solo si stderr es una terminal
(`std::io::IsTerminal`, que `banner.rs` ya usa para stdout), y nunca si
`NO_COLOR` está definida (la convención de no-color.org). Opcionalmente,
`ORION_COLOR=always` para forzarlo.

## `serve` lee el cuerpo entero de la petición a memoria

Antes de llamar al handler, `serve` hace `read_to_end` del cuerpo y además
una copia como texto (`from_utf8_lossy`), y si es multipart otra más al
volcar cada archivo a un temporal. Una subida de 80 MB cuesta así varias
veces su tamaño en RAM antes de que el código del developer la vea.

`db.copy_file` carga CSV enormes en streaming con RAM constante, pero si el
CSV llega por HTTP esa ventaja se pierde en la puerta. En la demo `comercio`
la importación por el panel se limita a 50 MB por esto, y lo grande va por la
línea de órdenes.

Camino razonable: para multipart, escribir cada parte al temporal según va
llegando, y no construir `body` como texto cuando el cuerpo es binario.

## Dos módulos con el mismo nombre de archivo se pisan

Las funciones de un módulo se registran como `<nombre de archivo>__<fn>`.
`use "a/util"` y `use "b/util"` producen los mismos nombres (`util__x`), y el
segundo pisa al primero sin avisar. Pasa igual con los módulos que importa
otro módulo. El prefijo debería salir de la ruta completa, no solo del
nombre del archivo.

## `db.transaction` mete el SQL entero en el mensaje de error

Cuando una sentencia falla, el error incluye el texto completo del SQL. Con
sentencias largas el mensaje se hace ilegible, y en un log puede acabar
información que no debería. El mensaje de Postgres ya dice qué falló; del SQL
bastaría con la posición en la lista (`sentencia 3 de 5`).

## Tres formas documentadas de ejecutar un archivo

`orion archivo.orx`, `orion run archivo.orx` y `orion --run archivo.orx`
funcionan las tres, y cada documento usa una distinta: el README de
`examples/orion-tasks-api` usa la primera, `tests/browser_e2e.rs` la segunda y
la ayuda del CLI la tercera.

No es un fallo, pero quien llega nuevo no sabe cuál es la buena. Conviene
elegir una como canónica en el README y la ayuda, y dejar las otras como
aliases sin documentar.

## Los ejemplos están en español y el lenguaje en inglés

El README dice que Orion se escribe en inglés y que los nombres en español son
aliases obsoletos, pero `examples/orion-tasks-api` está escrito y comentado en
español. Para un repositorio público conviene decidir una cosa u otra.
