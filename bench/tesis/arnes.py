"""Measurement harness of the thesis (phases 5 to 8 of the plan).

  python arnes.py construir                  AOT executables, build time and size (phase 5)
  python arnes.py calibrar [--veces 10]      programs of known behaviour (phase 5)
  python arnes.py piloto [--veces 10]        CV and required repetitions per config (phase 6)
  python arnes.py repeticiones [--precision 5]  re-size the experiment from resultados/piloto.csv
  python arnes.py experimento [--rondas 30]  the experiment (phase 7)
  python arnes.py replica [--rondas 10]      stability replica on another day (phase 8)

Each run is a new process measured by medir.py. Rows follow Tabla 5 of the plan.
`experimento` and `replica` resume a CSV that was cut halfway (same seed, same order).
"""
import argparse
import csv
import json
import math
import platform
import random
import statistics
import subprocess
import sys
import time
from datetime import datetime
from pathlib import Path

from medir import medir

AQUI = Path(__file__).resolve().parent
REPO = AQUI.parent.parent
ORION = REPO / "orion-vm" / "target" / "release" / "orion.exe"
PROGRAMAS = AQUI / "programas"
CALIBRACION = AQUI / "calibracion"
BIN = AQUI / "bin"
DATOS = AQUI / "datos"
RESULTADOS = AQUI / "resultados"

MODOS = ("interpretado", "jit", "aot")
TAMANOS = ("corta", "larga")
CAMPOS = ["id", "ronda", "orden", "programa", "tamaño", "modo", "fecha_hora",
          "t_ejecucion_ms", "t_arranque_ms", "memoria_max_mb", "cpu_ms",
          "codigo_salida", "hash_salida", "nativo", "version_orion"]
INDICADORES = ("t_ejecucion_ms", "t_arranque_ms", "memoria_max_mb", "cpu_ms")
MINIMO = 30  # repetitions per configuration (plan 5.2.2)
PRECISION = 5.0  # r, % of the mean; 2 % needed >30,000 runs on the test laptop (pilot 3)
INDICADOR_N = "t_ejecucion_ms"  # sizes n; the other indicators ride on the same runs


def clave(pid, tam, modo):
    return f"{pid}|{tam}|{modo}"


def programas(carpeta):
    """{"P1": path, ...} or {"C0": path, ...}, by file name order."""
    return {f.stem.split("_")[0].upper(): f for f in sorted(carpeta.glob("*.orx"))}


def version_orion():
    """Commit of the runtime, with -dirty if orion-vm has uncommitted changes."""
    git = lambda *a: subprocess.run(["git", *a], cwd=REPO, capture_output=True, text=True).stdout.strip()
    sucio = git("status", "--porcelain", "orion-vm")
    return git("rev-parse", "--short", "HEAD") + ("-dirty" if sucio else "")


def exe_aot(pid):
    return BIN / f"{pid.lower()}.exe"


def comando(ruta, pid, modo):
    if modo == "interpretado":
        return [str(ORION), str(ruta)]
    if modo == "jit":
        return [str(ORION), "--jit", str(ruta)]
    return [str(exe_aot(pid))]


def nativo(modo, r, builds):
    """Did JIT/AOT run native code (phase 4)? Empty for the interpreter."""
    if modo == "jit":
        return "si" if "Cranelift nativo" in r["stderr"] else "no"
    if modo == "aot":
        return builds.get(r["pid"], "?")
    return ""


def leer_builds():
    ruta = RESULTADOS / "builds.csv"
    if not ruta.exists():
        sys.exit("Falta resultados/builds.csv: corre primero `python arnes.py construir`.")
    with open(ruta, encoding="utf-8") as f:
        return {fila["programa"]: fila["nativo"] for fila in csv.DictReader(f)}


def ejecutar(ruta, pid, tam, modo, builds, datos=None):
    r = medir(comando(ruta, pid, modo), datos or DATOS / tam)
    r["pid"] = pid
    r["nativo"] = nativo(modo, r, builds)
    return r


#     Phase 5: build

