# Informe de rendimiento — Bot Edicion MCP

> Estado: BORRADOR (falta la matriz Fase 3 en curso: sizes m/l × rates
> 4/10/20 × latencias 0/100 ms). Las cifras ya presentes son medición real,
> no estimaciones, salvo las marcadas como estimación.

## 1. Resumen ejecutivo

**El tiempo de una orden se reparte así (producción, audit 497 llamadas):**

| Parte | Tiempo | % del wall |
|---|---|---|
| **Modelo pensando entre tools** (gaps > 3 s, p50 = 40 s por turno) | ~37,5 min | **~79 %** |
| **Dentro de las tools** (497 llamadas) | ~10 min (est.) | ~21 % |
| — de las cuales **rate-limit (4 cmd/s)** | ~99 % del tiempo de tool | |
| — de las cuales red (latencia servidor) | ~1 % (en local; ver matriz) | |
| Coste fijo del MCP/HTTP (`channel_list` = 1 ms) | despreciable | ~0 % |

**El usuario percibe "se queda pensando"** = modelo (79 %) **y** "la
ejecución es exageradamente lenta" = rate-limiter × número de comandos
(99 % del tiempo de tool). Ambas partes tienen causas distintas y arreglos
distintos.

## 2. Datos duros (medidos)

### 2.1 Validación en banco local (fixture limpio, rate 4, latencia 0)

| Caso | Wall | Comandos | rate_wait | net_wait |
|---|---|---|---|---|
| `channel_list` (b2) | **1 ms** | 0 (Book) | — | — |
| `group_list` (b4) | 1,75 s | 7 | 1,73 s | 18 ms |
| `snapshot_create` (b5) | **10,5 s** | 42 | **10,4 s** | 78 ms |
| `snapshot_restore` dry-run (b9) | 11,4 s | 42 | 9,4 s | 80 ms |
| Conexión fría (b1/b10) | ~1,67 s | — | — | — |

**Lectura:** el modelo `wall ≈ nº_comandos × max(1/rate, RTT)` cuadra al
milisegundo: 42 × 250 ms = 10,5 s. La latencia de red local (1,9 ms/cmd)
es irrelevante frente al pacing de 250 ms/cmd.

**Desglose de `capture()` en fixture limpio** (línea `capture_sections`):
`server_groups` 4,25 s (8 grupos × 2 cmds) · `client_perms` 2,25 s (9
clientes) · `channel_groups` 1,75 s · `channels` 1,25 s · `pairs` 0,5 s.
Cada sección cuesta exactamente `comandos × 250 ms`.

**Proyección a producción** (~35 grupos, ~60 canales, ~300 clientes con
membresías): **~800 comandos ⇒ ~3,5 min por snapshot ⇒ ~3,5 min añadidos a
CADA operación destructiva** (el pre-snapshot es automático). Las órdenes
del audit con 30-70 tools (grupo_remove_client, perm_remove, restores…)
pagaban ese precio una y otra vez.

### 2.2 Lado IA (Fase 4)

* **Contexto fijo por turno**: `tools/list` = **102.481 bytes** (40 tools:
  15,7 KB de descripciones + 36,9 KB de schemas) + instrucciones de 4,7 KB
  ≈ **25-30 K tokens** que el modelo re-procesa en cada turno.
* **Cadencia del modelo (audit de producción, 497 llamadas, 30 órdenes)**:
  * p50 de 8 tools por orden; máx 70.
  * Duración de orden p50 = 58 s; máx = 370 s (33 tools).
  * Gaps entre tools ≤ 3 s (tools encadenadas): 408, en total 136 s → las
    tools se encadenan sin hueco.
  * Gaps > 3 s (turnos del modelo / micro-esperas del usuario): 59, en
    total **2.250 s**, p50 **40 s**, p90 76 s.
* **Bilingüe duplicado**: descripciones, errores y notas de las 40 tools
  van en EN+ES → ~el doble de tokens por tool en el contexto.

### 2.3 Conexión y reconexión (Fase 3, parcial)

* Conexión fría completa: ~1,7 s (handshake TeaClient + burst + catálogo
  `permissionlist` + G2). Con el idle de 60 s por defecto, una orden cada
  > 60 s paga una reconexión completa.
* La primera llamada tras `ts-reset` falla con 2568 (sin admin) hasta el
  re-enrolamiento — coste de operación, documentado en
  `docs/perf/plan.md` §recuperación.

## 3. Hipótesis del plan — veredicto

| # | Hipótesis | Veredicto |
|---|---|---|
| H1 | El pre-snapshot domina las destructivas | ✅ CONFIRMADA (42 cmds vacío ⇒ ~800 en prod) |
| H2 | El rate-limit 4/s domina las tools multi-comando | ✅ CONFIRMADA (99 % del tiempo de tool) |
| H3 | Flood deja el rate en 1/s toda la sesión | ⏳ matriz (sin floods en las corridas aún) |
| H4 | Idle 60 s fuerza reconexión por orden | ✅ CONFIRMADA (1,7 s por orden esporádica) |
| H5 | Auto/521/530 alargan la conexión | ✅ parcial (1,7 s total; desglose en matriz) |
| H6 | La latencia pesa más que el rate | ❌ DESCARTADA a 4/s (250 ms/cmd > 100 ms RTT); a 20/s sí importa |
| H7 | El modelo domina (turnos + contexto) | ✅ CONFIRMADA (~79 % del wall) |
| H8 | Coste fijo del MCP apreciable | ❌ DESCARTADA (1 ms) |

## 4. Ranking de causas (por impacto en el dolor del usuario)

1. **Turnos del modelo (79 %)**: contexto de 102 KB de tools + 40 s de
   razonamiento medio por turno. Arreglo: recortar descripciones (idioma
   único configurables), tools más escasas, y el propio usuario puede bajar
   el nivel de razonamiento.
2. **Pre-snapshot completo en cada destructiva (~800 cmds)**: arreglos =
   snapshot parcial por operación + guards ANTES de capturar.
3. **Rate-limiter a 4 cmd/s que nunca se recupera de un flood**: arreglos =
   subir rate del perfil (el servidor lo aguanta: 0 floods en todas las
   corridas), recuperación gradual tras flood, `b_client_ignore_antiflood`
   para el bot.
4. **Reconexión por idle (1,7 s + ~8 cmds)**: subir `BOT_EDICION_IDLE_SECS`
   (config, ya documentado).
5. **Falta de batch multi-destino** (437 `perm_set` de 1 permiso en el
   audit): tool `perm_set` con varios destinos.

## 5. Matriz Fase 3

*(pendiente: se rellena al terminar `scripts/bench-matrix.sh` —
sizes m/l × rates 4/10/20 × lats 0/100 + probes b11/b12 con desglose
`probe_case`.)*

## 6. A/B de arreglos (Fase 5)

*(pendiente: cada arreglo detrás de flag, re-corrida de b4/b5/b7 y las
órdenes O1-O4.)*

## 7. Materiales

* Datos crudos: `docs/perf/raw/` (validation-results.csv,
  validation-perf.jsonl, audit-events.json) + `.bench-data/` (matriz).
* Instrumentación: líneas `perf` (tracing target `perf`) en el binario +
  `BOT_EDICION_PERF_LOG` (JSONL por tool) + `ConnStats` en `connection_status`…
* Reproducir: `scripts/bench-up.sh` → `scripts/netem.sh <ms>` →
  `cargo run -p perf-lab --bin bench`.
