# Informe de rendimiento — Bot Edicion MCP

> Estado: COMPLETO (Fases 0-5 medidas; falta sólo el arreglo D, idioma
> único del contexto de tools). Cifras = medición real, no estimaciones,
> salvo las marcadas como estimación.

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

**Escala real medida (tamaño L, rate 4 — el escenario de producción):**

| Operación | Tiempo hoy | Con rate 20 (solo config) | Con pre-snapshot parcial |
|---|---|---|---|
| Una destructiva (b7) | **117 s** | 23 s | **~2-5 s** |
| `group_list` | 19 s | 4 s | igual |
| Un snapshot (b5) | 115 s | 23 s | (sigue full para `snapshot_create`) |
| Conexión fría | 1,7 s | 1,7 s | igual |

1. **Turnos del modelo (79 % del wall de una orden)**: 102 KB de tools
   (25-30 K tokens por turno, duplicado EN/ES) + 40 s de razonamiento p50
   por turno. Arreglos: D (idioma único), C (batch: 1 turno en vez de 40),
   y el usuario puede bajar el nivel de razonamiento.
2. **Pre-snapshot completo en cada destructiva**: b7 = 117 s de los cuales
   ~116 s son el snapshot (la op en sí es <1 s). Arreglos: A (rebanada
   mínima) + guards antes de capturar. **Ganancia: ~40×.**
3. **Rate-limiter a 4 cmd/s**: 115 s → 23 s con solo subir el rate a 20
   (config, 0 floods medidos). Combinar con B (recuperación tras flood).
4. **Reconexión por idle**: 1,7 s + ~8 cmds por orden esporádica. Arreglo:
   `BOT_EDICION_IDLE_SECS=900` (config).
5. **Falta de batch multi-destino**: 437 `perm_set` individuales en el
   audit = 437 turnos de modelo (~40 s c/u p50).

## 5. Matriz Fase 3 (mediana de 3 repeticiones; 434/436 llamadas ok)

### 5.1 Tamaño L (60 canales, 35+8 grupos, 300 clientes) — wall por caso

| Caso | rate 4 | rate 10 | rate 20 | ¿Qué es? |
|---|---|---|---|---|
| b2 `channel_list` | **1 ms** | 1 ms | 1 ms | coste fijo MCP |
| b3 `channel_get` | 0,2 s | 0 s | 0 s | 1 comando |
| b4 `group_list` | 19,2 s | 7,7 s | 3,8 s | 2 cmds × 43 grupos |
| **b5 `snapshot_create`** | **115,5 s** | 46,2 s | 23,1 s | **462 comandos** |
| **b7 destructiva** | **117,0 s** | 46,8 s | 23,4 s | pre-snapshot + op |
| b8 `channel_delete` | 116,8 s | 46,7 s | 23,4 s | pre-snapshot + op |
| b9 restore dry-run | 116,8 s | 47,6 s | 24,6 s | captura + diff |
| b1/b10 conexión fría | 1,6-1,7 s | 1,6 s | 1,6 s | handshake (no rate-bound) |
| b11/b12 probes | 1,2 s / 3,4 s | — | — | ver §5.4 |

**Tamaño M**: mismas formas, ~1/3 (b5 = 36,8 s a rate 4; b7 = 38,2 s).

**Escalado EXACTO con el rate**: 115,5 → 46,2 → 23,1 = ÷2,5 y ÷5.
La atribución lo confirma: b5 a rate 20 = 46.768 ms de wall de los cuales
**46.638 ms son espera por comando** (`net_wait` a 100 ms de RTT: 462 cmds
× 100 ms). El modelo `wall ≈ cmds × max(1/rate, RTT)` cuadra al
milisegundo en toda la matriz.

### 5.2 Dónde está el tiempo dentro de un snapshot de tamaño L

`capture_sections` (rate 20, lat 100): `client_perms` **27,7 s** (274
clientes) · `server_groups` 8,9 s (43 × 2 cmds) · `channels` 8,1 s (80) ·
`channel_groups` 1,7 s (16) · resto ~0,5 s. El **ámbito de clientes** es
el 60 % del coste.

### 5.3 Latencia: el cruce (H6, refinado)

