# Fase 1 · Fidelidad del restore del pre-snapshot PARCIAL (minimal)

Fecha: 2026-11-30 · Carril l1 (`http://127.0.0.1:8766/mcp`), datos L sembrados
(80 canales, 43 grupos, 274 clientes `[mcp-test] bench-*`), servidor recreado con
`LANE_PRESNAPSHOT=minimal` salvo el caso D (modo full).

Método por operación destructiva: setup → foto full ANTES (`snapshot_create`) → op
destructiva (anota su `auto_snapshot` parcial) → `snapshot_restore` del parcial → foto
full DESPUÉS → `snapshot_diff` ANTES/DESPUÉS debe estar vacío + verificación puntual
de la rebanada. Todas las llamadas vía `scripts/lane.sh l1 call` (jamás producción).

## 1. Tabla por operación

| Op | Rebanada revertida | Daño colateral | Diff ANTES/DESPUÉS | Evidencia |
|---|---|---|---|---|
| group_remove_client | ✅ | ninguno | **vacío** (`no changes`, todo 0) | §1.1 |
| perm_remove | ✅ (1er intento con foto ANTES mal ordenada; repetido limpio) | ninguno | **vacío** en la repetición limpia | §1.2 |
| channel_delete force (+ caso A) | ✅ (cids 81/82, padres y topics idénticos) | ninguno; cambio ajeno SOBREVIVE | sólo el cambio ajeno (`server_groups changed=1`), canales {0,0,0} | §1.3 |
| group_delete (+ caso B) | ✅ (grupo de vuelta; sgid cambia 60→61) | ninguno | **vacío** (`no changes`) | §1.4 |
| token_delete | ❌ **NO reversible** (los snapshots no capturan tokens) | el token no vuelve y nadie lo avisa | vacío, PERO engañoso: los diffs tampoco ven tokens | §1.5 |
| server_edit | **BLOQUEADA** en lab (G5 prohíbe server_edit en modo test) | — | — | §1.6 |

Caso D (misma op en modo full): ✅ — ver §2.4.

### 1.1 group_remove_client (minimal)

Pre-estado: `[mcp-test] bench-grp-02` (sgid 16) tenía **17 miembros**, incluido
`cldbid 12` (`[mcp-test] bench-user-001`). El `group_add_client` del setup no hizo
falta: el cliente ya era miembro (error 531 «client is already a member of the
group»), que es la precondición pedida.

1. ANTES full: `1796073503715-0.json` (304.887 bytes; 80 canales, 43 grupos).
2. Op → ejecutada; `auto_snapshot: auto-1796073516034-1.json` (2.592 bytes),
   preview `{cldbid: 12, sgid: 16, op: group_remove_client}`.
3. Tras la op: `group_members` → **count 16** (cldbid 12 fuera).
4. Restore del parcial: plan = `server groups=1 (changed=1)`, resto 0 → sólo la
   rebanada (`destructive_steps: 0`). El restore (destructivo a su vez) escribió
   su propio pre-snapshot `auto-1796073637563-2.json` (304.797 bytes = FULL).
5. Tras el restore: **count 17**, cldbid 12 presente.
6. DESPUÉS full: `1796073937466-3.json` (304.887 bytes, idéntico tamaño).
7. `snapshot_diff(ANTES, DESPUÉS)` → `summary: "no changes"`, todas las cuentas 0.

**Coste (perf.jsonl del carril, rate 4 cmds/s):** restore parcial = 234.226 ms
(938 comandos, 232.706 ms de `rate_wait`); `snapshot_create` full = 115.520 ms
(466 comandos). El restore gastó ~2× un snapshot full: el cuello es el rate limit
del perfil, no el volumen de la rebanada (ver hallazgo de coste en §2.4).

### 1.2 perm_remove (minimal, orden correcto)

Setup ANTES de la foto (lección de la 1.1): `perm_set` sobre sgid 17
(`[mcp-test] bench-grp-03`) → `i_channel_join_power=25` (`applied: 1`).

1. ANTES full: `1796074618686-8.json` (304.959 bytes; grupo 17 con 2 permisos).
2. Op → `auto-1796074619927-9.json` (1.042 bytes), `removed: 1`.
3. Tras la op: `i_channel_join_power` **AUSENTE** (count 1).
4. Restore: plan = `server groups=1 (changed=1)`, resto 0 → sólo sgid 17.
5. Post-restore: `value=25, negated=false, skip=false` (count 2) — codificación
   idéntica a la del setup.
6. DESPUÉS full: `1796074971944-11.json` (304.959 bytes, mismo tamaño).
7. Diff ANTES/DESPUÉS → **`no changes`** (todas las cuentas 0).