def construir(_a):
    RESULTADOS.mkdir(exist_ok=True)
    BIN.mkdir(exist_ok=True)
    filas = []
    for carpeta in (PROGRAMAS, CALIBRACION):
        for pid, ruta in programas(carpeta).items():
            t0 = time.perf_counter()
            b = subprocess.run([str(ORION), "--build", str(ruta), "-o", str(exe_aot(pid))],
                               capture_output=True, text=True, encoding="utf-8", errors="replace")
            segundos = time.perf_counter() - t0
            es_nativo = "si" if "native (Cranelift)" in b.stdout + b.stderr else "no"
            mb = exe_aot(pid).stat().st_size / 2**20 if exe_aot(pid).exists() else 0
            filas.append({"programa": pid, "codigo_salida": b.returncode, "segundos": round(segundos, 2),
                          "tamano_mb": round(mb, 2), "nativo": es_nativo})
            print(f"{pid}: exit={b.returncode} {segundos:6.1f} s {mb:6.1f} MB nativo={es_nativo}", flush=True)
    with open(RESULTADOS / "builds.csv", "w", newline="", encoding="utf-8") as f:
        w = csv.DictWriter(f, fieldnames=list(filas[0]))
        w.writeheader()
        w.writerows(filas)
    print("La primera compilación incluye la del runtime; las siguientes miden solo el programa.")


#     Phase 5: calibration

def calibrar(a):
    builds = leer_builds()
    datos = CALIBRACION
    filas = []
    for pid, ruta in programas(CALIBRACION).items():
        for modo in MODOS:
            ejecutar(ruta, pid, "", modo, builds, datos)  # warm-up
            for _ in range(a.veces):
                r = ejecutar(ruta, pid, "", modo, builds, datos)
                filas.append({"programa": pid, "modo": modo, **{k: r[k] for k in INDICADORES},
                              "codigo_salida": r["codigo_salida"], "nativo": r["nativo"]})
    escribir(RESULTADOS / "calibracion.csv", filas)

    def mediana(pid, modo, k):
        return statistics.median(f[k] for f in filas if f["programa"] == pid and f["modo"] == modo)

    print("\nprograma modo          ejec_ms  arranque_ms  memoria_mb   cpu_ms")
    for pid in programas(CALIBRACION):
        for modo in MODOS:
            print(f"{pid:8} {modo:12} {mediana(pid, modo, 't_ejecucion_ms'):8.1f} "
                  f"{mediana(pid, modo, 't_arranque_ms'):11.1f} {mediana(pid, modo, 'memoria_max_mb'):11.1f} "
                  f"{mediana(pid, modo, 'cpu_ms'):8.1f}")
    print("\nControles (medianas):")
    for modo in MODOS:
        base = mediana("C0", modo, "memoria_max_mb")
        d1 = mediana("C1", modo, "memoria_max_mb") - base
        d2 = mediana("C2", modo, "memoria_max_mb") - base
        cpu, ejec = mediana("C3", modo, "cpu_ms"), mediana("C3", modo, "t_ejecucion_ms")
        print(f"  {modo:12} memoria +{d1:6.1f} MB (esperado ~95,4) +{d2:6.1f} MB (esperado ~190,7) | "
              f"C3 cpu/ejecución = {cpu / ejec:5.2f}")


#     Phase 6: pilot

def piloto(a):
    builds = leer_builds()
    configs = [(pid, ruta, tam, modo) for pid, ruta in programas(PROGRAMAS).items()
               for tam in TAMANOS for modo in MODOS]
    azar = random.Random(a.semilla)
    filas = []
    for pid, ruta, tam, modo in configs:  # warm-up, as in phase 7
        ejecutar(ruta, pid, tam, modo, builds)
    for vez in range(a.veces):
        azar.shuffle(configs)
        for pid, ruta, tam, modo in configs:
            r = ejecutar(ruta, pid, tam, modo, builds)
            filas.append({"vez": vez + 1, "programa": pid, "tamaño": tam, "modo": modo,
                          **{k: r[k] for k in INDICADORES}, "codigo_salida": r["codigo_salida"],
                          "hash_salida": r["hash_salida"], "nativo": r["nativo"]})
        print(f"vez {vez + 1}/{a.veces}", flush=True)
        # Same pauses as the experiment, or the pilot sizes it in other conditions.
        if a.pausa and vez + 1 < a.veces:
            time.sleep(a.pausa)
    deriva(filas)
    escribir(RESULTADOS / "piloto.csv", filas)
    dimensionar(filas, a.precision)


