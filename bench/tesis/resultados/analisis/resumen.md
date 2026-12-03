# Resultados del experimento

Versión de Orion: 1f6f829; semilla 20261126; inicio 2026-11-30T20:45:55; Windows-11-10.0.26300-SP0.

Ejecuciones válidas: 5207; excluidas (error o salida distinta): 0.

## Hipótesis

| Hipótesis | Bloques | Friedman p | W de Kendall | Comparación | Wilcoxon p (Holm) | Respaldada |
|---|---|---|---|---|---|---|
| HE1 | 8 | 0.001503 | 0.812 | interpretado > jit | 0.007812 | sí |
| HE1 | 8 | 0.001503 | 0.812 | interpretado > aot | 0.007812 | sí |
| HE2 | 16 | 1.125e-07 | 1.000 | interpretado > aot | 4.578e-05 | sí |
| HE2 | 16 | 1.125e-07 | 1.000 | jit > aot | 4.578e-05 | sí |
| HE2 | 16 | 1.125e-07 | 1.000 | jit > interpretado | 4.578e-05 | sí |
| HE3 | 16 | 3.764e-05 | 0.637 | jit > interpretado | 0.02216 | sí |
| HE3 | 16 | 3.764e-05 | 0.637 | jit > aot | 3.052e-05 | sí |
| HE4 | 8 | 0.001454 | 0.817 | interpretado > jit | 0.007812 | sí |
| HE4 | 8 | 0.001454 | 0.817 | interpretado > aot | 0.007812 | sí |
| HE1 (corta) | 8 | 0.0003355 | 1.000 | interpretado > jit | 1 | no |
| HE1 (corta) | 8 | 0.0003355 | 1.000 | interpretado > aot | 0.007812 | no |
| HE4 (corta) | 8 | 0.005063 | 0.661 | interpretado > jit | 1 | no |
| HE4 (corta) | 8 | 0.005063 | 0.661 | interpretado > aot | 0.25 | no |

Hipótesis general: respaldada (efecto significativo en al menos un indicador de rendimiento y uno de consumo de recursos).

## Medianas por configuración

### Tiempo de ejecución (ms)

| Programa | Carga | interpretado | jit | aot |
|---|---|---|---|---|
| P1 | corta | 30.9 | 41.9 | 23.1 |
| P1 | larga | 1539.1 | 1143.0 | 1104.9 |
| P2 | corta | 43.5 | 50.3 | 37.4 |
| P2 | larga | 2016.6 | 1860.1 | 1858.8 |
| P3 | corta | 36.8 | 43.4 | 31.9 |
| P3 | larga | 1125.9 | 1042.2 | 997.5 |
| P4 | corta | 32.7 | 45.6 | 27.5 |
| P4 | larga | 1393.7 | 1052.7 | 1093.6 |
| P5 | corta | 38.9 | 43.4 | 33.1 |
| P5 | larga | 1439.3 | 1338.2 | 1324.7 |
| P6 | corta | 76.5 | 81.6 | 72.7 |
| P6 | larga | 2706.4 | 2605.4 | 2582.4 |
| P7 | corta | 56.2 | 63.9 | 52.5 |
| P7 | larga | 2980.4 | 2827.1 | 2826.2 |
| P8 | corta | 27.4 | 34.7 | 21.3 |
| P8 | larga | 1479.9 | 908.7 | 917.7 |

### Tiempo de arranque (ms)

| Programa | Carga | interpretado | jit | aot |
|---|---|---|---|---|
| P1 | corta | 18.0 | 28.5 | 13.0 |
| P1 | larga | 17.5 | 26.1 | 13.5 |
| P2 | corta | 18.1 | 24.6 | 13.2 |
| P2 | larga | 17.7 | 25.3 | 13.3 |
| P3 | corta | 17.7 | 22.9 | 13.5 |
| P3 | larga | 16.8 | 23.1 | 14.0 |
| P4 | corta | 17.5 | 28.5 | 13.3 |
| P4 | larga | 17.0 | 26.8 | 13.2 |
| P5 | corta | 17.8 | 22.3 | 13.4 |
| P5 | larga | 17.8 | 22.8 | 13.1 |
| P6 | corta | 17.0 | 26.8 | 14.3 |
| P6 | larga | 17.7 | 28.4 | 14.1 |
| P7 | corta | 18.1 | 23.2 | 13.6 |
| P7 | larga | 17.8 | 22.4 | 13.1 |
| P8 | corta | 17.2 | 25.8 | 13.1 |
| P8 | larga | 17.8 | 26.0 | 13.3 |

### Memoria máxima (MB)

| Programa | Carga | interpretado | jit | aot |
|---|---|---|---|---|
| P1 | corta | 12.5 | 15.0 | 11.6 |
| P1 | larga | 274.3 | 246.2 | 242.9 |
| P2 | corta | 15.5 | 17.6 | 14.2 |
| P2 | larga | 445.2 | 460.3 | 457.2 |
| P3 | corta | 15.1 | 16.9 | 13.5 |
| P3 | larga | 311.8 | 315.9 | 312.6 |
| P4 | corta | 13.7 | 16.6 | 12.8 |
| P4 | larga | 375.0 | 377.4 | 374.0 |
| P5 | corta | 12.7 | 15.7 | 12.4 |
| P5 | larga | 179.3 | 199.4 | 195.8 |
| P6 | corta | 12.4 | 14.9 | 11.6 |
| P6 | larga | 30.7 | 87.3 | 84.5 |
| P7 | corta | 19.7 | 22.0 | 18.7 |
| P7 | larga | 657.6 | 681.6 | 678.4 |
| P8 | corta | 13.3 | 15.2 | 11.5 |
| P8 | larga | 735.2 | 687.1 | 683.3 |

### Uso de CPU (ms)

| Programa | Carga | interpretado | jit | aot |
|---|---|---|---|---|
| P1 | corta | 31.2 | 31.2 | 15.6 |
| P1 | larga | 1554.7 | 1171.9 | 1093.8 |
| P2 | corta | 46.9 | 46.9 | 31.2 |
| P2 | larga | 2007.8 | 1843.8 | 1867.2 |
| P3 | corta | 31.2 | 46.9 | 31.2 |
| P3 | larga | 1054.7 | 929.7 | 921.9 |
| P4 | corta | 31.2 | 46.9 | 31.2 |
| P4 | larga | 1390.6 | 1046.9 | 1070.3 |
| P5 | corta | 31.2 | 46.9 | 31.2 |
| P5 | larga | 1429.7 | 1335.9 | 1312.5 |
| P6 | corta | 78.1 | 78.1 | 78.1 |
| P6 | larga | 2695.3 | 2593.8 | 2578.1 |
| P7 | corta | 46.9 | 62.5 | 46.9 |
| P7 | larga | 2976.6 | 2828.1 | 2828.1 |
| P8 | corta | 31.2 | 31.2 | 15.6 |
| P8 | larga | 1484.4 | 906.2 | 906.2 |

## Réplica de estabilidad

Configuraciones-indicador con más de 5 % de diferencia en la mediana: 36 de 192.
