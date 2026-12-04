# Informe de rendimiento v2 — Bot Edicion MCP

> Estado: COMPLETO (Fases 0-5 de `plan-v2.md`). Ronda de validación de los
> arreglos A (pre-snapshot parcial), B (recuperación de rate) y C
> (`perm_set_multi`) + medición del lado del modelo con IA real. Todas las
> mediciones se hicieron en los carriles de bench (fixture `[mcp-test]`,
> jamás producción). Cifras = medición real, con la fuente entre
> paréntesis; nada estimado salvo lo marcado.
>
> Fuentes: `docs/perf/v2/{contexto,fidelidad,seguridad,o-orders}.md`,
> `docs/perf/raw/v2-results.csv` (101 filas, con las columnas nuevas
> `lane`/`client`/`err`), `docs/perf/raw/o-orders.tsv` y
> `docs/perf/raw/v2-perf.jsonl` (370 llamadas de toda la ronda).
> Las 7 correcciones al informe v1 están aplicadas en `docs/perf/report.md`,
> marcadas con `<!-- (corregido v2: …) -->`.

## 1. Resumen ejecutivo

**"¿Por qué tarda una orden?" — respuesta final, con las dos mitades MEDIDAS:**

| Mitad | Dato medido | Peso del wall |
|---|---|---|
| **El modelo pensando** | 12 órdenes con IA real (O1-O4 × 3, `o-orders.tsv`): el modelo ocupa **60-95 % del wall** según la orden. O1: **47 s de modelo vs 1,7 s de tools**; O4-rep3: **360 s de wall con UNA sola llamada de 1 ms** (turno patológico) | **60-95 %** |
| **Las tools esperando al servidor** | Destructivas: pre-snapshot full = **118,5-119,3 s** vs minimal **1,25-2,25 s** (**53-79×**; T2.1). Multi-comando: **750 ms por entrada** = 3 cmds × 250 ms de rate 4 (T2.2). El RTT sólo manda a rate ≥ 20 (T2.3) | el resto |

Conclusiones de la ronda:

* **El contexto real por turno SIGUE SIN MEDIRSE**: las 41 tools pesan
  108.470 B (≈ 28 K tokens por la regla /4), pero esa cifra de bytes no se
  ha traducido a tokens medidos: `o-orders.tsv` reporta `tokens_in = 0` en
  las 12 órdenes (el proveedor no reporta la entrada en ese modo) y la
  cifra de 5.845 tokens de UNA sonda aislada no es verificable frente al
  contexto completo (implicaría ~19 B/token sobre 108 KB, frente a ~3-4
  típico; posiblemente era sólo la parte no cacheada) — se retira. El
  recuento correcto requiere un modo de reporte que incluya la entrada
  (tokens de cache incluidos). Lo medido sí es el **número de turnos**
  y el nivel de razonamiento (1,5-16,7 K tokens de razonamiento por orden).
* **Rate 10-20 es seguro con el bot admin**: `Server Admin` lleva
  `b_client_ignore_antiflood=1` → 0 floods en todas las corridas del bot
  (incluidas una ráfaga de 20 `channel_get` y un snapshot de 470 cmds a
  rate 20; el ÚNICO flood de la ronda se provocó a propósito sin el
  permiso). Sin el permiso, 2 cmds bastan para flood → el rate cae a la
  mitad al instante (§3.4; la recuperación gradual de B **no se observó
  en vivo** — ver §3.4). Con RTT 100 ms el techo
  efectivo es ~10 cmd/s.
* **`minimal` es seguro y exacto**: el restore del pre-snapshot parcial
  reprodujo la rebanada idéntica en las 4 ops probadas (diffs vacíos) y los
  cambios ajenos sobreviven. Excepción: `token_delete` NO es reversible
  (nadie captura tokens) — §5.
* **Regresión limpia**: 1.041 tests live OK (1.040 + `cli_live` 1/1 contra
  fixture virgen; el fallo previo era ambiental, ver §5).

## 2. Qué se validó

