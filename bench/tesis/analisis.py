"""Phase 9: statistical analysis of the experiment (plan 5.7).

  python analisis.py [resultados/experimento.csv] [--replica resultados/replica.csv]

Writes resultados/analisis/: descriptiva.csv, razones.csv, por_programa.csv,
hipotesis.csv, replica.csv, figuras/*.png and resumen.md.
"""
import argparse
import json
import sys
from pathlib import Path

import numpy as np
import pandas as pd
import pingouin as pg
import scikit_posthocs as sp
from scipy import stats

AQUI = Path(__file__).resolve().parent
MODOS = ["interpretado", "jit", "aot"]
INDICADORES = {
    "t_ejecucion_ms": "Tiempo de ejecución (ms)",
    "t_arranque_ms": "Tiempo de arranque (ms)",
    "memoria_max_mb": "Memoria máxima (MB)",
    "cpu_ms": "Uso de CPU (ms)",
}
ALFA = 0.05
BOOTSTRAP = 5000
SEMILLA = 20261126

# Hypotheses of Tabla 10: indicator, loads, and the one-sided comparisons
# (a, b) meaning "a is greater than b" that the alternative predicts.
HIPOTESIS = {
    "HE1": ("t_ejecucion_ms", ["larga"], [("interpretado", "jit"), ("interpretado", "aot")]),
    "HE2": ("t_arranque_ms", ["corta", "larga"],
            [("interpretado", "aot"), ("jit", "aot"), ("jit", "interpretado")]),
    "HE3": ("memoria_max_mb", ["corta", "larga"], [("jit", "interpretado"), ("jit", "aot")]),
    "HE4": ("cpu_ms", ["larga"], [("interpretado", "jit"), ("interpretado", "aot")]),
}


def cargar(ruta):
    """Valid runs only: exit 0 and the output hash of its program and load."""
    df = pd.read_csv(ruta)
    df["modo"] = pd.Categorical(df["modo"], MODOS)
    ref = df[df["codigo_salida"] == 0].groupby(["programa", "tamaño"])["hash_salida"] \
        .agg(lambda s: s.mode().iat[0])
    ok = (df["codigo_salida"] == 0) & \
         (df.apply(lambda f: ref.get((f["programa"], f["tamaño"])) == f["hash_salida"], axis=1))
    excluidas = df[~ok]
    return df[ok].copy(), excluidas


def descriptiva(df):
    filas = []
    for (prog, tam, modo), g in df.groupby(["programa", "tamaño", "modo"], observed=True):
        for k in INDICADORES:
            x = g[k].dropna().to_numpy()
            media, sd = x.mean(), x.std(ddof=1)
            ic = stats.t.interval(0.95, len(x) - 1, loc=media, scale=sd / np.sqrt(len(x)))
            filas.append({"programa": prog, "tamaño": tam, "modo": modo, "indicador": k, "n": len(x),
                          "media": media, "mediana": np.median(x), "de": sd, "cv_pct": 100 * sd / media,
                          "min": x.min(), "max": x.max(), "ic95_inf": ic[0], "ic95_sup": ic[1]})
    return pd.DataFrame(filas)


def razon_mediana(a, b, rng):
    """Median(a) / median(b) with a 95 % percentile bootstrap interval."""
    a, b = np.asarray(a), np.asarray(b)
    ia = rng.integers(0, len(a), (BOOTSTRAP, len(a)))
    ib = rng.integers(0, len(b), (BOOTSTRAP, len(b)))
    # A 0 ms median (CPU under its 15.6 ms resolution) leaves the ratio undefined.
    with np.errstate(divide="ignore", invalid="ignore"):
        boot = np.median(a[ia], axis=1) / np.median(b[ib], axis=1)
        valor = np.median(a) / np.median(b)
    boot = boot[np.isfinite(boot)]
    if not np.isfinite(valor) or len(boot) < BOOTSTRAP // 2:
        return np.nan, np.nan, np.nan
    return valor, *np.percentile(boot, [2.5, 97.5])


def razones(df):
    rng = np.random.default_rng(SEMILLA)
    filas = []
    for (prog, tam), g in df.groupby(["programa", "tamaño"]):
        for k in INDICADORES:
            for a, b in [("interpretado", "jit"), ("interpretado", "aot"), ("jit", "aot")]:
                xa, xb = g.loc[g["modo"] == a, k].dropna(), g.loc[g["modo"] == b, k].dropna()
                r, lo, hi = razon_mediana(xa, xb, rng)
                filas.append({"programa": prog, "tamaño": tam, "indicador": k, "razon": f"{a}/{b}",
                              "valor": r, "ic95_inf": lo, "ic95_sup": hi})
    return pd.DataFrame(filas)


