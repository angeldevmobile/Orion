"""Runs one process and reads its OS counters after it exits (Windows).

t_ejecucion: monotonic clock from before CreateProcess to exit.
t_arranque: system time before CreateProcess vs the ns timestamp the program prints first.
memoria_max: PeakWorkingSetSize; cpu: user + kernel time from GetProcessTimes.
"""
import ctypes
import hashlib
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes
from pathlib import Path


class _Mem(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD),
                ("PeakWorkingSetSize", ctypes.c_size_t), ("WorkingSetSize", ctypes.c_size_t),
                ("QuotaPeakPagedPoolUsage", ctypes.c_size_t), ("QuotaPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t), ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                ("PagefileUsage", ctypes.c_size_t), ("PeakPagefileUsage", ctypes.c_size_t)]


_psapi = ctypes.WinDLL("psapi")
_k32 = ctypes.WinDLL("kernel32")
_psapi.GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.POINTER(_Mem), wintypes.DWORD]
_k32.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4


def _ft(ft):
    return (ft.dwHighDateTime << 32) | ft.dwLowDateTime  # 100 ns units


def contadores(handle):
    m = _Mem()
    m.cb = ctypes.sizeof(m)
    if not _psapi.GetProcessMemoryInfo(handle, ctypes.byref(m), m.cb):
        raise ctypes.WinError()
    c, e, k, u = (wintypes.FILETIME() for _ in range(4))
    if not _k32.GetProcessTimes(handle, *(ctypes.byref(x) for x in (c, e, k, u))):
        raise ctypes.WinError()
    return m.PeakWorkingSetSize / 2**20, (_ft(k) + _ft(u)) / 1e4


def medir(cmd, cwd):
    """One measured run. Stdout goes to a file so no pipe reader skews it."""
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        t_sis = time.time_ns()
        t0 = time.perf_counter_ns()
        p = subprocess.Popen(cmd, cwd=cwd, stdout=out, stderr=err, stdin=subprocess.DEVNULL)
        p.wait()
        t1 = time.perf_counter_ns()
        mem_mb, cpu_ms = contadores(int(p._handle))
        out.seek(0)
        err.seek(0)
        salida, error = out.read(), err.read()
    lineas = salida.split(b"\n", 1)
    try:
        t_arranque = (int(lineas[0].strip()) - t_sis) / 1e6
        cuerpo = lineas[1] if len(lineas) > 1 else b""
    except ValueError:
        t_arranque, cuerpo = None, salida
    return {
        "t_ejecucion_ms": (t1 - t0) / 1e6,
        "t_arranque_ms": t_arranque,
        "memoria_max_mb": mem_mb,
        "cpu_ms": cpu_ms,
        "codigo_salida": p.returncode,
        "hash_salida": hashlib.sha256(cuerpo.replace(b"\r\n", b"\n")).hexdigest(),
        "stdout": cuerpo.decode("utf-8", "replace"),
        "stderr": error.decode("utf-8", "replace"),
    }


if __name__ == "__main__":
    # python medir.py <cwd> <cmd...>
    r = medir(sys.argv[2:], Path(sys.argv[1]))
    print({k: (round(v, 2) if isinstance(v, float) else v) for k, v in r.items()
           if k not in ("stdout", "stderr", "hash_salida")})
    print(r["stdout"].strip()[-300:])
    print(r["stderr"].strip()[-300:])