| Área | Veredicto | Evidencia |
|---|---|---|
| **Fidelidad del restore parcial** (minimal) | ✅ EXACTO en las 4 ops rebanadas (group_remove_client, perm_remove, channel_delete force con subcanal, group_delete): diff ANTES/DESPUÉS **vacío**, cambios ajenos intactos (caso A), plan de sólo la rebanada incluso restaurando un snapshot FULL (caso D) | `v2/fidelidad.md` |
| `token_delete` | ❌ **NO reversible**: los snapshots no tienen sección de privilege keys; el restore ejecuta "no changes" y ni restore ni diff avisan | `fidelidad.md` §1.5 |
| `server_edit` | ⚠️ **Sin cobertura en el lab**: G5 la bloquea entera en modo test (whitelist primero, luego G5). Indicio favorable indirecto: los snapshots sí capturan `server.properties` | `fidelidad.md` §1.6 |
| **Seguridad** (guards/dry_run/flag) | ✅ Segura: 5 bloqueos con **0 snapshots escritos** y audit `Err`; `dry_run` con 0 efectos (pero **no audita**, H3); flag fail-safe (`MINIMAL`/vacío → full, fallback al lado seguro); `perm_set_multi` con fallo parcial contenido (`count_ok:1, count_failed:2`, UNA línea de audit `batch_partial`, entrada válida aplicada) | `v2/seguridad.md` |
| **Regresión** (41 tools) | ✅ 1.041 tests live OK; el fallo previo de `cli_live` era ambiental (test de enrol no idempotente tras manipular el fixture) | commit `0dbdd79` |
| **Flood** | ✅ Verificado EN VIVO con flood real y serie temporal de `current_rate`: caída 20→10 sí (§3.4). ⚠️ **Recuperación B NO verificada en vivo**: la observación de vuelta a 20 provino de una RECONEXIÓN tras idle (`was_disconnected: true`), no de la recuperación — pendiente | `v2-perf.jsonl`, `v2-results.csv` |

Hallazgos menores de seguridad (no rompen nada): H1 — en modo test G5
precede a G1/G2 (la op queda bloqueada igual); H2 — los errores de
resolución/validación (nombre ambiguo, clave fuera de whitelist) no dejan
línea de audit; H3 — `dry_run:true` no se audita. Fuente: `seguridad.md`.

## 3. Mediciones v2

### 3.1 Destructivas full vs minimal (T2.1: tamaño L, rate 4, RTT 0)

Fuente: `v2-results.csv`, labels `v2-full-rate4-lat0` (1 corrida por caso)
y `v2-minimal-rate4-lat0` (mediana de 3).

| Caso | full | minimal | Mejora |
|---|---|---|---|
| b7 `group_remove_client` | 119,0 s (rep única; falló en el seed, ver §5) | **2,25 s** | **53×** |
| b8 `channel_delete` | 118,8 s | **1,51 s** | **79×** |
| b14 `group_delete` (server) | 119,3 s | **2,25 s** | **53×** |
| b14c `group_delete` (canal) | 119,0 s | **2,00 s** | **60×** |
| b15 `perm_remove` | 118,5 s | **1,75 s** | **68×** |
| b16 `token_delete` | (sin baseline: la siembra `token_create` fue bloqueada por G5) | **1,25 s** | — |

En minimal las 18 llamadas (6 casos × 3 reps) suman **33,0 s** de pared; la
ventana completa de la corrida (incluida la re-siembra entre casos) fue de
~52 s. En full, los 5 casos con baseline suman ~475 s.

### 3.2 Lotes: `perm_set` × N vs `perm_set_multi` (T2.2: rate 4, RTT 0)

Fuente: `v2-results.csv`, label `v2-lotes-rate4-lat0` (mediana de 3).

| Caso | Llamadas | Wall | Por entrada |
|---|---|---|---|
| b6b: 14 × `perm_set` | 14 | 10,5 s | 750 ms |
| b13: `perm_set_multi`, 14 entradas | **1** | 10,5 s | 750 ms |
| b13s: `perm_set_multi`, 1 entrada | 1 | 0,75 s | 750 ms |
| b13l: `perm_set_multi`, 35 entradas | 1 | 26,2 s | 750 ms |

**Lectura**: son 3 cmds por entrada × 250 ms de rate. En tiempo de TOOL
b13 == b6b: la tool nueva no hace el servidor más rápido — la ganancia es
de TURNOS de modelo (1 en vez de 14; y el modelo la adopta solo, §4).