def por_programa(df):
    """Tabla 9: Shapiro-Wilk per mode, then Welch + Games-Howell or Kruskal-Wallis + Dunn-Holm."""
    filas = []
    for (prog, tam), g in df.groupby(["programa", "tamaño"]):
        for k in INDICADORES:
            d = g[["modo", k]].dropna()
            normal = all(stats.shapiro(d.loc[d["modo"] == m, k])[1] > ALFA
                         if d.loc[d["modo"] == m, k].nunique() > 2 else False for m in MODOS)
            fila = {"programa": prog, "tamaño": tam, "indicador": k, "normal": normal}
            if normal:
                w = pg.welch_anova(data=d, dv=k, between="modo")
                fila.update(prueba="Welch ANOVA", estadistico=w["F"].iat[0], p=w["p_unc"].iat[0],
                            efecto="eta2", efecto_valor=w["np2"].iat[0])
                post = pg.pairwise_gameshowell(data=d, dv=k, between="modo")
                pares = {f"{r.A}-{r.B}": r.pval for r in post.itertuples()}
            else:
                kw = pg.kruskal(data=d, dv=k, between="modo")
                h, n = kw["H"].iat[0], len(d)
                fila.update(prueba="Kruskal-Wallis", estadistico=h, p=kw["p_unc"].iat[0],
                            efecto="epsilon2", efecto_valor=h / ((n ** 2 - 1) / (n + 1)))
                dunn = sp.posthoc_dunn(d, val_col=k, group_col="modo", p_adjust="holm")
                pares = {f"{a}-{b}": dunn.loc[a, b] for i, a in enumerate(MODOS) for b in MODOS[i + 1:]}
            fila.update({f"p_{par}": v for par, v in pares.items()})
            filas.append(fila)
    return pd.DataFrame(filas)


def hipotesis(df):
    """Friedman over blocks (program x load, medians per mode), Kendall's W, and
    one-sided Wilcoxon with Holm for the directions of Tabla 10."""
    med = df.groupby(["programa", "tamaño", "modo"], observed=True)[list(INDICADORES)].median().reset_index()
    med["bloque"] = med["programa"] + "|" + med["tamaño"]
    filas, veredictos = [], {}
    casos = dict(HIPOTESIS)
    # Short-load results for execution time and CPU are reported apart (plan 5.7).
    casos["HE1 (corta)"] = ("t_ejecucion_ms", ["corta"], HIPOTESIS["HE1"][2])
    casos["HE4 (corta)"] = ("cpu_ms", ["corta"], HIPOTESIS["HE4"][2])
    for nombre, (k, tams, direcciones) in casos.items():
        d = med[med["tamaño"].isin(tams)]
        fr = pg.friedman(data=d, dv=k, within="modo", subject="bloque")
        p_fr, w = fr["p_unc"].iat[0], fr["W"].iat[0]
        ancho = d.pivot(index="bloque", columns="modo", values=k)
        ps = [pg.wilcoxon(ancho[a], ancho[b], alternative="greater")["p_val"].iat[0] for a, b in direcciones]
        _, ps_holm = pg.multicomp(ps, method="holm")
        respaldada = p_fr < ALFA and all(p < ALFA for p in ps_holm)
        veredictos[nombre] = (p_fr < ALFA, respaldada)
        for (a, b), p, ph in zip(direcciones, ps, ps_holm):
            filas.append({"hipotesis": nombre, "indicador": k, "bloques": len(ancho), "friedman_p": p_fr,
                          "kendall_w": w, "comparacion": f"{a} > {b}", "wilcoxon_p": p,
                          "wilcoxon_p_holm": ph, "respaldada": respaldada})
    # HG: a significant effect in at least one performance and one resource indicator.
    hg = (veredictos["HE1"][0] or veredictos["HE2"][0]) and (veredictos["HE3"][0] or veredictos["HE4"][0])
    return pd.DataFrame(filas), hg


def replica(df, ruta):
    """Phase 8: median of each configuration in the replica vs the experiment."""
    rep, _ = cargar(ruta)
    a = df.groupby(["programa", "tamaño", "modo"], observed=True)[list(INDICADORES)].median()
    b = rep.groupby(["programa", "tamaño", "modo"], observed=True)[list(INDICADORES)].median()
    dif = (100 * (b - a) / a).reset_index().melt(id_vars=["programa", "tamaño", "modo"],
                                                 var_name="indicador", value_name="dif_pct")
    dif["supera_5pct"] = dif["dif_pct"].abs() > 5
    return dif