Nota de método: en el primer intento de esta op el diff salió `server_groups
changed=1` — NO era un bug del restore: había tomado la foto ANTES antes del
setup `perm_set`, así que la DESPUÉS contenía legítimamente el permiso que el
restore devolvió. Con el orden correcto (setup → ANTES → op → restore →
DESPUÉS) el diff queda vacío. La verificación puntual ya era correcta también
en el 1er intento (value=25 vivo tras restore).

### 1.3 channel_delete force=true (minimal) + CASO A

1. Setup: `channel_create` → cid **81** `[mcp-test] fidel-ch-a` (raíz, topic
   `fidel-padre`) y cid **82** `[mcp-test] fidel-ch-b` (parent 81, topic
   `fidel-hijo`). Servidor con 82 canales. Foto ANTES: `1796075096434-12.json`.
2. Op → `auto-1796075097174-13.json` (1.880 bytes); `channel_list` post-op:
   80 canales, ni `fidel-ch-a` ni `fidel-ch-b` (el force borró también el subcanal).
3. **CASO A** — cambio ajeno ANTES de restaurar: `perm_set` sobre
   `[mcp-test] bench-grp-05` → `i_channel_join_power=7`.
4. Restore del parcial: plan = `channels=2 (added=2)`, todo lo demás 0 →
   sólo la rebanada.
5. Post-restore: cid **81** y cid **82** de vuelta, mismo cid, mismo parent
   (82 bajo 81) y mismos topics. Total: 82 canales.
6. CASO A verificado: `perm_list` de bench-grp-05 → **`i_channel_join_power=7`
   sigue ahí** (sobrevivió al restore).
7. DESPUÉS full: `1796075449695-15.json`. Diff ANTES/DESPUÉS:
   `channels {0,0,0}` (rebanada exacta) y `server_groups {changed: 1}` = el
   cambio ajeno. Render: `~ changed: [mcp-test] bench-grp-05 / perm added
   i_channel_join_power=7` — el diff contiene SOLO el cambio ajeno, cero
   reversión de más.

**CASO A: PASS** — el restore parcial no deshace (ni toca) cambios ajenos a su
rebanada.

### 1.4 group_delete (minimal) + CASO B

1. Setup: `group_create` → `[mcp-test] fidel-grp-x`, **sgid 60** (type 1,
   `copied_from: null`). Foto ANTES: `1796075586187-16.json` (44 grupos).
2. Op `group_delete force=false` → `auto-1796075587927-17.json` (1.054 bytes),
   `deleted: true, id: 60`. `group_list`: 43 grupos, fidel-grp-x ausente.
3. Post-restore: grupo de vuelta con **sgid 61** (sgid nuevo, no se conserva el
   60; los snapshots/diffs identifican grupos por NOMBRE). 44 grupos.
4. DESPUÉS: `1796076098553-19.json` (306.152 bytes = mismo que ANTES).
   Diff → **`no changes`** (todo 0).
5. Nuance documentado: el sgid NO es estable bajo restore (60→61). Referencias
   externas al sgid viejo quedarían colgando; a nivel rebanada
   (nombre+permisos+miembros) la reversión es exacta.

#### Caso B — `snapshot_restore {"snapshot":"latest"}` con "latest" PARCIAL

Contexto: tras la op (grupo borrado) y ANTES de restaurar nada, `latest`
resuelve al parcial de la op, no a la foto full previa.
`snapshot_restore {"snapshot":"latest","dry_run":true}` (NO ejecutado) devolvió:

- `"snapshot": "auto-1796075587927-17.json"` — confirma que latest = el parcial.
- `preview.plan_summary: "plan 5462ba8d: 2 steps (2 safe, 0 destructive);
  create_group=1; set_group_perms=1"`, `destructive_steps: 0`.
- `preview.diff_summary: server groups=1 (added=1)`, resto 0; render:
  `+ created: [mcp-test] fidel-grp-x (type 1, 1 perms, 0 members)`.

Veredicto del caso B: el PLAN es razonable (sólo la rebanada; NO intenta borrar
los 80 canales ni el resto del servidor). El riesgo real es SEMÁNTICO, no de
plan: (a) el usuario que dice «restore latest» tras una foto full obtiene el
parcial, que NO deshace daño ajeno (ver caso A: sólo revierte su rebanada); y
(b) el `warning` genérico de la respuesta («everything created after it is
DELETED…») describe semántica de restore FULL y resulta engañoso para un
parcial, cuyo plan real es mínimo. No se ejecutó el `dry_run=false` (el plan
era idéntico al restore por nombre ya ejecutado arriba).