def repeticiones_desde_csv(a):
    """Re-sizes the experiment from an existing piloto.csv without measuring again."""
    with open(RESULTADOS / "piloto.csv", encoding="utf-8") as f:
        filas = [{k: (float(v) if k in INDICADORES and v != "" else None if v == "" else v)
                  for k, v in fila.items()} for fila in csv.DictReader(f)]
    for fila in filas:
        fila["vez"] = int(fila["vez"])
    deriva(filas)
    dimensionar(filas, a.precision)


def dimensionar(filas, precision):
    """n per config for a relative precision of `precision` % of the mean at 95 % (plan 5.2.2)."""
    # n comes from t_ejecucion_ms only, the main variable; the rest are shown for reference.
    print("\nprograma tamaño modo         indicador          media      CV%   n_requerido")
    maximo = 0
    repeticiones = {}
    for pid in programas(PROGRAMAS):
        for tam in TAMANOS:
            for modo in MODOS:
                grupo = [f for f in filas if (f["programa"], f["tamaño"], f["modo"]) == (pid, tam, modo)]
                n_config = MINIMO
                for k in INDICADORES:
                    xs = [f[k] for f in grupo if f[k] is not None]
                    media, s = statistics.mean(xs), statistics.stdev(xs)
                    n = math.ceil((100 * 1.96 * s / (precision * media)) ** 2) if media else 0
                    if k == INDICADOR_N:
                        maximo = max(maximo, n)
                        n_config = max(n_config, n)
                        marca = "  <- más de 30" if n > 30 else ""
                    else:
                        n, marca = "-", ""
                    print(f"{pid:8} {tam:6} {modo:12} {k:16} {media:9.1f} {100 * s / media:7.1f} {n:>8}{marca}")
                repeticiones[clave(pid, tam, modo)] = n_config
    print(f"\nn requerido máximo ({INDICADOR_N}): {maximo} con r = {precision:g} % (el plan usa 30 o este valor si es mayor)")
    (RESULTADOS / "repeticiones.json").write_text(json.dumps(repeticiones, indent=1), encoding="utf-8")
    total = sum(repeticiones.values())
    print(f"Repeticiones por configuración en resultados/repeticiones.json: {total} ejecuciones en total")
    segundos = sum(n * statistics.median(f["t_ejecucion_ms"] for f in filas if clave(f["programa"], f["tamaño"], f["modo"]) == c)
                   for c, n in repeticiones.items()) / 1000
    print(f"Tiempo de ejecución estimado del experimento: {segundos / 3600:.1f} h (sin pausas ni lanzamiento)")
    print("Criterio de duración (mediana del interpretado): corta < 100 ms, larga > 1000 ms")
    for pid in programas(PROGRAMAS):
        for tam, limite, ok in (("corta", 100, lambda x: x < 100), ("larga", 1000, lambda x: x > 1000)):
            m = statistics.median(f["t_ejecucion_ms"] for f in filas
                                  if (f["programa"], f["tamaño"], f["modo"]) == (pid, tam, "interpretado"))
            print(f"  {pid} {tam}: {m:8.1f} ms {'OK' if ok(m) else 'NO CUMPLE'}")
    hashes = {}
    for f in filas:
        hashes.setdefault((f["programa"], f["tamaño"]), set()).add(f["hash_salida"])
    distintos = [k for k, v in hashes.items() if len(v) > 1]
    print(f"Salidas distintas entre ejecuciones o modos: {distintos or 'ninguna'}")


#     Phases 7 and 8: experiment

