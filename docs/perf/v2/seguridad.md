# Fase 1 · Seguridad: guards (G1–G5), dry_run y valores raros del flag pre-snapshot

Fecha: 2026-11-30 · Carril l1 (`http://127.0.0.1:8766/mcp`), `BOT_EDICION_TEST_MODE=1`,
fixture con datos sintéticos `[mcp-test] bench-*` (más residuo `fidel-*` del agente de
fidelidad, ignorado). Método: `scripts/lane.sh l1 call` (verificado: `isError` ⇒ exit 1)
+ conteo de `auto-*.json` en `.bench-data/l1/bot-edicion/profiles/local/snapshots/`
+ `audit.jsonl`. Producción no tocada.

Estado de partida: **398** auto-snapshots (438 ficheros incluyen snapshots manuales),
audit en línea **1271**. Estado final: 402 auto-snapshots (+4 pre-snapshots reales del
test del flag), audit 1285 líneas (+14). Flag restaurado a `BOT_EDICION_PRESNAPSHOT=full`
(verificado con `docker inspect`), membresía `bench-grp-02`/`bench-user-002` restaurada.

Datos usados: canal por defecto `[cspacer04]Default Channel` (cid 4, `default_channel:
true`), `Server Admin` = sgid 9 (normal; sgid 3 es el template), editor = cldbid 4
(conectado), `bench-grp-02` = sgid 16, `bench-grp-04` = sgid 18, `bench-user-002` = cldbid 11.

## 1. Ops bloqueadas NO dejan snapshot

Resultado global: **0 auto-snapshots nuevos en los 5 bloqueos** (398 → 398 en todos) y
**línea de audit `Err` en cada bloqueo** (salvo los errores de validación previos, ver
hallazgo H2).

| # | Caso | Guard esperado | Obtenido | auto-snapshots | Audit |
|---|---|---|---|---|---|
| 1a | `group_delete` «Server Admin» (sgid 9, `force:true`) | G2 | **G5** (prefijo test) | 398 → 398 | `Err tool_error` |
| 1b | `perm_set` target `server_group` «Server Admin» | G2 | **G5** (prefijo test) | 398 → 398 | `Err tool_error` |
| 1c | `perm_set` target `client` = editor (cldbid 4) | G3 | **G3** ✅ | 398 → 398 | `Err tool_error` |
| 1d | `channel_delete` canal por defecto (cid 4) | G1 | **G5** (prefijo test) | 398 → 398 | `Err tool_error` |
| 1e | `probe_run` con `as_server_groups:[3]` | G4 | **G4** ✅ | 398 → 398 | `Err` código `G4` |

Mensajes exactos:

- 1a: `blocked by guard G5: group 'Server Admin' does not start with the test prefix
  '[mcp-test]' (G5: test mode only allows changes on '[mcp-test] …' test entities)`
- 1b: ídem con `server group 'Server Admin'`.
- 1c: `blocked by guard G3: target is the editor itself (cldbid 4): its direct client
  permissions must never be touched (G3: the editor must not lose access)`
- 1d: `blocked by guard G5: channel '[cspacer04]Default Channel' does not start with
  the test prefix '[mcp-test]' (…)`
- 1e: `probe cannot receive protected server group sgid 3 (G4: probes —actor or
  target— never receive protected groups; use normal test groups)`; el audit registra
  literalmente `"outcome":{"Err":{"code":"G4",…}}` y NO conecta ninguna probe
  (0 entradas TESTER en `probes_state.json`).

Fragamento de audit (1c, compacto): `{"arguments":{"count":1,"names":
["i_channel_join_power"],"target":{"client":{"client":"4"}}},"commands":[],
"outcome":{"Err":{"code":"tool_error","message":"server error: blocked by guard G3: …"}},
"tool":"perm_set"}`.

### Hallazgos de este bloque

- **H1 — orden de guards**: en modo test **G5 precede a G1 y a G2** (el objetivo no
  lleva prefijo `[mcp-test]`, así que el rechazo es por prefijo antes de llegar al
  guard estructural). El efecto de seguridad exigido se cumple igual: op bloqueada,
  0 auto-snapshots, audit `Err`. G1 y G2 «puros» quedan enmascarados por G5 en el
  carril (no es observable directo aquí; ver §6).