### 1.5 token_delete (minimal) — HALLAZGO: op NO reversible

Secuencia (setup con descripción `[mcp-test] fidel`; con `fidel` a secas el
guard G5 de modo test la rechaza):

1. `token_create` sobre `[mcp-test] bench-grp-01` (sgid 15) → token
   `zuA5GOp1OqjZ…` (grupo 15). Baseline `token_list`: 2 tokens (semilla).
2. Foto ANTES: `1796076247815-20.json` (306.152 bytes).
3. `token_delete` → `auto-1796076248304-21.json` (906 bytes), `deleted: true,
   description: "[mcp-test] fidel"`.
4. Restore del parcial → **plan `no changes`**: el restore no tuvo NADA que
   hacer (0 pasos).
5. `token_list` post-restore: siguen los 2 semilla, **el token borrado NO
   volvió**.
6. DESPUÉS: `1796076602090-23.json`. Diff ANTES/DESPUÉS: **`no changes`**
   (engañoso: los snapshots y los diffs tampoco ven tokens).

Causa raíz verificada en el fichero de snapshot crudo
(`1796076247815-20.json`): las secciones top-level son
`schema_version, captured_at, server, channels, server_groups,
channel_groups, assignments, client_perms, channel_client_perms` —
**no hay sección de privilege keys**.

Consecuencia: para `token_delete` el pre-snapshot no protege NADA y el mensaje
de la respuesta («snapshot_restore is the way back») es falso para esta op: la
op escribe su `auto-…` (partial vacío de contenido útil), el restore no
restaura nada y ni restore ni diff emiten aviso. Reproducción exacta:

```
token_create {"kind":"server","group":"[mcp-test] bench-grp-01","description":"[mcp-test] fidel"}
snapshot_create {}
token_delete {"token":"<valor devuelto>"}
snapshot_restore {"snapshot":"auto-…","dry_run":false}
token_list {}   # el token no está; el restore dijo "no changes"
```

### 1.6 server_edit — BLOQUEADA en el laboratorio (guard G5)

Dos intentos, dos bloqueos distintos:

1. `virtualserver_hostbanner_url` → rechazado por whitelist de claves:
   `unknown server_edit key 'virtualserver_hostbanner_url'; supported keys:
   virtualserver_name, virtualserver_welcomemessage, virtualserver_hostmessage,
   virtualserver_maxclients, virtualserver_password, virtualserver_default_servergroup…`
2. `virtualserver_hostmessage` (valor vivo `Welcome`, capturado en
   `server.properties` del snapshot) → **guard G5**:
   `server_edit is blocked entirely in test mode (G5): server-level properties
   are not '[mcp-test] …' test entities`.

Conclusión: `server_edit` NO es ejecutable en un carril de test (G5 la bloquea
entera) y producción está fuera de alcance → **esta op queda sin cobertura de
fidelidad en el laboratorio**. Nota indirecta positiva: los snapshots sí
capturan las settings del servidor (`server.properties` con
`virtualserver_hostmessage: "Welcome"` verificado en el fichero crudo) y la
categoría `server settings` existe tanto en los planes de restore como en los
diffs (`server settings=0`), así que el mecanismo tiene soporte para la
rebanada; falta la prueba de ejecución. La validación de claves corre ANTES
que los guards (el intento 1 falló por whitelist, no por G5).

## 2. Casos límite

### 2.1 Caso C — diff entre foto FULL y PARCIAL (artefacto esperado)

`snapshot_diff {"before":"1796075096434-12.json" (full, 82 canales),
"after":"auto-1796075097174-13.json" (parcial de §1.3, 2 canales)}`:

```
SUMMARY: server settings=0; channels=80 (removed=80); server groups=43 (removed=43);
         channel groups=16 (removed=16); assignments=0; client perms=0; channel-client perms=0
```

Artefacto confirmado: toda sección que el parcial no captura se lee como
BORRADA (el render lista los 80 canales «removed» uno a uno, incluidos los
78 ajenos a la rebanada). Lectura correcta: el parcial NO dice «el servidor
está así», dice «esta rebanada estaba así»; el diff full↔parcial sólo es
interpretable sabiendo qué secciones captura cada fichero.

### 2.2 Caso A y 2.3 Caso B

Integrados y verificados dentro de §1.3 (channel_delete + cambio ajeno
sobreviviente + diff con sólo ese cambio) y §1.4 (preview de `latest`
parcial). No se ejecutó el `dry_run=false` del caso B: el plan era idéntico al
restore por nombre ya ejecutado en §1.4.

### 2.4 Caso D — misma op con el server en modo FULL

