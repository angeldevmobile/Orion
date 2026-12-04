"""Generates the synthetic input data of P1-P8 with a fixed seed.

Usage: python gen_datos.py [--corta N] [--larga N] [--semilla S]
Writes datos/corta/ and datos/larga/; same arguments, same bytes.
"""
import argparse
import csv
import json
import random
from datetime import date, timedelta
from pathlib import Path

AQUI = Path(__file__).resolve().parent
AGENCIAS = ["Lima Centro", "Miraflores", "San Isidro", "Arequipa", "Trujillo",
            "Cusco", "Piura", "Chiclayo", "Huancayo", "Iquitos"]
PRODUCTOS = ["Ahorro", "Credito personal", "Tarjeta", "Hipotecario", "Seguro"]
NOMBRES = ["Ana", "Luis", "Rosa", "Jorge", "Carmen", "Pedro", "Lucia", "Miguel",
           "Elena", "Raul", "Sofia", "Diego", "Paula", "Victor", "Julia"]
APELLIDOS = ["Quispe", "Flores", "Rojas", "Garcia", "Torres", "Mendoza",
             "Castillo", "Vargas", "Ramos", "Huaman", "Chavez", "Diaz"]
NIVELES = ["INFO", "INFO", "INFO", "WARN", "ERROR", "DEBUG"]
MODULOS = ["pagos", "cuentas", "auth", "reportes", "transferencias"]
INICIO = date(2026, 1, 1)


def fecha(r):
    return (INICIO + timedelta(days=r.randrange(365))).isoformat()


def monto(r, lo=10, hi=5000):
    return f"{r.uniform(lo, hi):.2f}"


def nombre(r):
    return f"{r.choice(NOMBRES)} {r.choice(APELLIDOS)}"


def escribir_csv(ruta, cab, filas):
    with open(ruta, "w", newline="", encoding="utf-8") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(cab)
        w.writerows(filas)


def p1(r, n, d):
    # Bank statement vs ledger: ~3% missing on each side, ~2% amount mismatch.
    extracto, libro = [], []
    for i in range(n):
        ref = f"OP{i:08d}"
        f, m = fecha(r), monto(r)
        x = r.random()
        if x < 0.03:
            extracto.append([f, ref, m])
        elif x < 0.06:
            libro.append([ref, f, m])
        else:
            extracto.append([f, ref, m])
            m2 = f"{float(m) + r.choice([-1, 1]) * r.uniform(0.01, 50):.2f}" if x < 0.08 else m
            libro.append([ref, f, m2])
    r.shuffle(libro)
    escribir_csv(d / "extracto.csv", ["fecha", "referencia", "monto"], extracto)
    escribir_csv(d / "contabilidad.csv", ["referencia", "fecha", "monto"], libro)


def p2(r, n, d):
    # Credit applications; ~15% break one rule.
    filas = []
    for i in range(n):
        dni = f"{r.randrange(10**7, 10**8)}"
        nom = nombre(r)
        email = f"{nom.split()[0].lower()}.{i}@correo.pe"
        mon = monto(r, 500, 80000)
        plazo = str(r.choice([6, 12, 18, 24, 36, 48, 60]))
        ingreso = monto(r, 900, 15000)
        falla = r.random()
        if falla < 0.03:
            dni = dni[:6]
        elif falla < 0.06:
            email = email.replace("@", "")
        elif falla < 0.09:
            mon = "-" + mon
        elif falla < 0.12:
            plazo = "72"
        elif falla < 0.15:
            nom = ""
        filas.append([f"S{i:07d}", dni, nom, email, mon, plazo, ingreso])
    escribir_csv(d / "solicitudes.csv",
                 ["id", "dni", "nombre", "email", "monto", "plazo_meses", "ingreso_mensual"], filas)


def p3(r, n, d):
    cuentas = [f"CTA{c:05d}" for c in range(max(10, n // 50))]
    filas = [[f"T{i:08d}", r.choice(cuentas), fecha(r), r.choice(["abono", "cargo"]),
              monto(r)] for i in range(n)]
    escribir_csv(d / "transacciones.csv", ["id", "cuenta", "fecha", "tipo", "monto"], filas)


def p4(r, n, d):
    filas = [[r.choice(AGENCIAS), fecha(r), r.choice(PRODUCTOS), monto(r)] for _ in range(n)]
    escribir_csv(d / "ventas.csv", ["agencia", "fecha", "producto", "monto"], filas)


def p5(r, n, d):
    clientes = [{"nombre": nombre(r), "cuenta": f"CTA{r.randrange(10**5):05d}",
                 "monto": round(r.uniform(50, 3000), 2), "vencimiento": fecha(r),
                 "agencia": r.choice(AGENCIAS)} for _ in range(n)]
    (d / "clientes.json").write_text(json.dumps(clientes, ensure_ascii=False), encoding="utf-8")
    (d / "aviso.txt").write_text(
        "Estimado(a) {{ nombre }}:\n"
        "Le recordamos que su cuota de S/ {{ monto }} de la cuenta {{ cuenta }}\n"
        "vence el {{ vencimiento }}. Puede pagarla en la agencia {{ agencia }}.\n",
        encoding="utf-8")


def p6(r, n, d):
    with open(d / "app.log", "w", encoding="utf-8", newline="\n") as f:
        for i in range(n):
            h, mi, s = r.randrange(24), r.randrange(60), r.randrange(60)
            f.write(f"2026-10-15 {h:02d}:{mi:02d}:{s:02d} [{r.choice(NIVELES)}] "
                    f"modulo={r.choice(MODULOS)} usuario=u{r.randrange(5000)} "
                    f"ms={r.randrange(1, 900)} msg=operacion {i}\n")


def p7(r, n, d):
    regs = [{"id": i, "cliente": nombre(r), "agencia": r.choice(AGENCIAS),
             "producto": r.choice(PRODUCTOS), "fecha": fecha(r),
             "monto": round(r.uniform(10, 5000), 2)} for i in range(n)]
    (d / "registros.json").write_text(json.dumps(regs, ensure_ascii=False), encoding="utf-8")


def p8(r, n, d):
    # Each credit yields ~24 rows, so it gets n/24 credits to match the load.
    k = max(10, n // 24)
    filas = [[f"C{i:06d}", monto(r, 1000, 60000), f"{r.uniform(0.08, 0.45):.4f}",
              str(r.choice([6, 12, 18, 24, 36, 48]))] for i in range(k)]
    escribir_csv(d / "creditos.csv", ["id", "monto", "tasa_anual", "plazo_meses"], filas)


# Large load per program, set in the pilot so each takes over 1 s in the
# interpreter (plan 5.2.2): with 100k, P1, P4 and P8 took 0.97, 0.68 and 0.60 s.
LARGA = {"p1": 150_000, "p4": 200_000, "p8": 250_000}


def generar(n, d, semilla, por_programa=None):
    d.mkdir(parents=True, exist_ok=True)
    por_programa = por_programa or {}
    for i, g in enumerate([p1, p2, p3, p4, p5, p6, p7, p8]):
        g(random.Random(semilla * 100 + i), por_programa.get(g.__name__, n), d)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--corta", type=int, default=1000)
    ap.add_argument("--larga", type=int, default=100000)
    ap.add_argument("--semilla", type=int, default=20261107)
    a = ap.parse_args()
    generar(a.corta, AQUI / "datos" / "corta", a.semilla)
    generar(a.larga, AQUI / "datos" / "larga", a.semilla, LARGA)
    print(f"datos/corta ({a.corta}) y datos/larga ({a.larga}; {LARGA}) listos, semilla {a.semilla}")