* A **rate 4** (250 ms/cmd): la latencia es INVISIBLE — con 100 ms de RTT,
  b5 pasa de 115,5 s a 115,5 s (idéntico).
* A **rate 20** (50 ms/cmd): el RTT de 100 ms **DOBLA** el tiempo
  (b5: 23,1 → 46,8 s; por comando rige max(50, 100) = 100 ms).
* Conclusión: subir el rate por encima de ~1/RTT sólo ayuda si los
  comandos se envían en paralelo (hoy van en serie). A 100 ms de RTT, el
  techo práctico del rate está en ~10-20/s.

### 5.4 Probes (líneas `probe_case`)

* b11 simple: total 1,2-1,6 s (connect ~1 s, cleanup 0,5-0,7 s).
* b12 con target + scratch: total **3,2-3,4 s** — cleanup 1,7-2,0 s,
  connect ~1 s, scratch 0,4 s. La **limpieza es la mitad del coste**.
* `retries=1` (sin ventanas 521/530 en estas corridas).

### 5.5 Flood: CERO en toda la matriz

436 llamadas, 462 comandos por snapshot, rates hasta 20/s: **0 floods**.
El antiflood del fixture nunca disparó. Subir el rate del perfil a 10-20
es seguro contra este servidor (en producción, confirmar con el dueño).

## 6. A/B de los arreglos (Fase 5, medido contra la línea base de la matriz)

Condiciones idénticas a la base (tamaño L, rate 4, latencia 0):

| Arreglo | Caso | Base | Con arreglo | Mejora |
|---|---|---|---|---|
| **A** pre-snapshot parcial (`BOT_EDICION_PRESNAPSHOT=minimal`) | b7 `group_remove_client` | 117,0 s | **2,25 s** | **52×** |
| **A** | b8 `channel_delete` | 116,8 s | **1,52 s** | **77×** |
| **E** solo rate 20 (config, sin código) | b7 | 117,0 s | 23,4 s | 5× |
| **C** `perm_set_multi` (14 destinos) | b6b (14 llamadas) | 10,5 s de tool + **14 turnos de modelo** | 9,5 s de tool + **1 turno** | ~9 min de modelo por lote |

**Validación en vivo del restore parcial (el cableo de
`snapshot_restore_core`)**: tras un b7 (membresía quitada, pre-snapshot
`minimal:group_remove_client` de 3 comandos), `snapshot_restore` del
parcial repuso SOLO esa membresía (16→17 miembros) y el servidor quedó
intacto (80 canales, 43 grupos). 16 tests unitarios end-to-end del agente
más esta validación viva.

**B** (recuperación de rate): siempre-on, sin floods en ninguna corrida
(su efecto sólo aparece tras un flood real; 3 tests sintéticos cubren
4→2→1 → 30 s → 2→3→4).

**D** (idioma único, −40 % del contexto de tools): **pendiente de
implementar** — es la palanca del 79 % restante (el lado del modelo).

### Cómo activar cada palanca (producción)

1. **Hoy, sin código**: `rate_limit_cmds_per_sec = 10` (o 20) +
   `BOT_EDICION_IDLE_SECS=900` + `client_mode = "teaspeak"` en el perfil
   → destructivas de ~2 min a ~23-47 s.
2. **Tras actualizar el bot**: `BOT_EDICION_PRESNAPSHOT=minimal` →
   destructivas a ~1-3 s (52-77×). El flag es fail-safe (solo el valor
   exacto `minimal` lo activa; default `full` = comportamiento histórico).
3. `perm_set_multi` para lotes de permisos: 1 turno de modelo en lugar de
   N.
4. Recomendado después: D (idioma único) + guards antes de capturar +
   comandos en paralelo (el techo de rate con RTT real).

## 7. Materiales

* Datos crudos: `docs/perf/raw/` (validation-results.csv,
  validation-perf.jsonl, audit-events.json) + `.bench-data/` (matriz).
* Instrumentación: líneas `perf` (tracing target `perf`) en el binario +
  `BOT_EDICION_PERF_LOG` (JSONL por tool) + `ConnStats` en `connection_status`…
* Reproducir: `scripts/bench-up.sh` → `scripts/netem.sh <ms>` →
  `cargo run -p perf-lab --bin bench`.
