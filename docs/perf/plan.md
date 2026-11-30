# Plan de pruebas de rendimiento — Bot Edicion

> Estado: EN EJECUCIÓN (Fase 0 completada; Fase 1 en curso).
> Objetivo: repartir el tiempo de cada orden del MCP entre sus partes
> (modelo / conexión / rate-limit / red / snapshot / probes) y elegir los
> arreglos con datos, no con intuiciones.

## Reglas fijas

1. **PRODUCCIÓN PROHIBIDA.** Ninguna prueba toca el servidor de producción.
   Todo corre contra el fixture local (`dev.compose.yml` → `teaspeak:9987`).
   El banco (`bench.compose.yml`) copia los datos SIN el perfil `principal`
   y los bins de `perf-lab` rechazan hosts fuera del allowlist local.
2. Todo lo creado por el banco lleva el prefijo `[mcp-test]` (TEST MODE, G5).
3. El MCP del banco sirve en `127.0.0.1:8766` (sólo loopback) con
   `BOT_EDICION_PERF_LOG` (JSONL de métricas por tool).

## Recuperación tras un reset del fixture

`scripts/ts-reset.sh` borra la BD del TS → el perfil `local` pierde su
Server Admin y el token serveradmin queda libre de nuevo. Secuencia de
recuperación (usada y verificada el 2026-11-30):

1. `ts-reset.sh` → imprime el token T1 NUEVO (guárdalo para seed).
2. Contraseña del QUERY: `docker compose -f dev.compose.yml logs teaspeak |
   grep -aoE 'Password: [A-Za-z0-9]+' | tail -1` (se regenera en cada reset;
   el QUERY escucha en `teaspeak:10101` TCP, NO en el 10011 estándar).
3. Con el QUERY (login `serveradmin`): `use 1` +
   `privilegekeyadd tokentype=0 tokenid1=9 tokenid2=0` → token T2 para el
   grupo Server Admin (sgid 9).
4. Contra el banco: `server_connect {"host":"teaspeak","port":9987,
   "privilege_key":"<T2>"}` — re-enrola el perfil `local` existente con la
   MISMA identidad (consumo único de T2; T1 queda para `seed`).

**Por qué T2 aparte:** G2 impide crear tokens o añadir miembros al grupo
Server Admin desde el MCP, y el token T1 es de un solo uso — seed y editor
necesitan admin cada uno por su lado.

## Hipótesis a confirmar o descartar

| # | Hipótesis | Confirmación |
|---|---|---|
| H1 | El pre-snapshot completo domina las destructivas | B5 vs B7 |
| H2 | El rate-limit (4 cmd/s) domina las tools multi-comando | Matrix rate 4/10/20 |
| H3 | Un flood deja el rate en 1/s toda la sesión | Contadores floods/rate |
| H4 | El idle de 60 s fuerza reconexión en cada orden | B10 vs B2 |
| H5 | Auto/fallback y 521/530 alargan la conexión | B1 desglosado |
| H6 | La latencia de red pesa más que el rate | Matrix latencia 0/40/100/200 ms |
| H7 | El tiempo del modelo domina (turnos + contexto) | Fase 4 |
| H8 | El coste fijo del MCP/HTTP es apreciable | B2 en caliente |

## Fases y asignación

| Fase | Tarea | Responsable | Estado |
|---|---|---|---|
| 0 | `ConnStats` en bed-conn (comandos, ms rate/net/book, floods, reconexiones) | orquestador | ✅ commit `a7407e5` |
| 0 | Desglose de `capture()` por sección | orquestador | ✅ commit `2bd6287` |
| 0 | Esqueleto `perf-lab` + compose del banco + netem + puentes xtask | orquestador | ✅ commits `d0dc0c7`, `006883b` |
| 1 | SEAM: tracing en el binario + métricas por tool (JSON línea + JSONL) | subagente (bot-edicion) | 🔄 en curso |
| 1 | LAB: bins `seed` y `bench` de perf-lab | subagente (perf-lab) | 🔄 en curso |
| 1b | Review del diff fusionado | subagente reviewer | pendiente |
| 2 | Desglose de `probe_run` (actor/target/scratch/limpieza) | subagente (bed-core) | pendiente |
| 3 | Ejecución: seed S/M/L, matrix rate×latencia×tamaño, flood, idle | orquestador | pendiente |
| 4 | Lado IA: bytes de tools/list + instrucciones, respuestas por tool | orquestador | pendiente |
| 5 | A/B de arreglos detrás de flags (pre-snapshot parcial, recuperación de rate, idle, batch multi-destino) | subagentes según hallazgo | pendiente |
| 6 | Informe `docs/perf/report.md` con ranking de causas | orquestador + reviewer | pendiente |

**Principio anti-pisado:** los agentes paralelos trabajan en CRATES
distintos (bot-edicion / perf-lab / bed-core) con archivos disjuntos; la
ejecución de benchmarks es secuencial (el fixture es un recurso único).

## Casos del benchmark (bin `bench`)

| Caso | Qué aísla |
|---|---|
| b1 | Conexión en frío (server_connect + server_info tras disconnect) |
| b2 | Coste fijo del MCP (channel_list, 0 comandos: Book) |
| b3 | Latencia de red por comando (channel_get / perm_list) |
| b4 | Rate limit (group_list: 2 comandos por grupo) |
| b5 | Coste de un snapshot completo (= pre-snapshot de las destructivas) |
| b6/b6b | perm_set simple / ×14 grupos (patrón real del audit) |
| b7 | Destructiva completa (group_remove_client: pre-snapshot + op) |
| b8 | channel_delete con subcanales |
| b9 | snapshot_restore dry-run (preview + diff) |
| b10 | Reconexión por idle (primera tool tras el idle) |
| b11/b12 | probe_run simple / con target + scratch_group |

Matrix de ejecución: tamaño S/M/L × rate 4/10/20 × latencia 0/40/100/200 ms
(la completa sólo para b4/b5/b7; el resto en tamaño L con latencia 0 y 100).

## Modelo a validar

El tiempo por comando debería ser ≈ `max(1/rate, RTT)`; una tool tarda eso
por su número de comandos. Si las mediciones encajan, el reparto
rate-limit vs red queda determinado sin tocar nada más.

## Entregables

- `docs/perf/report.md`: reparto de tiempo por caso y ranking de causas.
- `.bench-data/results.csv` (raw) + `perf.jsonl` (métricas por tool).
- Scripts re-ejecutables (`scripts/bench-up.sh`, `scripts/netem.sh`,
  `xtask seed`, `xtask bench`).