def experimento(a):
    builds = leer_builds()
    RESULTADOS.mkdir(exist_ok=True)
    salida = RESULTADOS / f"{a.nombre}.csv"
    version = version_orion()
    base = [(pid, tam, modo) for pid in programas(PROGRAMAS) for tam in TAMANOS for modo in MODOS]
    rutas = programas(PROGRAMAS)

    hechas = set()
    referencia = {}
    if salida.exists():
        with open(salida, encoding="utf-8") as f:
            previas = list(csv.DictReader(f))
        if previas and previas[0]["version_orion"] != version:
            sys.exit(f"{salida.name} es de la versión {previas[0]['version_orion']} y el runtime es {version}.")
        hechas = {(int(p["ronda"]), int(p["orden"])) for p in previas}
        for p in previas:
            referencia.setdefault((p["programa"], p["tamaño"]), p["hash_salida"])
        print(f"Continuando {salida.name}: {len(hechas)} ejecuciones ya registradas.")
    else:
        meta = {"semilla": a.semilla, "rondas": a.rondas, "version_orion": version,
                "inicio": datetime.now().isoformat(timespec="seconds"),
                "python": platform.python_version(), "sistema": platform.platform(),
                "procesador": platform.processor()}
        (RESULTADOS / f"{a.nombre}_meta.json").write_text(json.dumps(meta, indent=2, ensure_ascii=False),
                                                         encoding="utf-8")
        with open(salida, "w", newline="", encoding="utf-8") as f:
            csv.DictWriter(f, fieldnames=CAMPOS).writeheader()

    if not hechas:
        # Three warm-up runs per configuration, not recorded (phase 7).
        print("Precalentamiento: 3 ejecuciones por configuración...", flush=True)
        for _ in range(3):
            for pid, tam, modo in base:
                r = ejecutar(rutas[pid], pid, tam, modo, builds)
                referencia.setdefault((pid, tam), r["hash_salida"])

    # Repetitions per config: the pilot's (plan 5.2.2: 30 or more) in the
    # experiment; the same fixed number for all in the replica (phase 8).
    if a.nombre == "experimento":
        ruta_n = RESULTADOS / "repeticiones.json"
        if not ruta_n.exists():
            sys.exit("Falta resultados/repeticiones.json: corre primero `python arnes.py piloto`.")
        reps = json.loads(ruta_n.read_text(encoding="utf-8"))
        n_de = lambda c: max(a.rondas, reps[clave(*c)])
    else:
        n_de = lambda c: a.rondas
    total_rondas = max(n_de(c) for c in base)
    print(f"{total_rondas} rondas, {sum(n_de(c) for c in base)} ejecuciones; las rondas pasada la "
          f"{a.rondas} solo llevan las configuraciones que necesitan más repeticiones.", flush=True)

    siguiente = len(hechas) + 1
    desde_pausa = 0.0  # seconds of work since the last pause
    with open(salida, "a", newline="", encoding="utf-8") as f:
        w = csv.DictWriter(f, fieldnames=CAMPOS)
        for ronda in range(1, total_rondas + 1):
            orden = base[:]
            random.Random(f"{a.semilla}-{ronda}").shuffle(orden)
            orden = [c for c in orden if ronda <= n_de(c)]
            if all((ronda, i) in hechas for i in range(1, len(orden) + 1)):
                continue
            t0 = time.perf_counter()
            for i, (pid, tam, modo) in enumerate(orden, 1):
                if (ronda, i) in hechas:
                    continue
                fecha = datetime.now().isoformat(timespec="milliseconds")
                r = ejecutar(rutas[pid], pid, tam, modo, builds)
                ref = referencia.setdefault((pid, tam), r["hash_salida"])
                if r["codigo_salida"] != 0 or r["hash_salida"] != ref:
                    print(f"  aviso: ronda {ronda} {pid} {tam} {modo} exit={r['codigo_salida']} "
                          f"hash distinto={r['hash_salida'] != ref}", flush=True)
                w.writerow({"id": siguiente, "ronda": ronda, "orden": i, "programa": pid, "tamaño": tam,
                            "modo": modo, "fecha_hora": fecha,
                            **{k: redondear(r[k]) for k in INDICADORES},
                            "codigo_salida": r["codigo_salida"], "hash_salida": r["hash_salida"],
                            "nativo": r["nativo"], "version_orion": version})
                f.flush()
                siguiente += 1
                desde_pausa += r["t_ejecucion_ms"] / 1000
            print(f"ronda {ronda}/{total_rondas} ({len(orden)} ejecuciones) en "
                  f"{time.perf_counter() - t0:5.0f} s", flush=True)
            # Pauses between rounds (Tabla 6), after each --trabajo seconds of runs
            # (about one full round), so the short extra rounds share a pause.
            if a.pausa and desde_pausa >= a.trabajo:
                time.sleep(a.pausa)
                desde_pausa = 0.0
    print(f"Listo: {salida}")