`LANE_PRESNAPSHOT=full` + recreate. El auto-snapshot de la op es FULL:
`auto-1796077154132-1.json` = 306.152 bytes, **82 canales, 44 grupos**
(verificado en el fichero crudo).

1. Baseline `bench-grp-02`: 17 miembros → tras la op: 16 → restore → 17.
2. El plan del restore sigue siendo mínimo pese a restaurar un FULL:
   `plan 04fce3d9: 1 steps (1 safe, 0 destructive); add_group_member=1`
   (el restore difunde contra el vivo y sólo aplica el delta).
3. ANTES `1796077035874-0.json` y DESPUÉS `1796077510390-3.json` (306.152
   bytes ambos) → diff **`no changes`** (todo 0).
4. Coste (perf.jsonl): la op con auto FULL = **118.981 ms** (476 cmds) vs
   **1.254 ms** (9 cmds) con auto parcial en minimal (~95×); restore = 236.402
   ms (946 cmds) vs 234.226 ms (938 cmds) del parcial — casi idéntico.

**Hallazgo de coste (no de fidelidad):** el pre-snapshot que el PROPIO restore
escribe antes de ejecutarse es SIEMPRE FULL, también en modo minimal (los
`auto-*` de los restores de §1.1–1.5 pesan 304.797–306.152 bytes con 80-82
canales y 43-44 grupos; los parciales de las ops pesan 0,9–2,6 KB). Por eso el
restore cuesta ~235 s en ambos modos: ~470 cmds de su captura full + ~470 de
replay/verificación, todo estrangulado por el rate limit del perfil
(4 cmds/s). El modo minimal acelera la OPERACIÓN destructiva (~95×) pero no el
RESTORE posterior.

## 3. Veredicto

**El restore del pre-snapshot parcial es seguro y EXACTO para las 4 ops
rebanadas probadas** (group_remove_client, perm_remove, channel_delete con
subcanal, group_delete): la rebanada vuelve idéntica (valores puntuales
verificados: counts de miembros, `i_channel_join_power=25/negated=false/
skip=false`, cids/padres/topics de canales, grupo recreado), el diff
ANTES/DESPUÉS queda **vacío** y los cambios ajenos hechos entre la op y el
restore **sobreviven** sin ser tocados (caso A). El plan que ejecuta el
restore siempre contiene sólo la rebanada (`destructive_steps: 0`), incluso
restaurando un snapshot FULL (caso D).

**Dos problemas encontrados** (con reproducción exacta arriba):

1. **`token_delete` NO es reversible** (§1.5): los snapshots no capturan
   privilege keys (no hay sección en el schema del snapshot); el restore del
   parcial ejecuta un plan `no changes`, el token borrado no vuelve, y ni el
   restore ni el diff avisan. El «snapshot_restore is the way back» de la
   respuesta es falso para esta op. Si es una limitación aceptada, falta
   documentarla en la tool; si no, es bug (capturar tokens en el snapshot o
   negar el pre-snapshot de esta op con un aviso claro).
2. **`server_edit` sin cobertura en el laboratorio** (§1.6): G5 la bloquea
   entera en modo test, así que su fidelidad de restore no se puede probar en
   carril. Indicio indirecto favorable: los snapshots sí capturan
   `server.properties` y la categoría `server settings` existe en planes y
   diffs.

**Riesgos menores documentados** (no bloquean):

- sgid NO estable bajo restore: el grupo borrado+restaurado vuelve con OTRO id
  (60→61, §1.4); snapshots y diffs identifican grupos por nombre. Referencias
  externas al sgid viejo quedarían colgando.
- «latest» tras una op resuelve al PARCIAL (§1.4/caso B): el plan es razonable
  (sólo la rebanada) pero el `warning` genérico («todo lo creado después se
  BORRA») describe semántica full y resulta engañoso para un parcial.
- diff full↔parcial lee las secciones vacías del parcial como borradas
  (caso C, §2.1): artefacto de lectura, peligroso si alguien interpreta el
  parcial como estado completo del servidor.

**Estado final del carril l1** (por si otro agente sigue): servidor en modo
**full** (default de compose tras el caso D); entidades de prueba creadas:
`fidel-ch-a`(81)/`fidel-ch-b`(82), `fidel-grp-x`(61); residuos de setup:
`i_channel_join_power=25` en bench-grp-03 y `=7` en bench-grp-05; el token
«fidel» de §1.5 quedó borrado permanentemente (hallazgo 1). Snapshots nuevos
de esta sesión: 16 fotos full ANTES/DESPUÉS + 6 parciales de ops + 8 auto-full
del propio restore (y del caso D).