### 3.3 Latencia, idle y modo de handshake (T2.3: rate 20)

Fuente: `v2-results.csv`, labels `v2-rate20-lat*` / `v2-idle60-rate4` /
`v2-mode-*` (mediana de 3).

| RTT | b3 (1 cmd) | Por comando | b13s (3 cmds) |
|---|---|---|---|
| 0 ms | 2 ms | ~50 ms (manda el rate) | 150 ms |
| 40 ms | 43 ms | ~50 ms (manda el rate) | 127 ms |
| 100 ms | 103 ms | 103 ms (manda el RTT) | 307 ms |
| 200 ms | 203 ms | 203 ms | 607 ms |

La regla `wall ≈ cmds × max(1/rate, RTT)` sigue cuadrando: a rate 20
(50 ms/cmd) el RTT ≥ 50 toma el mando, y **a RTT 100 el techo efectivo es
~10 cmd/s**.

| Métrica | Valor | Fuente |
|---|---|---|
| Reconexión tras idle 60 s | **1,68 s** (1 reconexión, b10) | CSV `v2-idle60-rate4` |
| `client_mode` auto vs teaspeak | 1,64 vs 1,63 s (empate técnico) | CSV `v2-mode-auto` / `v2-mode-teaspeak` |
| Conexión fría a RTT 100 | 2,65-2,67 s (b1_connect_cold) | CSV `v2-rate20-lat100` |

### 3.4 Flood real y recuperación B (Fase 3)

Fuente: `v2-perf.jsonl` + `v2-results.csv` (`v2-flood-*`).

| Paso | Resultado |
|---|---|
| b19: ráfaga de 20 × `channel_get` a rate 20 (bot admin) | **0 floods**, rate 20 constante |
| Snapshot full a rate 20 (470 cmds) | **0 floods** |
| Sin `b_client_ignore_antiflood`: 2 cmds | **flood (id 3331) → rate 20→10 al instante (verificado en vivo)** |
| Recuperación B | ⚠️ **NO verificada en vivo**: el flood (id 3331) dejó el rate en 10; la SIGUIENTE observación con rate 20 (66 s después, tool `server_info`) tiene `was_disconnected: true` y wall 1,68 s = una RECONEXIÓN: el idle de 60 s cerró la conexión y la nueva conexión creó un RateLimiter fresco a 20. La recuperación gradual de B (commit `317f4a2`, +25 % del rate base por escalón tras 30 s sin floods) sólo está cubierta por los tests sintéticos — prueba en vivo pendiente (idle desactivado) |

El bot admin es inmune (`Server Admin` lleva `b_client_ignore_antiflood=1`):
por eso ambas rondas con el editor no vieron ni un flood. El flood real se
provocó con un cliente SIN el permiso.

### 3.5 Contexto de tools (T4.1: 41 tools)

Fuente: `v2/contexto.md` (sólo `initialize` + `tools/list` sobre el carril).

| Métrica | Ronda 1 | Ronda 2 |
|---|---|---|
| Tools | 40 | **41** (+`perm_set_multi`) |
| `tools/list` | 102.481 B | **108.470 B** (+5.989 B, +5,85 %) |
| `instructions` | 4.749 B | 4.814 B |
| Contexto por turno (≈ tokens por bytes, /4) | ≈ 26,8 K | ≈ 28,3 K (**real SIN MEDIR**: `tokens_in = 0`; ver §4) |

Pesos: top 10 tools = 57.113 B (**52,1 %** del total); `probe_run` 18.807 B
(17 %, casi todo su `inputSchema` de 14,4 KB); `perm_set_multi` 6.033 B
(3ª). La duplicación EN/ES es el **51,7 %** de las 17.214 B de descripciones
(~2,2 K tokens); los `outputSchema` de lectura suman ~24 KB.

## 4. El lado del modelo, medido (T4.2: O1-O4 × 3)

Fuente: `o-orders.tsv` + `v2/o-orders.md`. 12 órdenes reales con
`opencode run`, MCP de bench aislado (producción nunca tocada), wall por
orden y tiempo de tools reconstruido de `perf.jsonl` por ventanas.