def figuras(df, salida):
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    salida.mkdir(parents=True, exist_ok=True)
    programas = sorted(df["programa"].unique())
    for k, titulo in INDICADORES.items():
        fig, ejes = plt.subplots(1, 2, figsize=(12, 4.5))
        for eje, tam in zip(ejes, ["corta", "larga"]):
            d = df[df["tamaño"] == tam]
            ancho = 0.27
            for j, modo in enumerate(MODOS):
                datos = [d.loc[(d["programa"] == p) & (d["modo"] == modo), k].dropna() for p in programas]
                pos = np.arange(len(programas)) + (j - 1) * ancho
                caja = eje.boxplot(datos, positions=pos, widths=ancho * 0.9, patch_artist=True,
                                   showfliers=False, medianprops={"color": "black"})
                for parte in caja["boxes"]:
                    parte.set_facecolor(f"C{j}")
                eje.plot([], [], color=f"C{j}", lw=8, label=modo)
            eje.set_xticks(np.arange(len(programas)), programas)
            eje.set_title(f"Carga {tam}")
            eje.set_ylabel(titulo)
            eje.grid(axis="y", alpha=0.3)
        ejes[0].legend()
        fig.tight_layout()
        fig.savefig(salida / f"{k}.png", dpi=150)
        plt.close(fig)


def resumen(df, excluidas, desc, hip, hg, rep, salida):
    meta = salida.parent / "experimento_meta.json"
    lineas = ["# Resultados del experimento", ""]
    if meta.exists():
        m = json.loads(meta.read_text(encoding="utf-8"))
        lineas += [f"Versión de Orion: {m.get('version_orion')}; semilla {m.get('semilla')}; "
                   f"inicio {m.get('inicio')}; {m.get('sistema')}.", ""]
    lineas += [f"Ejecuciones válidas: {len(df)}; excluidas (error o salida distinta): {len(excluidas)}.", "",
               "## Hipótesis", "", "| Hipótesis | Bloques | Friedman p | W de Kendall | Comparación | "
               "Wilcoxon p (Holm) | Respaldada |", "|---|---|---|---|---|---|---|"]
    for r in hip.itertuples():
        lineas.append(f"| {r.hipotesis} | {r.bloques} | {r.friedman_p:.4g} | {r.kendall_w:.3f} | "
                      f"{r.comparacion} | {r.wilcoxon_p_holm:.4g} | {'sí' if r.respaldada else 'no'} |")
    lineas += ["", f"Hipótesis general: {'respaldada' if hg else 'no respaldada'} (efecto significativo en "
               "al menos un indicador de rendimiento y uno de consumo de recursos).", "",
               "## Medianas por configuración", ""]
    tabla = desc.pivot_table(index=["programa", "tamaño"], columns=["indicador", "modo"], values="mediana",
                             observed=True)
    for k, titulo in INDICADORES.items():
        lineas += [f"### {titulo}", "", "| Programa | Carga | " + " | ".join(MODOS) + " |",
                   "|---|---|" + "---|" * len(MODOS)]
        for (prog, tam), fila in tabla[k].iterrows():
            lineas.append(f"| {prog} | {tam} | " + " | ".join(f"{fila[m]:.1f}" for m in MODOS) + " |")
        lineas.append("")
    if rep is not None:
        malas = rep[rep["supera_5pct"]]
        lineas += ["## Réplica de estabilidad", "",
                   f"Configuraciones-indicador con más de 5 % de diferencia en la mediana: {len(malas)} "
                   f"de {len(rep)}.", ""]
    (salida / "resumen.md").write_text("\n".join(lineas), encoding="utf-8")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("datos", nargs="?", default=str(AQUI / "resultados" / "experimento.csv"))
    ap.add_argument("--replica", default=str(AQUI / "resultados" / "replica.csv"))
    a = ap.parse_args()
    if not Path(a.datos).exists():
        sys.exit(f"No existe {a.datos}")
    salida = AQUI / "resultados" / "analisis"
    salida.mkdir(parents=True, exist_ok=True)

    df, excluidas = cargar(a.datos)
    desc = descriptiva(df)
    desc.to_csv(salida / "descriptiva.csv", index=False)
    razones(df).to_csv(salida / "razones.csv", index=False)
    por_programa(df).to_csv(salida / "por_programa.csv", index=False)
    hip, hg = hipotesis(df)
    hip.to_csv(salida / "hipotesis.csv", index=False)
    rep = replica(df, a.replica) if Path(a.replica).exists() else None
    if rep is not None:
        rep.to_csv(salida / "replica.csv", index=False)
    figuras(df, salida / "figuras")
    resumen(df, excluidas, desc, hip, hg, rep, salida)
    print(f"Listo: {salida}")
    print((salida / "resumen.md").read_text(encoding="utf-8").split("## Medianas")[0])


if __name__ == "__main__":
    main()