- **H2 — errores de resolución/validación no se auditan**: (a) el nombre
  `Server Admin` es **ambiguo** (sgid=3 template + sgid=9 normal) y falla ANTES del
  guard con `ambiguous: server group 'Server Admin' matches 2 candidate(s)`; (b) el
  primer intento de `server_edit` con clave fuera de whitelist (§5) tampoco auditó.
  En ambos casos: sin snapshot (correcto) pero también **sin línea de audit** — la
  traza de estos intentos sólo existe en el transcript del agente, no en el audit.
- (de 1c) G3 sí se audita y se dispara con cldbid, uid o nickname.

## 2. dry_run no escribe NADA

`group_remove_client {"dry_run":true,"group":"16","client":"11"}` sobre datos reales
(después de un `snapshot_create` manual de base):

- Respuesta: `executed:false`, `note: "DRY-RUN: NOTHING was executed and NO snapshot
  was written; …"`, con `preview` completo (`op`, `sgid:16`, `cldbid:11`, `warning`).
- auto-snapshots: 398 → 398 (el manual nunca es `auto-*`).
- El server NO cambió: `group_members` de sgid 16 antes y después = **17 miembros**,
  mismos cldbid (11, 12, 43, 45, 75…).
- Contraste en audit: las ejecuciones REALES de `group_remove_client` sí se auditan
  (`"dry_run":null … "outcome":"Ok"`, 4 líneas en esta sesión); la llamada con
  `dry_run:true` no dejó línea.

- **H3 — `dry_run:true` NO se audita**: 0 líneas con `"dry_run":true` en las 1285 del
  audit (sólo `"dry_run":null` ×408 y `"dry_run":false` ×7). El brief esperaba que el
  audit registrara la llamada; el comportamiento real es que dry-run no se audita.
  Defensible (no tiene efectos), pero es una desviación del esperado y reduce la
  trazabilidad de los previews.

## 3. Valores raros del flag (`LANE_PRESNAPSHOT` → `BOT_EDICION_PRESNAPSHOT`)

Procedimiento por valor: `docker compose -f bench-lane.yml up -d` recrea el mcp
(~30 s; primera llamada reconecta), luego UNA `group_remove_client` real sobre
`bench-grp-02`/`bench-user-002` (re-añadido entre valores con `group_add_client`) y
examen del `auto-*` nuevo.

| # | Valor en compose | Env contenedor | auto-snapshot | Tamaño | `scope` | Veredicto |
|---|---|---|---|---|---|---|
| 3a | `MINIMAL` (mayúsculas) | `MINIMAL` → **cae a full** | `auto-1796078348089-0.json` | **306.152 B** | `null` | fallback seguro a FULL ✅ |
| 3b | `""` (vacío) | `full` (default `${VAR:-full}`) | `auto-1796078515216-0.json` | **306.152 B** | `null` | full ✅ |
| 3c | `minimal` (correcto) | `minimal` | `auto-1796078540795-0.json` | **2.592 B** | `"minimal:group_remove_client"` | parcial ✅ (control) |
| 3d | `full` (restaurado) | `full` | `auto-1796078685616-0.json` | **306.152 B** | `null` | full ✅ |

- El full tiene estructura completa (82 canales, 44 server_groups, assignments,
  client_perms, channel_client_perms, `scope: null`); el minimal guarda la misma
  forma con `scope` y pesa **118× menos** (2.592 B vs 306.152 B).
- Fallback por mayúsculas: `MINIMAL` no matchea el parseo (case-sensitive) y el
  resultado es full — **el lado seguro** (nunca menos snapshot del pedido).
- Respuesta de una destructiva real: `auto_snapshot: "auto-…json"`,
  `executed: true`, nota bilingüe de que el pre-snapshot se escribió ANTES.

## 4. `perm_set_multi` con fallos parciales

Lote de 3 entradas: (1) válida `bench-grp-04` (sgid 18) `i_channel_join_power=10`;
(2) grupo protegido «Server Admin»; (3) permiso inexistente `i_no_existe_xyz`.

- Respuesta: **`count_ok:1, count_failed:2`**, `summary: "3 entries: 1 applied,
  2 failed"`, nota «the failed entries did NOT abort the batch».