| Orden | Wall (mediana) | Tools | Modelo | Llamadas |
|---|---|---|---|---|
| O1 topic de un canal | 49 s | 1,7 s | **47 s** | 5-6 |
| O2 2 perms × 5 grupos | 83 s | 36 s | ~46 s | 10 |
| O3 grupo + 3 canales + perms | 206 s | 37-84 s | 93-170 s | 10-16 |
| O4 pregunta de permisos (probe) | 328 s | 36-80 s | **196-360 s** | 8-12 |

Lecturas con implicaciones:

1. **El modelo es el 60-95 % del wall**. Extremos: O4-rep3 = 360 s de wall
   con UNA llamada de 1 ms; O1 = 47 s de modelo contra 1,7 s de tools.
2. **`perm_set_multi` se adoptó sola**: el modelo la eligió en las 3 reps
   de O2 y en O3, sin pedírselo. El patrón v1 de 437 `perm_set`
   individuales en producción queda obsoleto con la tool nueva.
3. **Contexto real por turno SIN MEDIR**: `tokens_in = 0` en las 12 órdenes
   (`o-orders.tsv` — el proveedor no reporta la entrada en ese modo). La
   cifra de 5.845 tokens de una sonda aislada no es verificable y se
   retira; el recuento correcto requiere un modo de reporte que incluya
   la entrada (tokens de cache incluidos). La estimación v1 por bytes
   (~28 K) sigue siendo la referencia disponible.
4. El razonamiento cuesta 1,5-16,7 K tokens por orden según complejidad
   (`o-orders.tsv`, `tokens_reason`).
5. El flujo prescripto de las instrucciones (status → estado → ejecutar →
   verificar → disconnect) añade ~2 llamadas; la verificación
   post-escritura del modelo (5 × `perm_list` en O2, ~6 s) son turnos más.
6. Dentro del tiempo de tool domina `group_list` (19 s, 87 cmds de
   descubrimiento por orden): optimizable con cache/omitir conteos.

**Implicación para D** (idioma único): el ahorro objetivo serían ~2,2 K
tokens de descripciones, pero sobre un contexto real por turno DESCONOCIDO
(`tokens_in = 0`; la estimación por bytes de ~28 K sigue siendo la
referencia disponible, con la salvedad de que podría estar sobreestimada
por la densidad del JSON) — el ahorro en tokens es DESCONOCIDO; lo que
sí baja es la latencia del primer token y el peso del contexto.
**La palanca mayor del lado modelo es el NÚMERO de turnos y el nivel
de razonamiento** (instrucciones más cortas, menos pasos prescriptos,
batch de verificación).

## 5. Hallazgos nuevos de la ronda 2

1. **El bot admin es inmune al antiflood** (`v2-perf.jsonl`): `Server Admin`
   lleva `b_client_ignore_antiflood=1` — 0 floods en ambas rondas pese a
   rate 20 y ráfagas. Sin el permiso, 2 cmds disparan el flood y el rate
   cae a la mitad al instante. Consecuencia práctica: subir el rate es
   seguro PARA EL BOT; la protección del servidor manda para el resto de
   clientes.
2. **El pre-snapshot del PROPIO restore es siempre FULL** (`fidelidad.md`
   §2.4): los `auto-*` que escribe `snapshot_restore` pesan 304-306 KB
   también en modo minimal, y el restore cuesta ~235 s / ~940 cmds en ambos
   modos (234,2 s con 938 cmds el del parcial; 236,4 s el del caso D).
   Minimal acelera la destructiva (~95×: 118,98 s → 1,25 s) pero NO el
   restore posterior.
3. **El test de enrol no es idempotente** (commit `0dbdd79`): el fallo
   previo de `cli_live` era ambiental — el test e2e de enrolamiento falla
   tras manipular el fixture. Los tests live presuponen el perfil enrolado:
   un `ts-reset` los rompe (2568 hasta re-enrolar).
4. **b16 y G5** (`v2-results.csv` col `err`): la siembra de b16 en modo
   full fue bloqueada por G5 (`token_create` con descripción sin prefijo
   `[mcp-test]`) → b16 se quedó sin baseline full en esa corrida; y
   `server_edit` queda sin cobertura de fidelidad en el laboratorio (G5 la
   bloquea entera en modo test; la validación de claves corre ANTES que el
   guard).
