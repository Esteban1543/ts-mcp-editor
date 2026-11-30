# Plan de pruebas v2 — validar los cambios y re-medir

> Estado: EN EJECUCIÓN (Fase 0).
> Motivación: tras la ronda 1 aterrizaron A (pre-snapshot parcial,
> `BOT_EDICION_PRESNAPSHOT=minimal`), B (recuperación de rate) y C
> (`perm_set_multi`, 41 tools). Hay que validar que no rompen nada, medir A
> en TODAS las destructivas, probar B en vivo con floods reales y medir el
> lado del modelo con órdenes controladas (quedó pendiente en v1).

## Reglas

1. **PRODUCCIÓN PROHIBIDA** (incluido leer su audit). Nadie usa el MCP
   `ts-bot-edicion`; los bins de perf-lab rechazan hosts no locales.
2. **3 carriles aislados**: proyectos compose `bench-l1/l2/l3`, cada uno
   con fixture + MCP (8766/8767/8768, solo loopback) + netem y datos en
   `.bench-data/<carril>/` (`bench-lane.yml`, `scripts/lane.sh`). El copiado
   de datos elimina el perfil `principal`.
3. **Datos idénticos**: siembra ÚNICA de tamaño L en l1 replicada por copia
   fría a l2/l3 (`scripts/lane-seed.sh`) — arrastra el enrolamiento.
4. **Control de interferencia**: b5 en un carril solo vs los 3 a la vez;
   si difiere > 5 %, esa fase se repite en serie.
5. Un subagente por carril en cada fase; archivos disjuntos; commits solo
   el orquestador al cerrar fase.

## Fases y asignación

| Fase | Tarea | Subagente | Carril |
|---|---|---|---|
| 0 | T0.1 infra carriles + siembra + interferencia | orquestador (scripts ya commitados) | 1,2,3 |
| 0 | T0.2 casos b13-b19 + cols CSV + connect timeout + diagnóstico b7-rep1 | `casos` | — (solo bench.rs) |
| 0 | T4.1 peso del contexto con 41 tools | `contexto` | l1 (solo tools/list) |
| 1 | T1.1 regresión qa+live 41 tools | `regresion` | l1 |
| 1 | T1.2 fidelidad restore parcial (diff vacío) | `fidelidad` | l2 |
| 1 | T1.3 seguridad: guards/dry_run/flag raro/audit lote | `seguridad` | l3 |
| 2 | T2.1 destructivas full vs minimal (b7,b8,b14-b17) | `destructivas` | l1 |
| 2 | T2.2 lotes b6b vs b13 (1/14/50/100) | `lotes` | l2 |
| 2 | T2.3 latencia 0-200 + idle 60/900 + auto/teaspeak | `latencia` | l3 |
| 3 | T3.1 flood real + recuperación B | `flood` | l1 (tras T2.1) |
| 4 | T4.2 órdenes O1-O4 con IA real | orquestador | l2 |
| 5 | T5.1 revisión metodología+datos | `revisor` | — |
| 5 | T5.2 informe v2 + 7 correcciones al v1 | `informe` | docs/perf/ |

## Casos nuevos (T0.2)

| Caso | Qué mide |
|---|---|
| b13/b13s/b13l | perm_set_multi 14 / 1 / 50-100 entradas |
| b14/b14c | group_delete servidor / canal |
| b15 | perm_remove server_group |
| b16 | token_delete |
| b17 | server_edit (destructiva con pre-snapshot) |
| b18 | snapshot_restore real (latest) |
| b19 | ráfaga 20×channel_get (provocar flood) |

## Cierre por fase

* F0: 3 carriles arriba + tar replicado + interferencia < 5 % + tests perf-lab.
* F1: cero diffs tras restores (o cada diff documentado como bug con repro).
* F2: la regla `cmds × max(1/rate, RTT)` cuadra con error < 5 % o desviación explicada.
* F3: H3 y B verificados en vivo con serie temporal de current_rate.
* F4: reparto modelo/tools MEDIDO (no estimado).
* F5: `docs/perf/report-v2.md` + correcciones al v1.