- Errores por entrada, cada una con su causa:
  - (2) primera pasada con el NOMBRE: `ambiguous: server group 'Server Admin' matches
    2 candidate(s): sgid=3 'Server Admin'; sgid=9 'Server Admin'` (H2). Reintento con
    sgid 9 → `blocked by guard G5: server group 'Server Admin' does not start with
    the test prefix '[mcp-test]' …` (G5 enmascara G2 dentro del lote, igual que §1).
  - (3) `invalid input: entry #0: unknown permission 'i_no_existe_xyz'`.
- **Audit: UNA sola línea** con el fallo parcial:
  `"arguments":{"entries":3,"failed":2,"ok":1,"rows":[…]}, "outcome":{"Err":
  {"code":"batch_partial","message":"3 entradas: 2 fallaron"}}, "tool":"perm_set_multi"`.
- La entrada válida SÍ aplicó: `perm_list` de sgid 18 pasó de
  `[b_group_is_permanent=1]` a `[b_group_is_permanent=1, i_channel_join_power=10]`
  (restaurado a 10 tras el reintento, que la había dejado en 11).
- Sin auto-snapshots en todo el bloque (402 → 402): `perm_set_multi` no es
  destructiva y no pre-snapshottea ni con fallo parcial.

## 5. B17 en modo test (`server_edit`)

Dos capas, ambas bloqueando:

1. **Whitelist de claves (antes de G5)**: `virtualserver_hostbanner_url` NO es clave
   soportada → `invalid input: unknown server_edit key 'virtualserver_hostbanner_url';
   supported keys: virtualserver_name, virtualserver_welcomemessage,
   virtualserver_hostmessage, virtualserver_maxclients, virtualserver_password,
   virtualserver_default_servergroup, virtualserver_default_server_group,
   virtualserver_default_channelgroup, virtualserver_default_channel_group,
   virtualserver_default_channeladmingroup, virtualserver_default_channel_admin_group,
   virtualserver_needed_identity_security_level`. Sin snapshot y **sin audit** (H2).
2. **G5 con clave whitelisteada** (`virtualserver_name:"seg-test-b17"`):
   `blocked by guard G5: server_edit is blocked entirely in test mode (G5):
   server-level properties are not '[mcp-test] …' test entities` — audit
   `Err tool_error`, 402 → 402 snapshots. Confirmado además con `server_info`:
   el nombre del server sigue siendo `Another TeaSpeak server software user`
   (nada aplicó). Coincide con lo reportado por fidelidad (§1.6 de su informe).

## 6. VEREDICTO

**Guards y flag seguros**, con 3 hallazgos menores (ninguno rompe la seguridad, todos
reproducibles):

| Hallazgo | Impacto | Reproducción |
|---|---|---|
| H1: G5 precede a G1/G2 en modo test | Ninguno para seguridad: la op queda bloqueada igual; G1/G2 puros no son observables en el carril | §1a/1b/1d |
| H2: errores de resolución/validación (ambiguo, whitelist) no auditan ni snapshottean | Sin snapshot (correcto); falta la línea de audit del intento | §1a nombre, §5.1 |
| H3: `dry_run:true` no se audita | Sin efectos (correcto); el brief esperaba línea de audit con `dry_run` | §2 |

Base del veredicto: 5 bloqueos con **0 auto-snapshots nuevos y audit `Err`** (G3 y G4
con mensaje exacto esperado); `dry_run` con **0 escrituras y server intacto**; flag con
**fallback siempre hacia full** (`MINIMAL`→full, vacío→full) y `minimal` correcto
funcionando (2.592 B, `scope:"minimal:group_remove_client"`); `perm_set_multi` con
**fallo parcial contenido** (`count_ok:1, count_failed:2`, una sola línea de audit
`batch_partial`, entrada válida aplicada); B17 bloqueada en sus dos capas.

Limitaciones: en el carril (TEST_MODE=1) no es posible ejercitar G1/G2 «puros» —
G5 enmascara; si el plan quiere esa prueba, necesita un fixture cuyo canal por defecto
y grupos protegidos lleven prefijo `[mcp-test]`, o un carril sin modo test.