5. **b7 / error 531** (`v2-results.csv`, columna `err`): los 2 fallos de b7
   de la matriz v1 fueron del SEED del caso — `group_add_client` sobre un
   cliente ya miembro → 531 "already member" —, no del producto. La
   columna `err` nueva lo deja confirmado por datos.
6. **Método — lanes y estados**: `docker compose` no reenvía las envs del
   shell (hay que pasarlas con `-e`); el flag pre-snapshot es case-sensitive
   con fallback SEGURO a full (`MINIMAL` → full, "" → full; `seguridad.md`
   §3); el `session_id` del `perf.jsonl` es efímero por petición (MCP
   stateless) — las ventanas de las órdenes se reconstruyeron por
   timestamps (`o-orders.md`); el diff full↔parcial lee las secciones que
   el parcial no captura como BORRADAS (artefacto, caso C) y «latest» tras
   una op resuelve al PARCIAL, no a la foto full previa (caso B).

## 6. Guía de activación en producción (actualizada v2)

1. **Hoy, sólo config del perfil**:
   * `rate_limit_cmds_per_sec = 10-20`: destructivas de ~119 s a ~24 s
     (rate 20, RTT 0). **Observación v2**: a RTT 100 ms el techo efectivo
     es **~10 cmd/s** (por comando rige `max(1/rate, RTT)` = 103 ms/cmd a
     rate 20; §3.3). Con RTT de producción desconocido, **10 es el valor
     robusto**.
   * `BOT_EDICION_IDLE_SECS=900`: evita pagar la reconexión de 1,68 s
     (b10) en cada orden esporádica.
   * `client_mode = "teaspeak"`: empate técnico con `auto` (1,63 vs
     1,64 s); fija el handshake y elimina la negociación.
   * **Flood (verificado en vivo)**: con el bot admin (ignore_antiflood=1),
     0 floods a rate 20 en todas las corridas. Si el bot NO tuviera el
     permiso, un flood baja el rate 20→10 al instante (verificado en vivo).
     La recuperación gradual de B (escalones de +25 % tras 30 s sin floods)
     **no se ha observado en vivo**: la única observación de vuelta a 20
     tras el flood provino de una RECONEXIÓN tras idle (`was_disconnected:
     true`), no de la recuperación — pendiente de prueba en vivo (con el
     idle desactivado). No subir de 10 sin confirmar el permiso.
2. **Tras actualizar el bot**: `BOT_EDICION_PRESNAPSHOT=minimal` →
   destructivas de ~119 s a **1,25-2,25 s (53-79×)**. Fail-safe verificado:
   sólo el valor exacto `minimal` activa; `MINIMAL` y vacío caen a full.
3. **`perm_set_multi` para lotes**: ya no hace falta enseñarla — el modelo
   la adoptó solo (3/3 en O2, y en O3). El tiempo de tool no baja
   (750 ms/entrada a rate 4, igual que N llamadas): la ganancia es de
   turnos de modelo (1 en vez de N).
4. **Ojo al restaurar**: `snapshot_restore` paga su propio pre-snapshot
   FULL (~235 s a rate 4) en AMBOS modos (§5.2): minimal acelera la
   destructiva, no el restore.

## 7. Qué queda

| Pendiente | Detalle y evidencia | Ganancia |
|---|---|---|
| **D — idioma único** | Duplicación ES = 51,7 % de las descripciones (~2,2 K tokens; `contexto.md`). El contexto real por turno SIGUE SIN MEDIRSE (`tokens_in = 0`): la estimación por bytes de ~28 K sigue siendo la referencia disponible (posiblemente sobreestimada por la densidad del JSON) — ahorro en tokens DESCONOCIDO, pero baja latencia del primer token y coste | latencia + coste |
| **Guards ANTES de capturar** | Las ops bloqueadas pagaron la captura full ENTERA sin escribir snapshot: 117,5 s (`group_delete`), 116,5 s (`channel_delete`), 116,8 s (`server_edit`), 118,0 s (`group_remove_client`) — todas `err` en `v2-perf.jsonl` con ~470 cmds y 0 snapshots escritos (`seguridad.md`: 402→402). Mover el guard antes de `capture()` ahorra ese coste en cada rechazo | ~2 min por op bloqueada (~3,5 min est. en prod) |
| **Comandos en paralelo** | Hoy van en serie: a RTT 100 subir el rate de 10 a 20 no da nada (103 ms/cmd; §3.3). Con envío paralelo el techo vuelve a ser el rate | 2×+ con RTT real |
| **`token_delete` reversible (o avisar)** | Los snapshots no capturan privilege keys (`fidelidad.md` §1.5, con repro exacta): el restore ejecuta "no changes", el token no vuelve y ni restore ni diff avisan; el mensaje "snapshot_restore is the way back" es falso para esta op. Mínimo: avisarlo en la respuesta de `token_delete` | seguridad/UX |
| **Audit de dry_run y de errores de resolución** | `dry_run:true` no deja línea de audit (H3); los errores de resolución/validación (nombre ambiguo, whitelist) tampoco (H2) — sin efectos, pero sin traza (`seguridad.md`) | trazabilidad |