#     Helpers

def deriva(filas):
    """Speed of each pass relative to the whole run (large load), to see the
    machine warming up: a steady rise means throttling, not the modes."""
    medianas = {}
    for f in filas:
        medianas.setdefault((f["programa"], f["tamaño"], f["modo"]), []).append(f["t_ejecucion_ms"])
    medianas = {k: statistics.median(v) for k, v in medianas.items()}
    print("\nDeriva del equipo (carga larga, 1,00 = mediana de la corrida):")
    for vez in sorted({f["vez"] for f in filas}):
        xs = [f["t_ejecucion_ms"] / medianas[(f["programa"], f["tamaño"], f["modo"])]
              for f in filas if f["vez"] == vez and f["tamaño"] == "larga"]
        print(f"  vez {vez:2}: {statistics.median(xs):4.2f}")


def redondear(x):
    return "" if x is None else round(x, 3)


def escribir(ruta, filas):
    RESULTADOS.mkdir(exist_ok=True)
    with open(ruta, "w", newline="", encoding="utf-8") as f:
        w = csv.DictWriter(f, fieldnames=list(filas[0]))
        w.writeheader()
        w.writerows({k: redondear(v) if isinstance(v, float) else v for k, v in fila.items()} for fila in filas)
    print(f"Guardado: {ruta}")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="fase", required=True)
    sub.add_parser("construir").set_defaults(f=construir)
    c = sub.add_parser("calibrar")
    c.add_argument("--veces", type=int, default=10)
    c.set_defaults(f=calibrar)
    p = sub.add_parser("piloto")
    p.add_argument("--veces", type=int, default=10)
    p.add_argument("--semilla", type=int, default=20261126)
    p.add_argument("--pausa", type=float, default=30.0, help="segundos entre vueltas")
    p.add_argument("--precision", type=float, default=PRECISION, help="r en %% de la media")
    p.set_defaults(f=piloto)
    q = sub.add_parser("repeticiones")
    q.add_argument("--precision", type=float, default=PRECISION, help="r en %% de la media")
    q.set_defaults(f=repeticiones_desde_csv)
    for nombre, rondas in (("experimento", 30), ("replica", 10)):
        e = sub.add_parser(nombre)
        e.add_argument("--rondas", type=int, default=rondas)
        e.add_argument("--semilla", type=int, default=20261126 if nombre == "experimento" else 20261127)
        e.add_argument("--pausa", type=float, default=30.0, help="segundos entre rondas")
        e.add_argument("--trabajo", type=float, default=40.0, help="segundos de ejecución entre pausas")
        e.set_defaults(f=experimento, nombre=nombre)
    a = ap.parse_args()
    if not ORION.exists():
        sys.exit(f"No existe {ORION}: compila con cargo build --release.")
    if sys.platform == "win32":
        # Keeps Windows from sleeping while measuring; a sleep mid-run inflates its times.
        import ctypes
        ctypes.windll.kernel32.SetThreadExecutionState(0x80000000 | 0x00000001)  # CONTINUOUS | SYSTEM_REQUIRED
    a.f(a)


if __name__ == "__main__":
    main()
