"""Phases 3 and 4: same output in every mode and native code in JIT/AOT.

Usage: python verificar.py [p1 p2 ...] [--carga corta|larga] [--aot]
Compares the SHA-256 of stdout (minus the start-up mark) and of every out_* file.
PDF and XLSX carry their creation time and a random ID, so those are left out.
"""
import argparse
import hashlib
import re
import subprocess
import zipfile
from pathlib import Path

AQUI = Path(__file__).resolve().parent
ORION = AQUI.parent.parent / "orion-vm" / "target" / "release" / "orion.exe"


def programa(pid):
    return next((AQUI / "programas").glob(f"{pid}_*.orx"))


def contenido(f):
    """File bytes without the parts that change on every run."""
    b = f.read_bytes()
    if f.suffix == ".pdf":
        b = re.sub(rb"\(D:[^)]*\)", b"()", b)
        b = re.sub(rb"/ID\s*\[[^\]]*\]", b"/ID[]", b)
        b = re.sub(rb"<xmp:\w+Date>[^<]*<", b"<", b)
        b = re.sub(rb"uuid:[0-9A-Za-z-]+", b"uuid:", b)
    elif f.suffix == ".xlsx":
        with zipfile.ZipFile(f) as z:
            b = b"".join(z.read(n) for n in sorted(z.namelist()) if not n.startswith("docProps/"))
    return b


def huella(cmd, datos):
    for f in datos.glob("out_*"):
        f.unlink()
    p = subprocess.run(cmd, cwd=datos, capture_output=True)
    cuerpo = p.stdout.replace(b"\r\n", b"\n").split(b"\n", 1)[-1]
    h = hashlib.sha256(cuerpo)
    for f in sorted(datos.glob("out_*")):
        h.update(f.name.encode() + contenido(f))
    err = p.stderr.decode("utf-8", "replace")
    return p.returncode, h.hexdigest()[:12], err, cuerpo.decode("utf-8", "replace").strip()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("programas", nargs="*", default=[f"p{i}" for i in range(1, 9)])
    ap.add_argument("--carga", default="corta")
    ap.add_argument("--aot", action="store_true")
    a = ap.parse_args()
    datos = AQUI / "datos" / a.carga
    for pid in a.programas:
        prog = programa(pid)
        modos = {"vm": [str(ORION), str(prog)], "jit": [str(ORION), "--jit", str(prog)]}
        if a.aot:
            exe = AQUI / "bin" / f"{pid}.exe"
            b = subprocess.run([str(ORION), "--build", str(prog), "-o", str(exe)],
                               capture_output=True, text=True, encoding="utf-8", errors="replace")
            nativo = "native (Cranelift)" in b.stdout + b.stderr
            print(f"{pid} build: exit={b.returncode} nativo={nativo}")
            modos["aot"] = [str(exe)]
        res = {m: huella(cmd, datos) for m, cmd in modos.items()}
        iguales = len({r[1] for r in res.values()}) == 1 and all(r[0] == 0 for r in res.values())
        jit_nativo = "Cranelift nativo" in res["jit"][2]
        print(f"{pid} {a.carga}: {'OK' if iguales else 'DIFIEREN'} jit_nativo={jit_nativo}")
        for m, (code, h, err, out) in res.items():
            print(f"   {m:3} exit={code} hash={h} | {out[-100:]}")
            if code != 0 or (m == "jit" and not jit_nativo):
                print(f"       stderr: {err.strip()[-300:]}")


if __name__ == "__main__":
    main()