Menores: cobertura de fidelidad de `server_edit` (requiere un carril sin
modo test o fixture con prefijos); `group_list` barato (cache/omitir
conteos: 19 s y 87 cmds de descubrimiento por orden, `o-orders.md`).

## 8. Ronda v3 — mejoras adicionales (sin commit: working tree)

Ola de mejoras posterior a la v2, medida en el carril l1 (mismo método).
Cambios: restore barato para parciales, aviso correcto del restore parcial,
diff full↔parcial sin artefacto, pausa de 60 s por flood ban (3331),
`token_delete` sin pre-snapshot + aviso de irreversibilidad,
`perm_set`/`perm_set_multi` con resolución única y estado resultante,
`group_list` sin conteos por defecto, e instrucciones de flujo mínimo.

### 8.1 Mediciones en vivo (carril l1, tamaño L, rate 4)

| Prueba | Antes (v2) | Ahora (v3) | Mejora |
|---|---|---|---|
| Restore de un parcial | ~234 s (938 cmds) | **3,48 s (14 cmds)** | **67×** |
| `group_list` default | 19 s (87 cmds) | **0,22 s (1 cmd)** | **86×** |
| `token_delete` | pre-snapshot inútil + promesa falsa de restore | **0 snapshots + aviso IRREVERSIBLE** | — |
| Diff full↔parcial | «80 removed» (artefacto) | **sólo la rebanada + warning del lift** | — |
| O1 (topic) con IA | 40-56 s, 5-6 llamadas | **21,8 s, 4 llamadas** (sin connection_status/verificación/disconnect) | ~2× |
| Pausa por flood ban (3331) | — | **retención de 60 s observada** (2 veces) | — |
| Recuperación del rate (B) | sin verificar | **VERIFICADA en vivo**: flood t0 → ban hasta t0+60 (llamada retenida) → silencio 30 s → rate 10→20 en t0+98 | — |

`perm_set_multi` con 14 entradas: 43 cmds en **modo test** (el +14 es el
chequeo G5 de prefijo por escritura — sólo corre con TEST_MODE=1); en
producción son 29 (1 lista compartida + 14 pre-lecturas + 14 escrituras).
La salida ahora trae el estado resultante por entrada (el modelo no
necesita verificar con `perm_list`).

### 8.2 Regresión (con las mejoras v3)

live OK: bed-conn 129 · bed-core 449 · bot-edicion todas las suites.
Los dos fallos del recorrido fueron AMBIENTALES (enrolamiento del perfil
local perdido tras un ts-reset mío; fila zombi del editor de la era
matriz — se resolvieron re-enrolando y borrando la fila), cero
regresiones de código. Nota operativa: los tests live presuponen el
fixture enrolado y un único editor.

### 8.3 Incidentes de método documentados

- El antiflood del fixture quedó envenenado tras las pruebas de flood:
  la "restauración" del permiso fallaba por un nombre de parámetro
  erróneo (`permsvalue` vs `permvalue`) que los wrappers de query se
  tragaban. Lección: verificar SIEMPRE el efecto (re-leer), no confiar
  en el ok del comando.
- `clientdbfind` con un patrón con espacios tumbó el virtual server del
  fixture (bug de TeaSpeak); revivió con un restart (los datos persisten).
